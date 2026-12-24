use super::{ApiError, App, internal};
use crate::identity::auth::{Principal, ProjectScope, Role};
use anyhow::Result;
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::{StatusCode, header},
    response::IntoResponse,
};
use serde::{Deserialize, Serialize};
use tokio::task;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Disabled,
    Legacy,
    Shadow,
    Monitor,
}

impl Mode {
    fn from_db(value: Option<&str>, fallback: Self) -> Self {
        match value {
            Some("disabled") => Self::Disabled,
            Some("legacy") => Self::Legacy,
            Some("shadow") => Self::Shadow,
            Some("monitor") => Self::Monitor,
            _ => fallback,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Legacy => "legacy",
            Self::Shadow => "shadow",
            Self::Monitor => "monitor",
        }
    }

    fn stored(self) -> bool {
        matches!(self, Self::Shadow | Self::Monitor)
    }
}

#[derive(Deserialize)]
pub(super) struct CapabilitiesQuery {
    project_id: Option<String>,
    resource_id: Option<Uuid>,
    resource_type: Option<ResourceType>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ResourceType {
    Instance,
    LoadBalancer,
}

#[derive(Serialize)]
struct Features {
    metrics: Mode,
    history: Mode,
    logs: Mode,
    raw_logs: Mode,
    events: Mode,
    audit: Mode,
    traffic: Mode,
    direct_edge: bool,
}

pub(super) async fn capabilities(
    State(app): State<App>,
    Extension(role): Extension<Role>,
    project: Option<Extension<ProjectScope>>,
    Query(query): Query<CapabilitiesQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let default_project = project
        .as_ref()
        .map_or(crate::jobs::DEFAULT_PROJECT, |scope| &scope.0.0);
    let project_id = query
        .project_id
        .unwrap_or_else(|| default_project.to_owned());
    let missing = (StatusCode::NOT_FOUND, "Monitor resource unavailable.");
    if role == Role::Project && project_id != default_project {
        return Err(missing);
    }
    let features = if matches!(query.resource_type, Some(ResourceType::LoadBalancer)) {
        let id = query.resource_id.ok_or(missing)?;
        let project = project_id.clone();
        let row = task::spawn_blocking(move || -> Result<_> {
            Ok(crate::storage::connect()?.query_opt(
                "SELECT p.mode,coalesce(p.direct_edge,false) FROM vmotter.load_balancer_identities b
                 LEFT JOIN vmotter.observation_balancer_policy p ON p.balancer_id=b.id
                 WHERE b.id=$1 AND b.project_id=$2",
                &[&id, &project],
            )?)
        })
        .await
        .map_err(internal)?
        .map_err(internal)?
        .ok_or(missing)?;
        Features {
            metrics: Mode::Disabled,
            history: Mode::Disabled,
            logs: Mode::Disabled,
            raw_logs: Mode::Disabled,
            events: Mode::Disabled,
            audit: Mode::Disabled,
            traffic: Mode::from_db(row.get(0), Mode::Legacy),
            direct_edge: row.get(1),
        }
    } else if let Some(job) = query.resource_id {
        let project = project_id.clone();
        let row = task::spawn_blocking(move || -> Result<_> {
            Ok(crate::storage::connect()?.query_opt(
                "SELECT j.result->>'id', p.metrics_mode, p.history_mode, coalesce(p.store_serial,false), coalesce(p.store_raw_serial,false)
                 FROM vmotter.jobs j LEFT JOIN vmotter.observation_instance_policy p ON p.job_id=j.id
                 WHERE j.id=$1 AND j.project_id=$2 AND j.status='succeeded'
                   AND j.deletion_state IS NULL AND j.monitoring_slot IS NULL AND j.result ? 'id'",
                &[&job, &project],
            )?)
        }).await.map_err(internal)?.map_err(internal)?.ok_or(missing)?;
        let vm = row.get::<_, &str>(0).parse::<Uuid>().map_err(|_| missing)?;
        let legacy_history = app
            .config
            .instance_history
            .as_ref()
            .is_some_and(|history| history.instances.contains(&vm));
        let configured = app.observation_master.is_some();
        let mode = |column, fallback| Mode::from_db(row.get(column), fallback);
        Features {
            metrics: mode(1, Mode::Legacy),
            history: mode(
                2,
                if legacy_history {
                    Mode::Legacy
                } else {
                    Mode::Disabled
                },
            ),
            logs: if configured && row.get::<_, bool>(3) {
                Mode::Monitor
            } else {
                Mode::Disabled
            },
            raw_logs: if role == Role::Admin
                && app
                    .observation_master
                    .as_ref()
                    .is_some_and(|master| master.raw_log_read && row.get::<_, bool>(4))
            {
                Mode::Monitor
            } else {
                Mode::Disabled
            },
            events: if configured && (matches!(mode(1, Mode::Disabled), Mode::Monitor)
                || matches!(mode(2, Mode::Disabled), Mode::Monitor) || row.get::<_, bool>(3))
            {
                Mode::Monitor
            } else {
                Mode::Disabled
            },
            audit: Mode::Disabled,
            traffic: Mode::Disabled,
            direct_edge: false,
        }
    } else {
        let project = project_id.clone();
        let exists = task::spawn_blocking(move || -> Result<bool> {
            Ok(crate::storage::connect()?
                .query_opt("SELECT 1 FROM vmotter.projects WHERE id=$1", &[&project])?
                .is_some())
        })
        .await
        .map_err(internal)?
        .map_err(internal)?;
        if !exists {
            return Err(missing);
        }
        Features {
            metrics: Mode::Legacy,
            history: Mode::Disabled,
            logs: Mode::Disabled,
            raw_logs: Mode::Disabled,
            events: Mode::Disabled,
            audit: Mode::Disabled,
            traffic: Mode::Disabled,
            direct_edge: false,
        }
    };
    // The revision for this resource changes only when its query paths change.
    let revision = format!(
        "{}:{}:{}:{}:{}:{}:{}",
        features.metrics.as_str(),
        features.history.as_str(),
        features.logs.as_str(),
        features.raw_logs.as_str(),
        features.traffic.as_str(),
        features.events.as_str(),
        features.direct_edge
    );
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({
            "project_id": project_id, "revision": revision, "features": features, "overrides": {},
        })),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Update {
    metrics: Mode,
    history: Mode,
    store_metrics: Option<bool>,
    serial_logs: Option<bool>,
    raw_serial_logs: Option<bool>,
}

pub(super) async fn update(
    State(app): State<App>,
    Path(job): Path<Uuid>,
    principal: Option<Extension<Principal>>,
    Json(update): Json<Update>,
) -> Result<StatusCode, ApiError> {
    if app.observation_master.is_none() {
        return Err((StatusCode::NOT_FOUND, "Monitor is disabled."));
    }
    if update.raw_serial_logs == Some(true)
        && app
            .observation_master
            .as_ref()
            .is_none_or(|master| !master.raw_log_read)
    {
        return Err((
            StatusCode::FORBIDDEN,
            "Raw console access is disabled by the installation policy.",
        ));
    }
    let requires_store = update.metrics.stored() || update.history.stored();
    if requires_store && update.store_metrics == Some(false) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Shadow and Monitor metrics require explicit storage permission.",
        ));
    }
    let store = update.store_metrics.unwrap_or(requires_store);

    let allowed_instances = app
        .config
        .instance_history
        .as_ref()
        .map(|history| history.instances.clone());
    let updated = task::spawn_blocking(move || -> Result<_> {
        let mut db = crate::storage::connect()?;
        let mut tx = db.transaction()?;
        let actor = crate::identity::auth::audit_actor(&mut tx, principal.map(|Extension(actor)| actor.0))?;
        tx.query_one("SELECT set_config('vmotter.observation_actor',$1,true)", &[&actor.to_string()])?;
        let row = tx.query_opt(
            "SELECT result->>'id' FROM vmotter.jobs WHERE id=$1 AND status='succeeded'
             AND deletion_state IS NULL AND monitoring_slot IS NULL FOR SHARE", &[&job],
        )?;
        let Some(row) = row else { return Ok(0) };
        let legacy_enabled = row.get::<_, Option<&str>>(0).and_then(|id| id.parse::<Uuid>().ok())
            .is_some_and(|id| allowed_instances.as_ref().is_some_and(|allowed| allowed.contains(&id)));
        let updated = tx.execute(
            "INSERT INTO vmotter.observation_instance_policy(job_id,store_metrics,metrics,history,metrics_mode,
                history_mode,store_serial,store_raw_serial,legacy_history_allowed)
             VALUES($1,$2,$3='monitor',$4='monitor',$3,$4,coalesce($5,false),coalesce($6,false),$7)
             ON CONFLICT (job_id) DO UPDATE SET store_metrics=EXCLUDED.store_metrics,metrics=EXCLUDED.metrics,
                history=EXCLUDED.history,metrics_mode=EXCLUDED.metrics_mode,history_mode=EXCLUDED.history_mode,
                legacy_history_allowed=EXCLUDED.legacy_history_allowed,
                store_serial=coalesce($5,vmotter.observation_instance_policy.store_serial),
                store_raw_serial=CASE WHEN $5=false THEN false
                    ELSE coalesce($6,vmotter.observation_instance_policy.store_raw_serial) END",
            &[&job,&store,&update.metrics.as_str(),&update.history.as_str(),&update.serial_logs,
              &update.raw_serial_logs,&legacy_enabled],
        )?;
        tx.commit()?;
        Ok(updated)
    }).await.map_err(internal)?.map_err(internal)?;
    if updated == 0 {
        return Err((StatusCode::NOT_FOUND, "Monitor resource unavailable."));
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BalancerUpdate {
    traffic: Mode,
    direct_edge: Option<bool>,
}

pub(super) async fn update_balancer(
    State(app): State<App>,
    Path(id): Path<Uuid>,
    principal: Option<Extension<Principal>>,
    Json(input): Json<BalancerUpdate>,
) -> Result<StatusCode, ApiError> {
    if app.observation_master.is_none() {
        return Err((StatusCode::NOT_FOUND, "Monitor is disabled."));
    }
    let updated = task::spawn_blocking(move || -> Result<bool> {
        let mut db = crate::storage::connect()?;
        let mut tx = db.transaction()?;
        let row = tx.query_opt(
            "INSERT INTO vmotter.observation_balancer_policy(balancer_id,mode,direct_edge,direct_since_ms)
             SELECT id,$2,coalesce($3,false),floor(extract(epoch FROM clock_timestamp())*1000)::bigint
             FROM vmotter.load_balancer_identities WHERE id=$1
             ON CONFLICT (balancer_id) DO UPDATE SET mode=EXCLUDED.mode,
                 direct_edge=coalesce($3,vmotter.observation_balancer_policy.direct_edge),
                 direct_since_ms=CASE
                     WHEN $3 IS DISTINCT FROM vmotter.observation_balancer_policy.direct_edge AND $3 IS NOT NULL
                          OR vmotter.observation_balancer_policy.mode NOT IN ('shadow','monitor')
                     THEN EXCLUDED.direct_since_ms ELSE vmotter.observation_balancer_policy.direct_since_ms END
             RETURNING balancer_id",
            &[&id, &input.traffic.as_str(), &input.direct_edge],
        )?;
        if row.is_none() { return Ok(false); }
        let actor = crate::identity::auth::audit_actor(&mut tx, principal.map(|Extension(actor)| actor.0))?;
        tx.query_one(
            "SELECT vmotter.append_observation_journal('audit',p.observation_id,b.id,
                 'balancer_observation_policy_changed',NULL,
                 jsonb_build_object('actor_id',$2::uuid,'after',jsonb_build_object('traffic',s.mode,'direct_edge',s.direct_edge)))
             FROM vmotter.load_balancer_identities b JOIN vmotter.projects p ON p.id=b.project_id
             JOIN vmotter.observation_balancer_policy s ON s.balancer_id=b.id WHERE b.id=$1",
            &[&id, &actor],
        )?;
        tx.commit()?;
        Ok(true)
    }).await.map_err(internal)?.map_err(internal)?;
    if !updated {
        return Err((StatusCode::NOT_FOUND, "Load balancer unavailable."));
    }
    Ok(StatusCode::NO_CONTENT)
}
