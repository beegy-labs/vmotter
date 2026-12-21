use super::observation_policy::{Master, epoch_ms, require_monitor};
use anyhow::Result;
use axum::{Extension, Json, extract::State, http::StatusCode};
use std::sync::Arc;
use tokio::task;
use uuid::Uuid;
use vmotter_observation::{logs::AccessApproval, tls::VerifiedCertificate};

pub(super) async fn approve(
    State(master): State<Arc<Master>>,
    peer: Option<Extension<VerifiedCertificate>>,
    Json(input): Json<AccessApproval>,
) -> Result<StatusCode, StatusCode> {
    let now = epoch_ms();
    require_monitor(&master, peer, now).await?;
    if !master.raw_log_read {
        return Err(StatusCode::FORBIDDEN);
    }
    if input.request_id.is_nil()
        || input.job_id.is_nil()
        || input.project_id.is_nil()
        || input.from_ms >= input.to_ms
        || input.to_ms > now
        || input.to_ms - input.from_ms > 86_400_000
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    task::spawn_blocking(move || record(&input))
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
}

fn record(input: &AccessApproval) -> Result<Result<StatusCode, StatusCode>> {
    let mut db = crate::storage::connect()?;
    let mut tx = db.transaction()?;
    tx.batch_execute("SET LOCAL statement_timeout='2500ms'")?;
    // Master uses its current database decision, even when Monitor has not yet
    // received the revision that removed a session or changed a placement.
    let key = &&input.session_id.as_bytes()[..];
    let managed = tx.query_opt(
        "SELECT u.id,u.version FROM vmotter.user_sessions s JOIN vmotter.users u ON u.id=s.user_id
         WHERE s.project_id IS NULL AND u.enabled AND u.installation_role='admin'
           AND s.expires_at>clock_timestamp()
           AND substring(sha256(convert_to('monitor:session:','UTF8') || s.token_hash),1,16)=$1
         FOR SHARE OF u,s",
        &[&key],
    )?;
    let legacy = managed.is_none()
        && tx
            .query_opt(
                "SELECT 1 FROM vmotter.admin_sessions WHERE expires_at>clock_timestamp()
           AND substring(sha256(convert_to('monitor:session:','UTF8') || token_hash),1,16)=$1
         FOR SHARE",
                &[&key],
            )?
            .is_some();
    if managed.is_none() && !legacy {
        return Ok(Err(StatusCode::FORBIDDEN));
    }
    let actual = tx.query_opt(
        "SELECT installation.id,p.project_id,p.resource_id,p.generation
         FROM vmotter.observation_placements p
         JOIN vmotter.observation_instance_policy f ON f.job_id=p.job_id
         JOIN vmotter.jobs j ON j.id=p.job_id
         JOIN vmotter.projects project ON project.id=j.project_id AND project.observation_id=p.project_id
         CROSS JOIN vmotter.fleet_installation installation
         WHERE installation.singleton AND p.job_id=$1 AND p.until_ms IS NULL AND f.store_raw_serial
           AND j.status='succeeded' AND j.deletion_state IS NULL AND j.result->>'id'=p.resource_id::text
         FOR SHARE OF j,f,project,p",
        &[&input.job_id],
    )?;
    let Some(actual) = actual else {
        return Ok(Err(StatusCode::FORBIDDEN));
    };
    let installation: Uuid = actual.get(0);
    let (user, version) = managed.map_or_else(
        || (crate::identity::auth::legacy_admin_id(installation), 1),
        |row| (row.get::<_, Uuid>(0), row.get::<_, i64>(1)),
    );
    if user != input.actor_id
        || u64::try_from(version)? != input.permission_version
        || installation != input.installation_id
        || actual.get::<_, Uuid>(1) != input.project_id
        || actual.get::<_, Uuid>(2) != input.resource_id
        || u64::try_from(actual.get::<_, i64>(3))? != input.generation
    {
        return Ok(Err(StatusCode::FORBIDDEN));
    }
    let approval = serde_json::to_value(input)?;
    let inserted = tx.execute(
        "INSERT INTO vmotter.observation_audit_access(request_id,actor_id,session_id,project_id,resource_id,approval)
         VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING",
        &[&input.request_id, &input.actor_id, &input.session_id, &input.project_id, &input.resource_id, &approval],
    )?;
    if inserted == 0 {
        let same: bool = tx
            .query_one(
                "SELECT approval=$2 FROM vmotter.observation_audit_access WHERE request_id=$1",
                &[&input.request_id, &approval],
            )?
            .get(0);
        if !same {
            return Ok(Err(StatusCode::CONFLICT));
        }
    } else {
        let action = if input.export {
            "console_log_export_approved"
        } else {
            "console_log_view_approved"
        };
        tx.query_one(
            "SELECT vmotter.append_observation_journal('audit',$1,$2,$3,NULL,
                jsonb_build_object('actor_id',$4::uuid,'request_id',$5::uuid))",
            &[
                &input.project_id,
                &input.job_id,
                &action,
                &input.actor_id,
                &input.request_id,
            ],
        )?;
    }
    tx.commit()?;
    Ok(Ok(StatusCode::NO_CONTENT))
}
