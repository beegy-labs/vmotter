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
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, OnceCell};
use uuid::Uuid;
use vmotter_monitor::storage::{JournalSelection, MetricSeries, MetricsStore, StorageError};
use vmotter_observation::tls::VerifiedCertificate;
use vmotter_observation::{
    Ingest, MAX_BODY_BYTES, Sample,
    history::{Point, Window, bucket},
    policy::{Denied, POLICY_REVISION_HEADER},
    token::{self, Scope, ScopeType},
};

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
struct HistoryKey {
    series: MetricSeries,
    job: Uuid,
    from: u64,
    to: u64,
    step: u64,
    revision: u64,
}

type HistoryResult = Arc<OnceCell<Vec<Point>>>;

#[derive(Default)]
pub(crate) struct HistoryCache {
    pages: Mutex<HashMap<HistoryKey, (Instant, HistoryResult)>>,
}

impl HistoryCache {
    async fn page(&self, key: HistoryKey) -> HistoryResult {
        let mut pages = self.pages.lock().await;
        let now = Instant::now();
        pages.retain(|_, (created, _)| now.duration_since(*created) < Duration::from_secs(5));
        if let Some((_, page)) = pages.get(&key) {
            return page.clone();
        }
        let page = Arc::new(OnceCell::new());
        if pages.len() < 32 {
            pages.insert(key, (now, page.clone()));
        }
        page
    }
}

pub struct Runtime {
    pub logs: bool,
    pub history: HistoryCache,
    pub journal: bool,
    pub policy: PolicySync,
    pub store: MetricsStore,
}

pub(crate) type Shared = Arc<Runtime>;

#[derive(Clone, Copy)]
pub(crate) enum Failure {
    Authentication,
    Conflict,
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
            Self::Conflict => (StatusCode::CONFLICT, "request_conflict"),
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

pub(crate) fn no_store(result: impl IntoResponse) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], result).into_response()
}

pub(crate) async fn policy(runtime: &Runtime, now: u64) -> Result<Arc<Policy>, Failure> {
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
    headers: HeaderMap,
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
    if let Some(value) = headers.get(POLICY_REVISION_HEADER) {
        let generation = value
            .to_str()
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .ok_or(Failure::Invalid)?;
        if generation > policy.snapshot.revision {
            return Err(Failure::Stale);
        }
    }
    match request.validate(now) {
        Ok(()) => {}
        Err(vmotter_observation::Invalid::Limit) => return Err(Failure::TooLarge),
        Err(_) => return Err(Failure::Invalid),
    }
    // An observer can reload a renewed certificate before the next policy
    // refresh. Treat identity mismatch as retryable, without accepting a batch.
    if request.batches.iter().any(|batch| {
        policy
            .snapshot
            .senders
            .get(&batch.source_id)
            .is_some_and(|sender| {
                sender.valid_until_ms > now && sender.certificate_sha256 != peer.0
            })
    }) {
        return Ok(StatusCode::UNAUTHORIZED.into_response());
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

pub(crate) fn authorize(
    runtime: &Runtime,
    policy: &Policy,
    headers: &HeaderMap,
    scope: Scope,
    now: u64,
) -> Result<token::Claims, Failure> {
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
    match policy.snapshot.authorize(&claims, scope, now) {
        Err(vmotter_observation::policy::Denied::Identity)
            if !policy.snapshot.sessions.contains_key(&claims.session_id)
                && claims.iat.saturating_mul(1_000).saturating_add(999) >= policy.snapshot.issued_at_ms =>
        {
            // A valid newly issued token can arrive before Monitor has the session in its policy.
            return Err(Failure::Stale);
        }
        result => result?,
    }
    Ok(claims)
}

fn series(
    runtime: &Runtime,
    policy: &Policy,
    headers: &HeaderMap,
    job: Uuid,
    scope: Scope,
    now: u64,
) -> Result<(MetricSeries, u64), Failure> {
    let claims = authorize(runtime, policy, headers, scope, now)?;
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
    let (series_id, _) = series(&runtime, &initial, &headers, job, Scope::History, now)?;
    let to = query.to_ms.unwrap_or(now / 5000 * 5000);
    let hours = query.hours.unwrap_or(1);
    if !(1..=24).contains(&hours) || (query.hours.is_some() && query.from_ms.is_some()) {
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
    let key = HistoryKey {
        series: series_id,
        job,
        from,
        to,
        step: window.step_ms(),
        revision: initial.snapshot.revision,
    };
    let page = runtime.history.page(key).await;
    let points = page
        .get_or_try_init(|| read_history(&runtime, &initial, key, window))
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
        Scope::History,
        now_ms(),
    )?;
    Ok(no_store(Json(
        json!({"step_ms": window.step_ms(), "points": points}),
    )))
}

async fn read_history(
    runtime: &Runtime,
    initial: &Policy,
    key: HistoryKey,
    window: Window,
) -> Result<Vec<Point>, Failure> {
    let HistoryKey {
        series: series_id,
        job,
        from,
        to,
        ..
    } = key;
    let generations: Vec<_> = initial.snapshot.placements[&series_id.resource_id]
        .iter()
        .filter(|placement| {
            placement.job_id == job
                && placement.project_id == series_id.project_id
                && placement.store_metrics
                && placement.from_ms < to
                && placement
                    .until_ms
                    .is_none_or(|end| end > from.saturating_sub(75_000))
        })
        .map(|placement| placement.generation)
        .collect();
    let routes: Vec<_> = initial
        .history_routes
        .get(&job)
        .into_iter()
        .flatten()
        .filter(|route| {
            route.project_id == series_id.project_id
                && route.resource_id == series_id.resource_id
                && route.from_ms < to
                && route
                    .until_ms
                    .is_none_or(|end| end > from.saturating_sub(75_000))
        })
        .collect();
    if routes.len() > 32 {
        return Err(Failure::Busy);
    }
    let mut stored = Vec::new();
    if !generations.is_empty() {
        let baseline = from.saturating_sub(75_000);
        if baseline < from
            && let Some(row) = runtime
                .store
                .range_generations(&series_id, &generations, baseline, from)
                .await?
                .pop()
        {
            stored.push(row.into_sample());
        }
        stored.extend(
            runtime
                .store
                .range_generations(&series_id, &generations, from, to)
                .await?
                .into_iter()
                .map(|row| row.into_sample()),
        );
    }
    let mut samples = Vec::new();
    let mut segments = HashMap::new();
    for (generation, sample) in stored {
        let segment = routes.iter().position(|route| {
            sample.sampled_at_ms >= route.from_ms
                && route.until_ms.is_none_or(|end| sample.sampled_at_ms < end)
        });
        if segment.is_some_and(|index| routes[index].legacy) {
            continue;
        }
        // A missing timeline never permits a guess at old project ownership.
        if segment.is_none()
            && routes
                .iter()
                .any(|route| route.from_ms > sample.sampled_at_ms)
        {
            continue;
        }
        let next = segments.len() as u64 + 1;
        let tag = *segments.entry((segment, generation)).or_insert(next);
        samples.push((tag, sample));
    }
    let mut tag = segments.len() as u64 + 1;
    for route in routes.into_iter().filter(|route| route.legacy) {
        let begin = route.from_ms.max(from);
        let end = route.until_ms.unwrap_or(to).min(to);
        if begin < end {
            samples.extend(
                runtime
                    .store
                    .legacy_range(&route.legacy_project, route.resource_id, begin, end)
                    .await?
                    .into_iter()
                    .map(|sample| (tag, sample)),
            );
            tag += 1;
        }
    }
    samples.sort_unstable_by_key(|(_, sample)| sample.sampled_at_ms);
    Ok(bucket(window, &samples))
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
        stale: now.saturating_sub(current.sampled_at_ms) >= 15_000,
        current,
        previous_sample: previous,
        received_at_ms: received,
    })))
}

async fn host_metrics(
    State(runtime): State<Shared>,
    Path(host): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    installation_metrics(
        &runtime,
        host,
        headers,
        vmotter_observation::Kind::HostMetrics,
    )
    .await
}

async fn service_metrics(
    State(runtime): State<Shared>,
    Path(service): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    installation_metrics(
        &runtime,
        service,
        headers,
        vmotter_observation::Kind::ServiceMetrics,
    )
    .await
}

async fn installation_metrics(
    runtime: &Runtime,
    id: Uuid,
    headers: HeaderMap,
    kind: vmotter_observation::Kind,
) -> Result<Response, Failure> {
    let now = now_ms();
    let initial = policy(runtime, now).await?;
    let claims = authorize(runtime, &initial, &headers, Scope::Metrics, now)?;
    if claims.scope_type != ScopeType::Installation {
        return Err(Failure::Forbidden);
    }
    if !initial.snapshot.senders.values().any(|sender| {
        sender.valid_until_ms > now
            && match kind {
                vmotter_observation::Kind::HostMetrics => {
                    sender.host_id == id && sender.host_collector
                }
                vmotter_observation::Kind::ServiceMetrics => sender.service_id == Some(id),
                _ => false,
            }
    }) {
        return Err(Failure::Missing);
    }
    let series = MetricSeries {
        installation_id: claims.installation_id,
        project_id: Uuid::nil(),
        resource_id: id,
        generation: 1,
    };
    let rows = runtime
        .store
        .range_typed(&series, &[1], kind, now.saturating_sub(120_000), now + 1)
        .await?;
    let end = now_ms();
    let refreshed = policy(runtime, end).await?;
    if refreshed.snapshot.revision != initial.snapshot.revision {
        return Err(Failure::Stale);
    }
    authorize(runtime, &refreshed, &headers, Scope::Metrics, end)?;
    let mut rows = rows.into_iter().rev();
    let Some(row) = rows.next() else {
        return Ok(no_store(Json(serde_json::Value::Null)));
    };
    let (_, current) = row.into_sample();
    let previous = rows.next().map(|row| row.into_sample().1);
    Ok(no_store(Json(
        json!({"current":current,"previous_sample":previous}),
    )))
}

#[derive(Deserialize)]
struct JournalQuery {
    hours: Option<u8>,
    from_ms: Option<i64>,
    to_ms: Option<i64>,
    before: Option<i64>,
}

impl JournalQuery {
    fn window(&self, now: u64) -> Result<(i64, i64), Failure> {
        let latest = i64::try_from(now).map_err(|_| Failure::Unavailable)?;
        let to = self.to_ms.unwrap_or(latest);
        let hours = self.hours.unwrap_or(1);
        if !(1..=24).contains(&hours) || (self.hours.is_some() && self.from_ms.is_some()) {
            return Err(Failure::Invalid);
        }
        let from = self
            .from_ms
            .unwrap_or_else(|| to.saturating_sub(i64::from(hours) * 3_600_000));
        if from < 0 || to > latest || from >= to || to - from > 86_400_000 {
            return Err(Failure::Invalid);
        }
        Ok((from, to))
    }
}

async fn audit(
    State(runtime): State<Shared>,
    headers: HeaderMap,
    Query(query): Query<JournalQuery>,
) -> Result<Response, Failure> {
    journal_page(&runtime, headers, query, None).await
}

async fn events(
    State(runtime): State<Shared>,
    Path(resource): Path<Uuid>,
    headers: HeaderMap,
    Query(query): Query<JournalQuery>,
) -> Result<Response, Failure> {
    if resource.is_nil() {
        return Err(Failure::Missing);
    }
    journal_page(&runtime, headers, query, Some(resource)).await
}

async fn journal_page(
    runtime: &Runtime,
    headers: HeaderMap,
    query: JournalQuery,
    resource: Option<Uuid>,
) -> Result<Response, Failure> {
    use vmotter_observation::journal::Kind;
    if !runtime.journal {
        return Err(Failure::Missing);
    }
    let now = now_ms();
    let (from, to) = query.window(now)?;
    let before = query.before.unwrap_or(i64::MAX);
    if before <= 0 {
        return Err(Failure::Invalid);
    }
    let (scope, kind, expected) = if resource.is_some() {
        (Scope::Events, Kind::Event, ScopeType::Project)
    } else {
        (Scope::Audit, Kind::Audit, ScopeType::Installation)
    };
    let initial = policy(runtime, now).await?;
    let claims = authorize(runtime, &initial, &headers, scope, now)?;
    if claims.scope_type != expected {
        return Err(Failure::Forbidden);
    }
    if let Some(job) = resource
        && !initial
            .snapshot
            .placements
            .values()
            .flatten()
            .any(|placement| {
                placement.job_id == job
                    && Some(placement.project_id) == claims.project_id
                    && placement.from_ms <= now
                    && placement.until_ms.is_none()
            })
    {
        return Err(Failure::Missing);
    }
    let mut items = runtime
        .store
        .read_journal(
            claims.installation_id,
            &JournalSelection {
                kind,
                project: claims.project_id,
                resource,
                before,
                from,
                to,
            },
        )
        .await?;
    let end = now_ms();
    let refreshed = policy(runtime, end).await?;
    if refreshed.snapshot.revision != initial.snapshot.revision {
        return Err(Failure::Stale);
    }
    authorize(runtime, &refreshed, &headers, scope, end)?;
    let next_cursor = if items.len() > 100 {
        items.truncate(100);
        items.last().map(|entry| entry.id.to_string())
    } else {
        None
    };
    Ok(no_store(Json(
        json!({"items":items,"next_cursor":next_cursor}),
    )))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FleetEventsQuery {
    region: Option<String>,
    q: Option<String>,
    offset: Option<i64>,
    anchor: Option<i64>,
    event: Option<i64>,
    host: Option<Uuid>,
    #[serde(default)]
    recent: bool,
}

async fn fleet_events(
    State(runtime): State<Shared>,
    headers: HeaderMap,
    Query(query): Query<FleetEventsQuery>,
) -> Result<Response, Failure> {
    if !runtime.journal {
        return Err(Failure::Missing);
    }
    let region = query.region.as_deref().unwrap_or_default();
    let search = query.q.as_deref().unwrap_or_default().trim();
    let offset = query.offset.unwrap_or_default();
    if (query.region.is_some() && region != "unassigned" && region.parse::<Uuid>().is_err())
        || search.len() > 253 || !(0..=1_000_000).contains(&offset)
        || query.anchor.is_some_and(|value| value < 0)
        || query.event.is_some_and(|value| value <= 0)
        || query.recent && (offset != 0 || query.anchor.is_some() || query.event.is_some())
    {
        return Err(Failure::Invalid);
    }
    let now = now_ms();
    let initial = policy(&runtime, now).await?;
    let claims = authorize(&runtime, &initial, &headers, Scope::Events, now)?;
    if claims.scope_type != ScopeType::Installation {
        return Err(Failure::Forbidden);
    }
    let page = runtime.store.fleet_events(claims.installation_id, &vmotter_monitor::storage::FleetEventSelection {
        region, search, host: query.host.unwrap_or_default(), offset,
        anchor: query.anchor.unwrap_or_default(), event: query.event.unwrap_or_default(), recent: query.recent,
    }).await?;
    let end = now_ms();
    let refreshed = policy(&runtime, end).await?;
    if refreshed.snapshot.revision != initial.snapshot.revision {
        return Err(Failure::Stale);
    }
    authorize(&runtime, &refreshed, &headers, Scope::Events, end)?;
    Ok(no_store(Json(page)))
}

async fn traffic(
    State(runtime): State<Shared>,
    Path(balancer): Path<Uuid>,
    headers: HeaderMap,
    Query(query): Query<JournalQuery>,
) -> Result<Response, Failure> {
    if !runtime.journal || balancer.is_nil() {
        return Err(Failure::Missing);
    }
    let now = now_ms();
    let (from, to) = query.window(now)?;
    let initial = policy(&runtime, now).await?;
    let claims = authorize(&runtime, &initial, &headers, Scope::Traffic, now)?;
    if claims.scope_type != ScopeType::Project
        || claims.project_id.is_none()
        || initial.balancers.get(&balancer) != claims.project_id.as_ref()
    {
        return Err(Failure::Missing);
    }
    let direct = initial.traffic_targets.get(&balancer);
    let fallback = direct.map(|target| vmotter_observation::traffic::TrafficRoute {
        from_minute_ms: target.from_minute_ms,
        until_minute_ms: None,
    });
    let routes = initial
        .traffic_routes
        .get(&balancer)
        .map(Vec::as_slice)
        .unwrap_or_else(|| fallback.as_slice());
    let selection = JournalSelection {
        kind: vmotter_observation::journal::Kind::Traffic,
        project: claims.project_id,
        resource: Some(balancer),
        before: i64::MAX,
        from,
        to,
    };
    let from_ms = u64::try_from(from).map_err(|_| Failure::Invalid)?;
    let to_ms = u64::try_from(to).map_err(|_| Failure::Invalid)?;
    let (legacy, edge) = tokio::try_join!(
        async {
            if routes.iter().any(|route| {
                route.contains(from_ms) && route.until_minute_ms.is_none_or(|end| end >= to_ms)
            }) {
                return Ok(Vec::new());
            }
            runtime
                .store
                .traffic_windows(claims.installation_id, &selection)
                .await
        },
        async {
            if !routes.iter().any(|route| {
                route.from_minute_ms < to_ms
                    && route.until_minute_ms.is_none_or(|end| from_ms < end)
            }) {
                return Ok(Vec::new());
            }
            runtime
                .store
                .direct_traffic_windows(claims.installation_id, &selection)
                .await
        },
    )?;
    let mut windows = std::collections::BTreeMap::new();
    for (is_direct, records) in [(false, legacy), (true, edge)] {
        for record in records {
            let start = record["window_start"]
                .as_u64()
                .or_else(|| record["window_start"].as_str()?.parse().ok())
                .and_then(|seconds| seconds.checked_mul(1000))
                .ok_or(Failure::Unavailable)?;
            if routes.iter().any(|route| route.contains(start)) == is_direct {
                windows.insert(start, record);
            }
        }
    }
    let windows = windows.into_values().collect::<Vec<_>>();
    let expected_edges = direct.map(|_| {
        initial
            .snapshot
            .senders
            .values()
            .filter(|sender| {
                sender.role == vmotter_observation::policy::Role::Edge
                    && sender.valid_until_ms > now
            })
            .count()
    });
    let end = now_ms();
    let refreshed = policy(&runtime, end).await?;
    if refreshed.snapshot.revision != initial.snapshot.revision {
        return Err(Failure::Stale);
    }
    authorize(&runtime, &refreshed, &headers, Scope::Traffic, end)?;
    Ok(no_store(Json(
        json!({"windows":windows,"expected_edges":expected_edges}),
    )))
}

pub fn management(runtime: Shared) -> Router {
    Router::new()
        .route("/livez", get(super::live))
        .route("/readyz", get(common_ready))
        .route("/readyz/write", get(write_ready))
        .route("/ingest/v1/batches", post(ingest))
        .route("/ingest/v1/serial", post(crate::logs::ingest))
        .route("/ingest/v1/service-logs", post(crate::logs::ingest_service))
        .route("/ingest/v1/traffic", post(crate::traffic::ingest))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(runtime)
}

pub fn query(runtime: Shared) -> Router {
    Router::new()
        .route("/livez", get(super::live))
        .route("/readyz", get(common_ready))
        .route("/readyz/read", get(read_ready))
        .route("/monitor/v1/instances/{job}/history", get(history))
        .route("/monitor/v1/hosts/{id}/metrics", get(host_metrics))
        .route("/monitor/v1/services/{id}/metrics", get(service_metrics))
        .route("/monitor/v1/instances/{job}/events", get(events))
        .route("/monitor/v1/instances/{job}/logs", get(crate::logs::serial))
        .route("/monitor/v1/services/{id}/logs", get(crate::logs::service))
        .route("/monitor/v1/audit", get(audit))
        .route("/monitor/v1/fleet/events", get(fleet_events))
        .route("/monitor/v1/installation/history", get(crate::installation_history::read))
        .route("/monitor/v1/load-balancers/{id}/traffic", get(traffic))
        .route("/monitor/v1/instances/{job}/metrics", get(latest))
        .with_state(runtime)
}
