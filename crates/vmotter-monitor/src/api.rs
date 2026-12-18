use crate::sync::{Policy, PolicySync, now_ms};
use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path, Query, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;
use vmotter_monitor::storage::{MetricSeries, MetricsStore, StorageError};
use vmotter_observation::tls::VerifiedCertificate;
use vmotter_observation::{
    Ingest, MAX_BODY_BYTES, Sample,
    history::{Window, bucket},
    policy::Denied,
    token::{self, Scope, ScopeType},
};

pub struct Runtime {
    pub policy: PolicySync,
    pub store: MetricsStore,
}

type Shared = Arc<Runtime>;

#[derive(Clone, Copy)]
enum Failure {
    Authentication,
    Missing,
    Forbidden,
    Invalid,
    TooLarge,
    Busy,
    Stale,
    Unavailable,
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        let (status, reason) = match self {
            Self::Authentication => (StatusCode::UNAUTHORIZED, "invalid_identity"),
            Self::Missing => (StatusCode::NOT_FOUND, "resource_unavailable"),
            Self::Forbidden => (StatusCode::FORBIDDEN, "scope_denied"),
            Self::Invalid => (StatusCode::BAD_REQUEST, "invalid_request"),
            Self::TooLarge => (StatusCode::PAYLOAD_TOO_LARGE, "batch_limit"),
            Self::Busy => (StatusCode::TOO_MANY_REQUESTS, "overloaded"),
            Self::Stale => (StatusCode::SERVICE_UNAVAILABLE, "policy_stale"),
            Self::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "storage_unavailable"),
        };
        let mut response = no_store((status, Json(json!({"error": reason}))));
        if matches!(self, Self::Busy) {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, "1".parse().unwrap());
        }
        response
    }
}

impl From<Denied> for Failure {
    fn from(denied: Denied) -> Self {
        match denied {
            Denied::Identity => Self::Authentication,
            Denied::Scope => Self::Forbidden,
            Denied::Missing => Self::Missing,
            Denied::Stale => Self::Stale,
        }
    }
}

impl From<StorageError> for Failure {
    fn from(error: StorageError) -> Self {
        match error {
            StorageError::Invalid => Self::Invalid,
            StorageError::Busy => Self::Busy,
            StorageError::Unavailable => Self::Unavailable,
            StorageError::Policy(Denied::Missing) => Self::Forbidden,
            StorageError::Policy(denied) => denied.into(),
        }
    }
}

fn no_store(result: impl IntoResponse) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], result).into_response()
}

async fn policy(runtime: &Runtime, now: u64) -> Result<Arc<Policy>, Failure> {
    let policy = runtime
        .policy
        .current
        .read()
        .await
        .clone()
        .ok_or(Failure::Stale)?;
    policy.snapshot.check_freshness(now)?;
    Ok(policy)
}

async fn ingest(
    State(runtime): State<Shared>,
    Extension(peer): Extension<VerifiedCertificate>,
    request: Result<Json<Ingest>, JsonRejection>,
) -> Result<Response, Failure> {
    let Json(request) = request.map_err(|error| {
        if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
            Failure::TooLarge
        } else {
            Failure::Invalid
        }
    })?;
    let now = now_ms();
    let policy = policy(&runtime, now).await?;
    match request.validate(now) {
        Ok(()) => {}
        Err(vmotter_observation::Invalid::Limit) => return Err(Failure::TooLarge),
        Err(_) => return Err(Failure::Invalid),
    }
    let ack = runtime
        .store
        .insert(&request, &policy.snapshot, &peer.0, now)
        .await?;
    Ok(no_store(Json(ack)))
}

async fn ready(runtime: &Runtime, write: bool) -> Result<Response, Failure> {
    policy(runtime, now_ms()).await?;
    if !runtime.store.ready(write).await {
        return Err(Failure::Unavailable);
    }
    Ok(no_store(Json(json!({"status":"ready"}))))
}

async fn common_ready(State(runtime): State<Shared>) -> Result<Response, Failure> {
    policy(&runtime, now_ms()).await?;
    let (read, write) = tokio::join!(runtime.store.ready(false), runtime.store.ready(true));
    if !read || !write {
        return Err(Failure::Unavailable);
    }
    Ok(no_store(Json(json!({"status":"ready"}))))
}

async fn read_ready(State(runtime): State<Shared>) -> Result<Response, Failure> {
    ready(&runtime, false).await
}

async fn write_ready(State(runtime): State<Shared>) -> Result<Response, Failure> {
    ready(&runtime, true).await
}

fn series(
    runtime: &Runtime,
    policy: &Policy,
    headers: &HeaderMap,
    job: Uuid,
    scope: Scope,
    now: u64,
) -> Result<(MetricSeries, u64), Failure> {
    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .ok_or(Failure::Authentication)?;
    let claims = token::verify(
        authorization,
        &runtime.policy.issuer,
        policy.snapshot.installation_id,
        now / 1000,
        |kid| policy.keys.get(kid).map(|key| key.as_slice()),
    )
    .map_err(|_| Failure::Authentication)?;
    policy.snapshot.authorize(&claims, scope, now)?;
    if claims.scope_type != ScopeType::Project {
        return Err(Failure::Forbidden);
    }
    let mut placements = policy
        .snapshot
        .placements
        .values()
        .flatten()
        .filter(|placement| {
            placement.job_id == job
                && Some(placement.project_id) == claims.project_id
                && placement.from_ms <= now
                && placement.until_ms.is_none_or(|end| now < end)
        });
    let placement = placements
        .next()
        .filter(|place| place.store_metrics)
        .ok_or(Failure::Missing)?;
    if placements.next().is_some() {
        return Err(Failure::Missing);
    }
    let access = policy.metrics_access.get(&job).ok_or(Failure::Missing)?;
    if !(if scope == Scope::History {
        access.history
    } else {
        access.metrics
    }) {
        return Err(Failure::Missing);
    }
    Ok((
        MetricSeries {
            installation_id: policy.snapshot.installation_id,
            project_id: placement.project_id,
            resource_id: placement.resource_id,
            generation: placement.generation,
        },
        placement.from_ms,
    ))
}

#[derive(Deserialize)]
struct HistoryQuery {
    hours: Option<u32>,
    from_ms: Option<u64>,
    to_ms: Option<u64>,
    step_ms: Option<u64>,
}

async fn history(
    State(runtime): State<Shared>,
    Path(job): Path<Uuid>,
    headers: HeaderMap,
    Query(query): Query<HistoryQuery>,
) -> Result<Response, Failure> {
    let now = now_ms();
    let initial = policy(&runtime, now).await?;
    let (series_id, placement_start) =
        series(&runtime, &initial, &headers, job, Scope::History, now)?;
    let to = query.to_ms.unwrap_or(now);
    let hours = query.hours.unwrap_or(1);
    if !matches!(hours, 1 | 24) || (query.hours.is_some() && query.from_ms.is_some()) {
        return Err(Failure::Invalid);
    }
    let from = query
        .from_ms
        .unwrap_or(to.saturating_sub(u64::from(hours) * 3_600_000));
    let window =
        Window::new(from, to, query.step_ms.unwrap_or(5000), 5000).ok_or(Failure::Invalid)?;
    if to > now {
        return Err(Failure::Invalid);
    }
    let mut samples = Vec::new();
    let baseline = from.saturating_sub(75_000).max(placement_start);
    if baseline < from
        && let Some(row) = runtime.store.range(&series_id, baseline, from).await?.pop()
    {
        samples.push(row.into_sample());
    }
    let start = from.max(placement_start);
    if start < to {
        samples.extend(
            runtime
                .store
                .range(&series_id, start, to)
                .await?
                .into_iter()
                .map(|row| row.into_sample()),
        );
    }
    let refreshed = policy(&runtime, now_ms()).await?;
    if refreshed.snapshot.revision != initial.snapshot.revision {
        return Err(Failure::Stale);
    }
    series(
        &runtime,
        &refreshed,
        &headers,
        job,
        Scope::History,
        now_ms(),
    )?;
    Ok(no_store(Json(
        json!({"step_ms": window.step_ms(), "points": bucket(window, &samples)}),
    )))
}

async fn latest(
    State(runtime): State<Shared>,
    Path(job): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let now = now_ms();
    let initial = policy(&runtime, now).await?;
    let (series_id, placement_start) =
        series(&runtime, &initial, &headers, job, Scope::Metrics, now)?;
    let rows = runtime
        .store
        .range(
            &series_id,
            now.saturating_sub(120_000).max(placement_start),
            now + 1,
        )
        .await?;
    let refreshed = policy(&runtime, now_ms()).await?;
    if refreshed.snapshot.revision != initial.snapshot.revision {
        return Err(Failure::Stale);
    }
    series(
        &runtime,
        &refreshed,
        &headers,
        job,
        Scope::Metrics,
        now_ms(),
    )?;
    let mut rows = rows.into_iter().rev();
    let Some(row) = rows.next() else {
        return Ok(no_store(Json(serde_json::Value::Null)));
    };
    let received = row.first_received_at_ms;
    let (_, current) = row.into_sample();
    let previous = rows
        .next()
        .map(|row| row.into_sample().1)
        .filter(|previous| {
            previous.counters.vcpus == current.counters.vcpus
                && (1..=75_000)
                    .contains(&current.sampled_at_ms.saturating_sub(previous.sampled_at_ms))
        });
    #[derive(serde::Serialize)]
    struct Latest {
        #[serde(flatten)]
        current: Sample,
        previous_sample: Option<Sample>,
        received_at_ms: u64,
        stale: bool,
    }
    Ok(no_store(Json(Latest {
        stale: now - current.sampled_at_ms >= 15_000,
        current,
        previous_sample: previous,
        received_at_ms: received,
    })))
}

pub fn management(runtime: Shared) -> Router {
    Router::new()
        .route("/livez", get(super::live))
        .route("/readyz", get(common_ready))
        .route("/readyz/write", get(write_ready))
        .route("/ingest/v1/batches", post(ingest))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(runtime)
}

pub fn query(runtime: Shared) -> Router {
    Router::new()
        .route("/livez", get(super::live))
        .route("/readyz", get(common_ready))
        .route("/readyz/read", get(read_ready))
        .route("/monitor/v1/instances/{job}/history", get(history))
        .route("/monitor/v1/instances/{job}/metrics", get(latest))
        .with_state(runtime)
}
