use axum::{
    Extension, Json,
    extract::{State, rejection::JsonRejection},
    http::HeaderMap,
    response::Response,
};
use serde_json::json;
use vmotter_observation::{
    policy::{POLICY_REVISION_HEADER, Role},
    tls::VerifiedCertificate,
    traffic::TrafficBatch,
};

use crate::{
    api::{Failure, Shared, no_store, policy},
    sync::now_ms,
};

pub async fn ingest(
    State(runtime): State<Shared>,
    Extension(peer): Extension<VerifiedCertificate>,
    headers: HeaderMap,
    request: Result<Json<TrafficBatch>, JsonRejection>,
) -> Result<Response, Failure> {
    if !runtime.journal {
        return Err(Failure::Missing);
    }
    let now = now_ms();
    let policy = policy(&runtime, now).await?;
    if let Some(value) = headers.get(POLICY_REVISION_HEADER) {
        let revision = value
            .to_str()
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .ok_or(Failure::Invalid)?;
        if revision > policy.snapshot.revision {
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
    if !policy
        .snapshot
        .senders
        .get(&batch.source_id)
        .is_some_and(|sender| {
            sender.role == Role::Edge
                && sender.valid_until_ms > now
                && sender.certificate_sha256 == peer.0
        })
    {
        return Err(Failure::Authentication);
    }
    let records = batch
        .records
        .iter()
        .map(|record| {
            let target = policy
                .traffic_targets
                .get(&record.balancer_id)
                .filter(|target| {
                    record.minute_ms >= target.from_minute_ms
                        && target.endpoints.contains(&record.hostname)
                })
                .ok_or(Failure::Forbidden)?;
            Ok((target.project_id, record))
        })
        .collect::<Result<Vec<_>, Failure>>()?;
    runtime
        .store
        .insert_traffic(policy.snapshot.installation_id, &batch.source_id, &records)
        .await?;
    let accepted: Vec<_> = batch.records.iter().map(|record| record.event_id).collect();
    Ok(no_store(Json(json!({"accepted":accepted}))))
}
