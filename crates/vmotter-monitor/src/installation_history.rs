use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
    response::Response,
};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use vmotter_observation::token::{Scope, ScopeType};

use crate::{
    api::{Failure, Shared, authorize, no_store, policy},
    sync::now_ms,
};

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Physical,
    Vks,
    Edge,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    kind: Kind,
    hours: u32,
    host: Option<Uuid>,
    cluster: Option<String>,
}

pub(crate) async fn read(
    State(runtime): State<Shared>,
    headers: HeaderMap,
    Query(query): Query<Selection>,
) -> Result<Response, Failure> {
    if !matches!(query.hours, 1 | 6 | 24)
        || (query.host.is_some() && !matches!(query.kind, Kind::Physical))
        || (query.cluster.is_some() && !matches!(query.kind, Kind::Vks))
        || query
            .cluster
            .as_ref()
            .is_some_and(|id| id.is_empty() || id.len() > 253)
    {
        return Err(Failure::Invalid);
    }
    let now = now_ms();
    let policy_before = policy(&runtime, now).await?;
    let claims = authorize(&runtime, &policy_before, &headers, Scope::Metrics, now)?;
    if claims.scope_type != ScopeType::Installation {
        return Err(Failure::Forbidden);
    }
    let from = now.saturating_sub(u64::from(query.hours) * 3_600_000);
    let step = if query.hours == 24 { 300_000 } else { 60_000 };
    let rows = match query.kind {
        Kind::Physical => {
            let hosts: std::collections::BTreeSet<_> = policy_before
                .snapshot
                .senders
                .values()
                .filter(|sender| sender.host_collector && sender.valid_until_ms > now)
                .map(|sender| sender.host_id)
                .filter(|id| query.host.is_none_or(|host| host == *id))
                .collect();
            if query.host.is_some() && hosts.is_empty() {
                return Err(Failure::Missing);
            }
            runtime
                .store
                .physical_history(claims.installation_id, &hosts, from, now, step)
                .await?
        }
        kind => {
            if !runtime.journal {
                return Err(Failure::Missing);
            }
            let action = if matches!(kind, Kind::Vks) {
                "vks_node"
            } else {
                "edge_meter"
            };
            runtime
                .store
                .installation_history(
                    claims.installation_id,
                    action,
                    query.cluster.as_deref().unwrap_or_default(),
                    from,
                    now,
                    step,
                )
                .await?
        }
    };
    let end = now_ms();
    let refreshed = policy(&runtime, end).await?;
    if refreshed.snapshot.revision != policy_before.snapshot.revision {
        return Err(Failure::Stale);
    }
    authorize(&runtime, &refreshed, &headers, Scope::Metrics, end)?;
    Ok(no_store(Json(
        json!({"from_ms":from,"to_ms":now,"step_ms":step,"rows":rows}),
    )))
}
