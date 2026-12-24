use axum::{
    Extension, Json,
    extract::{Path, Query, State, rejection::JsonRejection},
    http::HeaderMap,
    response::Response,
};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use vmotter_monitor::storage::{LogSelection, MetricSeries};
use vmotter_observation::{
    logs::SerialBatch,
    policy::POLICY_REVISION_HEADER,
    tls::VerifiedCertificate,
    token::{Scope, ScopeType},
};

use crate::{
    api::{Failure, Shared, authorize, no_store, policy},
    sync::now_ms,
};

pub async fn ingest(
    State(runtime): State<Shared>,
    Extension(peer): Extension<VerifiedCertificate>,
    headers: HeaderMap,
    request: Result<Json<SerialBatch>, JsonRejection>,
) -> Result<Response, Failure> {
    receive(runtime, peer, headers, request, false).await
}

pub async fn ingest_service(
    State(runtime): State<Shared>,
    Extension(peer): Extension<VerifiedCertificate>,
    headers: HeaderMap,
    request: Result<Json<SerialBatch>, JsonRejection>,
) -> Result<Response, Failure> {
    receive(runtime, peer, headers, request, true).await
}

async fn receive(
    runtime: Shared,
    peer: VerifiedCertificate,
    headers: HeaderMap,
    request: Result<Json<SerialBatch>, JsonRejection>,
    service: bool,
) -> Result<Response, Failure> {
    if !runtime.logs {
        return Err(Failure::Missing);
    }
    let now = now_ms();
    let current = policy(&runtime, now).await?;
    if let Some(value) = headers.get(POLICY_REVISION_HEADER) {
        let revision = value
            .to_str()
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .ok_or(Failure::Invalid)?;
        if revision > current.snapshot.revision {
            return Err(Failure::Stale);
        }
    }
    let Json(batch) = request.map_err(|error| {
        if error.status() == axum::http::StatusCode::PAYLOAD_TOO_LARGE {
            Failure::TooLarge
        } else {
            Failure::Invalid
        }
    })?;
    batch.validate(now).map_err(|error| match error {
        vmotter_observation::Invalid::Limit => Failure::TooLarge,
        _ => Failure::Invalid,
    })?;
    let project_id = if service {
        let sender = current
            .snapshot
            .senders
            .get(&batch.source_id)
            .filter(|sender| sender.certificate_sha256 == peer.0 && sender.valid_until_ms > now)
            .ok_or(Failure::Authentication)?;
        if sender.service_id != Some(batch.resource_id)
            || batch.generation != 1
            || batch.records.iter().any(|record| record.text.is_some())
        {
            return Err(Failure::Forbidden);
        }
        Uuid::nil()
    } else {
        current.authorize_serial(&batch, &peer.0, now)?.project_id
    };
    let series = MetricSeries {
        installation_id: current.snapshot.installation_id,
        project_id,
        resource_id: batch.resource_id,
        generation: batch.generation,
    };
    runtime.store.insert_logs(&series, &batch.records).await?;
    let accepted: Vec<_> = batch.records.iter().map(|record| record.event_id).collect();
    Ok(no_store(Json(json!({"accepted":accepted}))))
}

#[derive(Deserialize)]
pub struct LogQuery {
    hours: Option<u8>,
    from_ms: Option<u64>,
    to_ms: Option<u64>,
    before: Option<String>,
    #[serde(default)]
    raw: bool,
    #[serde(default)]
    export: bool,
    request_id: Option<Uuid>,
}

impl LogQuery {
    fn selection(&self, now: u64) -> Result<LogSelection, Failure> {
        let hours = self.hours.unwrap_or(1);
        if !(1..=24).contains(&hours)
            || (self.hours.is_some() && self.from_ms.is_some())
            || (self.raw && (self.from_ms.is_none() || self.to_ms.is_none()))
        {
            return Err(Failure::Invalid);
        }
        let to = self.to_ms.unwrap_or(now);
        let from = self.from_ms.unwrap_or_else(|| to.saturating_sub(u64::from(hours) * 3_600_000));
        if from >= to || to > now || to - from > 86_400_000 {
            return Err(Failure::Invalid);
        }
        let before = match &self.before {
            None => (to, Uuid::nil()),
            Some(cursor) => {
                let (time, event) = cursor.split_once(':').ok_or(Failure::Invalid)?;
                (
                    time.parse().map_err(|_| Failure::Invalid)?,
                    event.parse().map_err(|_| Failure::Invalid)?,
                )
            }
        };
        Ok(LogSelection {
            from,
            to,
            before,
            raw: self.raw,
        })
    }
}

pub async fn service(
    State(runtime): State<Shared>,
    Path(resource): Path<Uuid>,
    headers: HeaderMap,
    Query(query): Query<LogQuery>,
) -> Result<Response, Failure> {
    if !runtime.logs || resource.is_nil() {
        return Err(Failure::Missing);
    }
    if query.raw || query.export {
        return Err(Failure::Forbidden);
    }
    let now = now_ms();
    let selection = query.selection(now)?;
    let initial = policy(&runtime, now).await?;
    let claims = authorize(&runtime, &initial, &headers, Scope::Logs, now)?;
    if claims.scope_type != ScopeType::Installation {
        return Err(Failure::Forbidden);
    }
    if !initial
        .snapshot
        .senders
        .values()
        .any(|sender| sender.service_id == Some(resource) && sender.valid_until_ms > now)
    {
        return Err(Failure::Missing);
    }
    let series = MetricSeries {
        installation_id: claims.installation_id,
        project_id: Uuid::nil(),
        resource_id: resource,
        generation: 1,
    };
    let items = runtime.store.read_logs(&series, selection).await?;
    let end = now_ms();
    let current = policy(&runtime, end).await?;
    if current.snapshot.revision != initial.snapshot.revision {
        return Err(Failure::Stale);
    }
    authorize(&runtime, &current, &headers, Scope::Logs, end)?;
    Ok(page(items, false))
}

pub async fn serial(
    State(runtime): State<Shared>,
    Path(job): Path<Uuid>,
    headers: HeaderMap,
    Query(query): Query<LogQuery>,
) -> Result<Response, Failure> {
    if !runtime.logs {
        return Err(Failure::Missing);
    }
    let now = now_ms();
    let selection = query.selection(now)?;
    let LogSelection {
        from, to, before, ..
    } = selection;
    let initial = policy(&runtime, now).await?;
    let scope = if query.raw {
        Scope::RawLogs
    } else {
        Scope::Logs
    };
    let claims = authorize(&runtime, &initial, &headers, scope, now)?;
    if claims.scope_type != ScopeType::Project {
        return Err(Failure::Forbidden);
    }
    if !initial.serial_logs.contains(&job) || (query.raw && !initial.raw_serial_logs.contains(&job))
    {
        return Err(Failure::Missing);
    }
    let mut matches = initial
        .snapshot
        .placements
        .values()
        .flatten()
        .filter(|placement| {
            placement.job_id == job
                && Some(placement.project_id) == claims.project_id
                && placement.from_ms <= now
                && placement.until_ms.is_none()
        });
    let placement = matches.next().ok_or(Failure::Missing)?;
    if matches.next().is_some() {
        return Err(Failure::Missing);
    }
    let series = MetricSeries {
        installation_id: claims.installation_id,
        project_id: placement.project_id,
        resource_id: placement.resource_id,
        generation: placement.generation,
    };
    let items = runtime.store.read_logs(&series, selection).await?;
    if query.raw {
        let request_id = query
            .request_id
            .filter(|id| !id.is_nil())
            .ok_or(Failure::Invalid)?;
        let approval = vmotter_observation::logs::AccessApproval {
            request_id,
            actor_id: claims.sub,
            session_id: claims.session_id,
            permission_version: claims.permission_version,
            installation_id: claims.installation_id,
            project_id: placement.project_id,
            job_id: job,
            resource_id: placement.resource_id,
            generation: placement.generation,
            from_ms: from,
            to_ms: to,
            before_ms: before.0,
            before_event: before.1,
            export: query.export,
        };
        match runtime
            .policy
            .approve_log_access(&approval)
            .await
            .map_err(|_| Failure::Unavailable)?
        {
            reqwest::StatusCode::NO_CONTENT => {}
            reqwest::StatusCode::FORBIDDEN => return Err(Failure::Forbidden),
            reqwest::StatusCode::CONFLICT => return Err(Failure::Conflict),
            _ => return Err(Failure::Unavailable),
        }
    }
    let end = now_ms();
    let refreshed = policy(&runtime, end).await?;
    if refreshed.snapshot.revision != initial.snapshot.revision {
        return Err(Failure::Stale);
    }
    authorize(&runtime, &refreshed, &headers, scope, end)?;
    Ok(page(items, query.export))
}

fn page(mut items: Vec<vmotter_observation::logs::SerialRecord>, export: bool) -> Response {
    let next_cursor = if items.len() > 100 {
        items.truncate(100);
        items
            .last()
            .map(|entry| format!("{}:{}", entry.observed_at_ms, entry.event_id))
    } else {
        None
    };
    let mut response = no_store(Json(json!({"items":items,"next_cursor":next_cursor})));
    if export {
        response.headers_mut().insert(
            axum::http::header::CONTENT_DISPOSITION,
            axum::http::HeaderValue::from_static("attachment; filename=vmotter-console-logs.json"),
        );
    }
    response
}
