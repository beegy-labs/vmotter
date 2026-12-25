use super::*;
use axum::Extension;
use postgres::Transaction;
use serde_json::json;

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Scope {
    Global,
    User,
    Project,
    Region,
    Vpc,
    Zone,
}

impl Scope {
    fn name(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::User => "user",
            Self::Project => "project",
            Self::Region => "region",
            Self::Vpc => "vpc",
            Self::Zone => "zone",
        }
    }

    fn target(self, target: Option<&str>) -> Result<String, ApiError> {
        let Some(target) = target else {
            return Ok(String::new());
        };
        match self {
            Self::Global => Err((StatusCode::BAD_REQUEST, "The global quota has no target.")),
            Self::Project if !target.is_empty() && target.len() <= 128 => Ok(target.into()),
            Self::Project => Err((StatusCode::BAD_REQUEST, "Invalid quota project.")),
            _ => target
                .parse::<Uuid>()
                .map(|id| id.to_string())
                .map_err(|_| (StatusCode::BAD_REQUEST, "Invalid quota target ID.")),
        }
    }

    fn exists(self, tx: &mut Transaction<'_>, target: &str) -> anyhow::Result<bool> {
        if target.is_empty() {
            return Ok(true);
        }
        let query = match self {
            Self::Global => return Ok(false),
            Self::Project => {
                return Ok(tx
                    .query_opt(
                        "SELECT id FROM vmotter.projects WHERE id=$1 FOR KEY SHARE",
                        &[&target],
                    )?
                    .is_some());
            }
            Self::User => "SELECT id FROM vmotter.users WHERE id=$1 AND enabled FOR SHARE",
            Self::Region => "SELECT id FROM vmotter.network_regions WHERE id=$1 FOR KEY SHARE",
            Self::Vpc => "SELECT id FROM vmotter.vpcs WHERE id=$1 FOR KEY SHARE",
            Self::Zone => "SELECT id FROM vmotter.network_zones WHERE id=$1 FOR KEY SHARE",
        };
        Ok(tx.query_opt(query, &[&target.parse::<Uuid>()?])?.is_some())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    revision: i64,
    scope: Scope,
    target: Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    maximum: Option<i64>,
    reason: String,
}

pub(super) async fn get_quotas() -> Result<Json<Value>, ApiError> {
    task::spawn_blocking(|| -> anyhow::Result<_> {
        let mut db = crate::storage::connect()?;
        Ok(Json(
            db.query_one(include_str!(concat!(env!("OUT_DIR"), "/vks_quotas.sql")), &[])?.get(0),
        ))
    })
    .await
    .map_err(internal)?
    .map_err(unavailable)
}

pub(super) async fn put_quota(
    principal: Option<Extension<auth::Principal>>,
    Json(input): Json<Change>,
) -> Result<Json<Value>, ApiError> {
    let target = input.scope.target(input.target.as_deref())?;
    if input.revision <= 0
        || input.reason.trim().is_empty()
        || input.reason.trim().chars().count() > 512
        || input.maximum.is_some_and(|value| value < 0)
        || (matches!(input.scope, Scope::Global) && input.maximum.is_none())
    {
        return Err((StatusCode::BAD_REQUEST, "Invalid VKS quota change."));
    }

    let actor = principal.map(|Extension(auth::Principal(id))| id);
    task::spawn_blocking(move || -> Result<_, ApiError> {
        let mut db = crate::storage::connect().map_err(unavailable)?;
        let mut tx = db.transaction().map_err(unavailable)?;
        let revision = change_quota(&mut tx, &input, &target, actor)?;
        tx.commit().map_err(unavailable)?;
        Ok(Json(json!({ "revision": revision })))
    })
    .await
    .map_err(internal)?
}

fn change_quota(
    tx: &mut Transaction<'_>,
    input: &Change,
    target: &str,
    actor: Option<Uuid>,
) -> Result<i64, ApiError> {
    let current: i64 = tx.query_opt(
        "SELECT revision FROM vmotter.vks_quota_policies WHERE scope='global' AND target='' FOR UPDATE", &[],
    ).map_err(unavailable)?.ok_or((StatusCode::SERVICE_UNAVAILABLE, "VKS installation quota is missing."))?.get(0);
    if input.revision != current {
        return Err((
            StatusCode::CONFLICT,
            "VKS quotas changed. Reload before saving.",
        ));
    }
    if !input.scope.exists(tx, target).map_err(unavailable)? {
        return Err((StatusCode::NOT_FOUND, "VKS quota target does not exist."));
    }
    let scope = input.scope.name();
    let previous: Option<i64> = tx
        .query_opt(
            "SELECT maximum FROM vmotter.vks_quota_policies WHERE scope=$1 AND target=$2",
            &[&scope, &target],
        )
        .map_err(unavailable)?
        .map(|row| row.get(0));
    if previous == input.maximum {
        return Ok(current);
    }

    let next = tx.query_one(
        "UPDATE vmotter.vks_quota_policies SET revision=revision+1 WHERE scope='global' AND target='' RETURNING revision", &[],
    ).map_err(unavailable)?.get(0);
    if let Some(maximum) = input.maximum {
        tx.execute(
            "INSERT INTO vmotter.vks_quota_policies(scope,target,maximum,revision) VALUES ($1,$2,$3,$4)
             ON CONFLICT (scope,target) DO UPDATE SET maximum=EXCLUDED.maximum,revision=EXCLUDED.revision,updated_at=now()",
            &[&scope,&target,&maximum,&next],
        ).map_err(unavailable)?;
    } else {
        tx.execute(
            "DELETE FROM vmotter.vks_quota_policies WHERE scope=$1 AND target=$2",
            &[&scope, &target],
        )
        .map_err(unavailable)?;
    }
    let actor = auth::audit_actor(tx, actor).map_err(unavailable)?;
    tx.execute(
        "INSERT INTO vmotter.vks_quota_changes(revision,scope,target,old_maximum,new_maximum,actor_id,reason)
         VALUES ($1,$2,$3,$4,$5,$6,$7)",
        &[&next,&scope,&target,&previous,&input.maximum,&actor,&input.reason.trim()],
    ).map_err(unavailable)?;
    Ok(next)
}

fn unavailable(error: impl std::fmt::Display) -> ApiError {
    eprintln!("VMOtter VKS quotas: {error}");
    (
        StatusCode::SERVICE_UNAVAILABLE,
        "VKS quota storage unavailable.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reserve(
        tx: &mut Transaction<'_>,
        cluster: Uuid,
        zone: Uuid,
    ) -> Result<(), postgres::Error> {
        tx.execute(
            "WITH host AS (
                INSERT INTO vmotter.vks_control_plane_hosts
                    (machine_id,management_address,host_key_fingerprint,region_id,zone_id,kubernetes_version,registered_by)
                SELECT gen_random_uuid(), '10.200.0.1'::inet + nextval('quota_test_ip'),
                    'SHA256:' || repeat('a',43), z.region_id,z.id,c.kubernetes_version,c.owner_user_id
                FROM vmotter.network_zones z CROSS JOIN vmotter.vks_clusters c
                WHERE c.id=$1 AND z.id=$2 RETURNING id
             ) INSERT INTO vmotter.vks_control_plane_reservations(cluster_id,host_id)
               SELECT $1,id FROM host",
            &[&cluster, &zone],
        )?;
        tx.query_one("SELECT vmotter.reserve_vks_control_plane_quota($1)", &[&cluster])?;
        Ok(())
    }

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn quota_reservations_are_atomic_and_administration_is_revisioned() -> anyhow::Result<()> {
        crate::storage::initialize()?;
        let mut db = crate::storage::connect()?;
        db.batch_execute(
            "CREATE SEQUENCE quota_test_ip;
             INSERT INTO vmotter.projects(id,owner) VALUES ('alice','alice');
             INSERT INTO vmotter.users(username,password_hash) VALUES ('alice','test');
             INSERT INTO vmotter.network_regions(name) VALUES ('lab');
             INSERT INTO vmotter.network_zones(region_id,name)
             SELECT r.id,n FROM vmotter.network_regions r CROSS JOIN (VALUES ('a'),('b'),('outside')) x(n);
             INSERT INTO vmotter.vpcs(project_id,region_id,name)
             SELECT 'alice',id,'vpc' FROM vmotter.network_regions;
             INSERT INTO vmotter.subnets(vpc_id,zone_id,region_id,name,prefix,vni)
             SELECT v.id,z.id,z.region_id,z.name,
               CASE WHEN z.name='a' THEN '172.30.1.0/24'::cidr ELSE '172.30.2.0/24'::cidr END,
               CASE WHEN z.name='a' THEN 4101 ELSE 4102 END
             FROM vmotter.network_zones z JOIN vmotter.vpcs v USING(region_id)
             WHERE z.name IN ('a','b');",
        )?;
        let zones: Vec<Uuid> = db
            .query("SELECT id FROM vmotter.network_zones ORDER BY name", &[])?
            .into_iter()
            .map(|row| row.get(0))
            .collect();
        let [a, b, outside] = zones.as_slice() else {
            panic!("expected three zones")
        };
        let (a, b, outside) = (*a, *b, *outside);
        let user: Uuid = db
            .query_one("SELECT id FROM vmotter.users WHERE username='alice'", &[])?
            .get(0);
        let mut set =
            |revision, scope: Scope, target: Option<String>, maximum| -> Result<i64, ApiError> {
                let mut tx = db.transaction().map_err(unavailable)?;
                let change = Change {
                    revision,
                    scope,
                    target,
                    maximum,
                    reason: "test quota".into(),
                };
                let target = scope.target(change.target.as_deref())?;
                let revision = change_quota(&mut tx, &change, &target, Some(user))?;
                tx.commit().map_err(unavailable)?;
                Ok(revision)
            };
        assert_eq!(set(1, Scope::Global, None, Some(1)), Ok(2));
        assert_eq!(
            set(1, Scope::Global, None, Some(99)).unwrap_err().0,
            StatusCode::CONFLICT
        );
        assert_eq!(set(2, Scope::Zone, None, Some(0)), Ok(3));
        assert_eq!(set(3, Scope::Zone, Some(a.to_string()), Some(1)), Ok(4));

        const INSERT: &str =
            "INSERT INTO vmotter.vks_clusters(kind,name,project_id,owner_user_id,region_id,vpc_id,kubernetes_version,desired_state)
             SELECT 'managed','test',v.project_id,u.id,v.region_id,v.id,'1.38.0','present'
             FROM vmotter.vpcs v CROSS JOIN vmotter.users u WHERE u.username='alice' RETURNING id";
        for scope in [
            Scope::Global,
            Scope::User,
            Scope::Project,
            Scope::Region,
            Scope::Vpc,
        ] {
            let mut tx = db.transaction()?;
            let change = Change {
                revision: 4,
                scope,
                target: None,
                maximum: Some(0),
                reason: "test quota".into(),
            };
            assert_eq!(change_quota(&mut tx, &change, "", Some(user)), Ok(5));
            let id: Uuid = tx.query_one(INSERT, &[])?.get(0);
            let err = reserve(&mut tx, id, a).unwrap_err();
            assert_eq!(err.code().unwrap().code(), "P7401");
            assert!(err.as_db_error().unwrap().message().ends_with(scope.name()));
            tx.rollback()?;
        }
        {
            let mut tx = db.transaction()?;
            let change = Change {
                revision: 4,
                scope: Scope::Zone,
                target: Some(b.to_string()),
                maximum: Some(1),
                reason: "test quota".into(),
            };
            assert_eq!(
                change_quota(&mut tx, &change, &b.to_string(), Some(user)),
                Ok(5)
            );
            let id: Uuid = tx.query_one(INSERT, &[])?.get(0);
            reserve(&mut tx, id, a)?;
            tx.query_one("SELECT vmotter.reserve_vks_control_plane_quota($1)", &[&id])?;
            assert_eq!(
                tx.query_one(
                    "SELECT count(*) FROM vmotter.vks_quota_claims WHERE cluster_id=$1",
                    &[&id]
                )?
                .get::<_, i64>(0),
                6
            );
            tx.rollback()?;
        }
        for (denied, sqlstate) in [(b, "P7401"), (outside, "22023")] {
            let mut tx = db.transaction()?;
            let id: Uuid = tx.query_one(INSERT, &[])?.get(0);
            let error = reserve(&mut tx, id, denied).unwrap_err();
            assert_eq!(error.code().unwrap().code(), sqlstate);
            tx.rollback()?;
        }
        assert_eq!(
            db.query_one("SELECT count(*) FROM vmotter.vks_quota_claims", &[])?
                .get::<_, i64>(0),
            0
        );

        let start = std::sync::Arc::new(std::sync::Barrier::new(20));
        let workers: Vec<_> = (0..20)
            .map(|_| {
                let start = start.clone();
                std::thread::spawn(move || -> anyhow::Result<Option<Uuid>> {
                    let mut db = crate::storage::connect()?;
                    let mut tx = db.transaction()?;
                    let id: Uuid = tx.query_one(INSERT, &[])?.get(0);
                    start.wait();
                    match reserve(&mut tx, id, a) {
                        Ok(_) => {
                            tx.commit()?;
                            Ok(Some(id))
                        }
                        Err(error) if error.code().is_some_and(|code| code.code() == "P7401") => {
                            Ok(None)
                        }
                        Err(error) => Err(error.into()),
                    }
                })
            })
            .collect();
        let winners: Vec<_> = workers
            .into_iter()
            .map(|worker| worker.join().expect("reservation thread"))
            .collect::<anyhow::Result<Vec<_>>>()?
            .into_iter()
            .flatten()
            .collect();
        assert_eq!(winners.len(), 1);
        let winner = winners[0];
        assert_eq!(
            db.query_one("SELECT count(*) FROM vmotter.vks_quota_claims", &[])?
                .get::<_, i64>(0),
            6
        );
        db.query_one(
            "SELECT vmotter.reserve_vks_control_plane_quota($1)",
            &[&winner],
        )?;
        assert_eq!(
            db.query_one("SELECT count(*) FROM vmotter.vks_cluster_placements", &[])?
                .get::<_, i64>(0),
            1
        );

        let mut tx = db.transaction()?;
        let lower = Change {
            revision: 4,
            scope: Scope::Global,
            target: None,
            maximum: Some(0),
            reason: "lower".into(),
        };
        assert_eq!(change_quota(&mut tx, &lower, "", Some(user)), Ok(5));
        tx.commit()?;
        let mut invalid = db.transaction()?;
        invalid.execute("DELETE FROM vmotter.vks_quota_claims WHERE cluster_id=$1 AND scope='zone'", &[&winner])?;
        assert_eq!(invalid.commit().unwrap_err().code(), Some(&postgres::error::SqlState::CHECK_VIOLATION));

        // Reproduce a legacy worker-zone claim and verify initialization preserves its placement.
        db.batch_execute("DROP INDEX vmotter.vks_one_control_plane_zone;")?;
        db.execute("INSERT INTO vmotter.vks_cluster_placements VALUES ($1,$2)", &[&winner,&b])?;
        db.execute("INSERT INTO vmotter.vks_quota_claims(cluster_id,scope,target) VALUES ($1,'zone',$2)",
            &[&winner,&b.to_string()])?;
        crate::storage::initialize()?;
        assert_eq!(
            db.query_one("SELECT target FROM vmotter.vks_quota_claims WHERE cluster_id=$1 AND scope='zone'", &[&winner])?
                .get::<_, String>(0), a.to_string()
        );
        assert_eq!(db.query_one("SELECT count(*) FROM vmotter.vks_cluster_placements WHERE cluster_id=$1", &[&winner])?
            .get::<_, i64>(0), 2);
        let view: Value = db.query_one(include_str!(concat!(env!("OUT_DIR"), "/vks_quotas.sql")), &[])?.get(0);
        assert_eq!(view["zone_accounting"], "control_plane");
        let global = &view["policies"][0];
        assert_eq!(global["scope"], "global");
        assert_eq!(global["maximum"], 0);
        assert_eq!(global["reserved"], 1);
        assert_eq!(global["over_limit"], 1);
        assert_eq!(view["changes"][0]["old_maximum"], 1);
        assert_eq!(view["changes"][0]["actor_id"], user.to_string());
        db.execute(
            "DELETE FROM vmotter.vks_quota_policies WHERE scope='global'",
            &[],
        )?;
        crate::storage::initialize()?;
        let err = db
            .query_one(
                "SELECT vmotter.reserve_vks_control_plane_quota($1)",
                &[&winner],
            )
            .unwrap_err();
        assert_eq!(err.code().unwrap().code(), "55000");
        Ok(())
    }
}
