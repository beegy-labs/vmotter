use super::*;
use postgres::{GenericClient, IsolationLevel};
use serde::Deserialize;
use serde_json::json;

#[derive(Default, Deserialize)]
pub(super) struct ReportQuery {
    project: Option<String>,
    cluster: Option<String>,
    group: Option<Uuid>,
    after: Option<String>,
    limit: Option<i64>,
}

pub(super) async fn get_report(Query(query): Query<ReportQuery>) -> Result<Json<Value>, ApiError> {
    if query
        .cluster
        .as_deref()
        .is_some_and(|cluster| cluster != "default")
    {
        return Err((
            StatusCode::NOT_FOUND,
            "VKS cleanup report is available for the shared cluster.",
        ));
    }
    let cursor = query.after.as_deref().map(parse_cursor).transpose()?;
    let limit = query.limit.unwrap_or(50);
    if !(1..=200).contains(&limit) {
        return Err((StatusCode::BAD_REQUEST, "Limit must be between 1 and 200."));
    }

    task::spawn_blocking(move || -> anyhow::Result<_> {
        let mut db = crate::storage::connect()?;
        let mut snapshot = db
            .build_transaction()
            .isolation_level(IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()?;
        let summary = snapshot.query_one(
            r#"SELECT id, to_char(now() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.MS"Z"')
                   FROM vmotter.vks_clusters WHERE kind='shared_legacy'"#,
            &[],
        )?;
        let cluster_id: Uuid = summary.get(0);
        let checked_at: String = summary.get(1);
        let (items, next) = report(&mut snapshot, &query, cursor, limit)?;
        snapshot.commit()?;
        Ok(Json(json!({
            "cluster": "default",
            "cluster_id": cluster_id,
            "source": "master_postgresql",
            "checked_at": checked_at,
            "items": items,
            "next": next,
        })))
    })
    .await
    .map_err(internal)?
    .map_err(internal)
}

fn parse_cursor(cursor: &str) -> Result<(Uuid, Uuid), ApiError> {
    cursor
        .split_once(':')
        .and_then(|(group, job)| Some((group.parse().ok()?, job.parse().ok()?)))
        .ok_or((StatusCode::BAD_REQUEST, "Invalid cleanup report cursor."))
}

fn report(
    db: &mut impl GenericClient,
    query: &ReportQuery,
    cursor: Option<(Uuid, Uuid)>,
    limit: i64,
) -> anyhow::Result<(Vec<Value>, Option<String>)> {
    let after_group = cursor.map(|(group, _)| group);
    let after_job = cursor.map(|(_, job)| job);
    let mut rows = db.query(
        include_str!(concat!(env!("OUT_DIR"), "/vks_cleanup.sql")),
        &[
            &query.project,
            &query.group,
            &after_group,
            &after_job,
            &(limit + 1),
        ],
    )?;
    let next = if rows.len() > limit as usize {
        rows.pop();
        let last = &rows[rows.len() - 1];
        Some(format!(
            "{}:{}",
            last.get::<_, Uuid>(0),
            last.get::<_, Uuid>(1)
        ))
    } else {
        None
    };
    Ok((rows.into_iter().map(|row| row.get(2)).collect(), next))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_rejects_missing_or_invalid_components() {
        let group = Uuid::new_v4();
        let job = Uuid::new_v4();
        assert_eq!(parse_cursor(&format!("{group}:{job}")), Ok((group, job)));
        assert!(parse_cursor(&group.to_string()).is_err());
        assert!(parse_cursor(&format!("{group}:invalid")).is_err());
    }

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn cleanup_report_keeps_project_scope_and_partial_failures() -> anyhow::Result<()> {
        crate::storage::initialize()?;
        let mut db = crate::storage::connect()?;
        db.batch_execute(
            "INSERT INTO vmotter.projects(id,owner) VALUES ('alice','alice'),('bob','bob');
             INSERT INTO vmotter.worker_releases(id,spec) VALUES ('test','{}');
             INSERT INTO vmotter.worker_group(id,display_name,project_id,release_id,desired_count,retirement_requested_at)
             VALUES ('alice-one','web','alice','test',0,now()), ('alice-two','db','alice','test',0,now()),
                    ('bob-one','web','bob','test',0,now());
             INSERT INTO vmotter.jobs(id,request_id,host,name,image,status,project_id,worker_group_id,deletion_state,result,private_dns_label,public_dns_label)
             SELECT gen_random_uuid(),gen_random_uuid(),'worker',g.id,'test',
                    CASE WHEN g.id='bob-one' THEN 'failed' ELSE 'succeeded' END,
                    g.project_id,g.id,CASE WHEN g.id='alice-one' THEN 'failed' END,
                    CASE WHEN g.id<>'bob-one' THEN jsonb_build_object('id',gen_random_uuid()) END, g.id, g.id
             FROM vmotter.worker_group g WHERE g.id IN ('alice-one','alice-two','bob-one');",
        )?;

        let alice = ReportQuery {
            project: Some("alice".into()),
            ..Default::default()
        };
        let mut read = db.build_transaction().read_only(true).start()?;
        let (first, next) = report(&mut read, &alice, None, 1)?;
        let (second, end) = report(
            &mut read,
            &alice,
            Some(parse_cursor(&next.unwrap()).unwrap()),
            1,
        )?;
        assert!(end.is_none());
        let rows: std::collections::BTreeMap<_, _> = first
            .into_iter()
            .chain(second)
            .map(|row| (row["group"].as_str().unwrap().to_owned(), row))
            .collect();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows["web"]["state"], "deletion_failed");
        assert_eq!(rows["db"]["state"], "awaiting_retirement");
        assert_eq!(rows["db"]["desired_workers"], 0);
        assert!(rows["db"]["vm_id"].is_string());
        assert_eq!(rows["db"]["compute_charged"], true);

        let bob = ReportQuery {
            project: Some("bob".into()),
            ..Default::default()
        };
        let (rows_bob, _) = report(&mut read, &bob, None, 10)?;
        assert_eq!(rows_bob.len(), 1);
        assert_eq!(rows_bob[0]["group"], "web");
        assert_eq!(rows_bob[0]["state"], "provisioning_failed");
        assert_eq!(rows_bob[0]["next_action"], "verify_target_resources");
        assert!(rows_bob[0]["vm_id"].is_null());

        let wrong_project = ReportQuery {
            group: Some(rows["web"]["group_id"].as_str().unwrap().parse()?),
            ..bob
        };
        assert!(report(&mut read, &wrong_project, None, 10)?.0.is_empty());
        read.commit()?;

        worker_group::advance_retirement()?;
        worker_group::advance_retirement()?;
        assert!(
            db.query_one(
                "SELECT retirement_error FROM vmotter.worker_group WHERE id='bob-one'",
                &[],
            )?
            .get::<_, Option<String>>(0)
            .is_some()
        );
        assert_eq!(
            db.query_one(
                "SELECT deletion_state FROM vmotter.jobs WHERE worker_group_id='alice-two'",
                &[],
            )?
            .get::<_, String>(0),
            "queued"
        );
        assert_eq!(
            db.query_one(
                "SELECT deletion_state FROM vmotter.jobs WHERE worker_group_id='alice-one'",
                &[],
            )?
            .get::<_, String>(0),
            "failed"
        );
        Ok(())
    }
}
