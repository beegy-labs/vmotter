use super::{ApiError, App, internal};
use crate::identity::auth::{ProjectScope, Role};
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

    fn legacy(self) -> bool {
        matches!(self, Self::Legacy | Self::Shadow)
    }

    fn stored(self) -> bool {
        matches!(self, Self::Shadow | Self::Monitor)
    }
}

pub(super) async fn legacy_allowed(app: &App, job: Uuid, history: bool) -> Result<bool, ApiError> {
    if app.observation_master.is_none() {
        return Ok(true);
    }
    task::spawn_blocking(move || -> Result<bool> {
        let row = crate::storage::connect()?.query_opt(
            "SELECT metrics_mode, history_mode FROM vmotter.observation_instance_policy WHERE job_id=$1",
            &[&job],
        )?;
        Ok(row.is_none_or(|row| Mode::from_db(row.get(usize::from(history)), Mode::Legacy).legacy()))
    })
    .await
    .map_err(internal)?
    .map_err(internal)
}

#[derive(Deserialize)]
pub(super) struct CapabilitiesQuery {
    project_id: Option<String>,
    resource_id: Option<Uuid>,
}

#[derive(Serialize)]
struct Features {
    metrics: Mode,
    history: Mode,
    logs: Mode,
    events: Mode,
    audit: Mode,
    traffic: Mode,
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
    let features = if let Some(job) = query.resource_id {
        let project = project_id.clone();
        let row = task::spawn_blocking(move || -> Result<_> {
            Ok(crate::storage::connect()?.query_opt(
                "SELECT j.result->>'id', p.metrics_mode, p.history_mode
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
        let mode = |column, fallback| {
            let value = configured.then(|| row.get(column)).flatten();
            Mode::from_db(value, fallback)
        };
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
            logs: Mode::Disabled,
            events: Mode::Disabled,
            audit: Mode::Disabled,
            traffic: Mode::Disabled,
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
            events: Mode::Disabled,
            audit: Mode::Disabled,
            traffic: Mode::Disabled,
        }
    };
    // The revision for this resource changes only when its query paths change.
    let revision = format!(
        "{}:{}",
        features.metrics.as_str(),
        features.history.as_str()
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
}

pub(super) async fn update(
    State(app): State<App>,
    Path(job): Path<Uuid>,
    Json(update): Json<Update>,
) -> Result<StatusCode, ApiError> {
    if app.observation_master.is_none() {
        return Err((StatusCode::NOT_FOUND, "Monitor is disabled."));
    }
    let store = update.metrics.stored() || update.history.stored();
    let updated = task::spawn_blocking(move || -> Result<_> {
        Ok(crate::storage::connect()?.execute(
            "INSERT INTO vmotter.observation_instance_policy(job_id, store_metrics, metrics, history, metrics_mode, history_mode)
             SELECT id, $2, $3='monitor', $4='monitor', $3, $4
             FROM vmotter.jobs WHERE id=$1 AND status='succeeded' AND deletion_state IS NULL AND monitoring_slot IS NULL
             ON CONFLICT (job_id) DO UPDATE SET store_metrics=EXCLUDED.store_metrics, metrics=EXCLUDED.metrics,
                history=EXCLUDED.history, metrics_mode=EXCLUDED.metrics_mode, history_mode=EXCLUDED.history_mode",
            &[&job, &store, &update.metrics.as_str(), &update.history.as_str()],
        )?)
    }).await.map_err(internal)?.map_err(internal)?;
    if updated == 0 {
        return Err((StatusCode::NOT_FOUND, "Monitor resource unavailable."));
    }
    Ok(StatusCode::NO_CONTENT)
}
