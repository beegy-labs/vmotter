//! Authorization decisions over a current Master policy snapshot.

use crate::{
    Batch, Kind,
    token::{Claims, Scope, ScopeType},
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use uuid::Uuid;

pub const POLICY_FRESHNESS_MS: u64 = 30_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Master,
    Node,
    Edge,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Sender {
    pub role: Role,
    pub host_id: Uuid,
    pub certificate_sha256: [u8; 32],
    pub valid_until_ms: u64,
    pub host_collector: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_id: Option<Uuid>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Placement {
    pub job_id: Uuid,
    pub resource_id: Uuid,
    pub project_id: Uuid,
    pub source_id: String,
    pub generation: u64,
    pub from_ms: u64,
    pub until_ms: Option<u64>,
    pub store_metrics: bool,
}

impl Placement {
    fn contains(&self, time: u64) -> bool {
        self.from_ms <= time && self.until_ms.is_none_or(|until| time < until)
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SessionGrant {
    pub user_id: Uuid,
    pub permission_version: u64,
    pub valid_until_ms: u64,
    pub installation: BTreeSet<Scope>,
    pub projects: HashMap<Uuid, BTreeSet<Scope>>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub all_projects: BTreeSet<Scope>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Snapshot {
    pub installation_id: Uuid,
    pub revision: u64,
    pub issued_at_ms: u64,
    pub valid_until_ms: u64,
    pub senders: HashMap<String, Sender>,
    pub placements: HashMap<Uuid, Vec<Placement>>,
    pub sessions: HashMap<Uuid, SessionGrant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Denied {
    Stale,
    Identity,
    Scope,
    Missing,
}

impl Snapshot {
    pub fn check_freshness(&self, now_ms: u64) -> Result<(), Denied> {
        if self.issued_at_ms > now_ms
            || now_ms >= self.valid_until_ms
            || now_ms - self.issued_at_ms >= POLICY_FRESHNESS_MS
        {
            return Err(Denied::Stale);
        }
        Ok(())
    }

    /// The fingerprint comes from the verified peer certificate, independent
    /// of sender-supplied headers or the JSON body.
    pub fn authorize_batch(
        &self,
        batch: &Batch,
        fingerprint: &[u8; 32],
        now_ms: u64,
    ) -> Result<Option<Uuid>, Denied> {
        self.check_freshness(now_ms)?;
        let sender = self
            .senders
            .get(&batch.source_id)
            .filter(|sender| {
                sender.valid_until_ms > now_ms && sender.certificate_sha256 == *fingerprint
            })
            .ok_or(Denied::Identity)?;
        match batch.kind {
            Kind::HostMetrics if sender.host_collector && sender.host_id == batch.resource_id => {
                Ok(None)
            }
            Kind::ServiceMetrics
                if sender.service_id == Some(batch.resource_id)
                    && matches!(sender.role, Role::Master | Role::Edge)
                    && batch.generation == 1 =>
            {
                Ok(None)
            }
            Kind::ServiceMetrics => Err(Denied::Scope),
            Kind::HostMetrics => Err(Denied::Scope),
            Kind::InstanceMetrics if sender.role == Role::Node => {
                let placements = self
                    .placements
                    .get(&batch.resource_id)
                    .ok_or(Denied::Missing)?;
                let mut active = placements
                    .iter()
                    .filter(|placement| placement.contains(now_ms));
                let current = active
                    .next()
                    .filter(|placement| placement.store_metrics)
                    .ok_or(Denied::Scope)?;
                if active.next().is_some() {
                    return Err(Denied::Scope);
                }
                let mut matches = placements.iter().filter(|placement| {
                    placement.resource_id == batch.resource_id
                        && placement.source_id == batch.source_id
                        && placement.generation == batch.generation
                        && placement.store_metrics
                        && batch
                            .records
                            .iter()
                            .all(|sample| placement.contains(sample.sampled_at_ms))
                });
                let placement = matches.next().ok_or(Denied::Scope)?;
                if matches.next().is_some()
                    || current.project_id != placement.project_id
                    || current.job_id != placement.job_id
                {
                    return Err(Denied::Scope);
                }
                Ok(Some(placement.project_id))
            }
            Kind::InstanceMetrics => Err(Denied::Scope),
        }
    }

    /// Claims must already have passed signature and lifetime verification.
    pub fn authorize(&self, claims: &Claims, scope: Scope, now_ms: u64) -> Result<(), Denied> {
        self.check_freshness(now_ms)?;
        if self.installation_id != claims.installation_id {
            return Err(Denied::Identity);
        }
        let grant = self
            .sessions
            .get(&claims.session_id)
            .filter(|grant| {
                grant.valid_until_ms > now_ms
                    && grant.user_id == claims.sub
                    && grant.permission_version == claims.permission_version
            })
            .ok_or(Denied::Identity)?;
        let grants = match (claims.scope_type, claims.project_id) {
            (ScopeType::Installation, None) => Some(&grant.installation),
            (ScopeType::Project, Some(project)) => {
                grant.projects.get(&project).or(Some(&grant.all_projects))
            }
            _ => None,
        };
        if !claims.scopes.contains(&scope) || !grants.is_some_and(|scopes| scopes.contains(&scope))
        {
            return Err(Denied::Scope);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::token::Scope;

    #[test]
    fn rejects_removed_or_changed_session_and_cross_project_scope() {
        let installation_id = Uuid::from_u128(1);
        let sub = Uuid::from_u128(2);
        let session_id = Uuid::from_u128(3);
        let project = Uuid::from_u128(4);
        let mut snapshot = Snapshot {
            installation_id,
            revision: 1,
            issued_at_ms: 1000,
            valid_until_ms: 31000,
            senders: HashMap::new(),
            placements: HashMap::new(),
            sessions: HashMap::from([(
                session_id,
                SessionGrant {
                    user_id: sub,
                    permission_version: 1,
                    valid_until_ms: 61_000,
                    installation: BTreeSet::new(),
                    all_projects: BTreeSet::new(),
                    projects: HashMap::from([(project, [Scope::Metrics].into())]),
                },
            )]),
        };
        let mut claims = Claims {
            iss: "master".into(),
            aud: "vmotter-monitor".into(),
            sub,
            installation_id,
            scope_type: ScopeType::Project,
            project_id: Some(project),
            scopes: [Scope::Metrics].into(),
            session_id,
            permission_version: 1,
            iat: 1,
            exp: 121,
        };
        assert_eq!(snapshot.authorize(&claims, Scope::Metrics, 1000), Ok(()));
        assert_eq!(
            snapshot.authorize(&claims, Scope::Metrics, 31_000),
            Err(Denied::Stale)
        );
        claims.project_id = Some(Uuid::from_u128(5));
        assert_eq!(
            snapshot.authorize(&claims, Scope::Metrics, 1000),
            Err(Denied::Scope)
        );
        claims.project_id = None;
        claims.scope_type = ScopeType::Installation;
        assert_eq!(
            snapshot.authorize(&claims, Scope::Metrics, 1000),
            Err(Denied::Scope)
        );
        claims.project_id = Some(project);
        claims.scope_type = ScopeType::Project;
        snapshot
            .sessions
            .get_mut(&session_id)
            .unwrap()
            .permission_version += 1;
        assert_eq!(
            snapshot.authorize(&claims, Scope::Metrics, 1000),
            Err(Denied::Identity)
        );
        snapshot.sessions.clear();
        assert_eq!(
            snapshot.authorize(&claims, Scope::Metrics, 1000),
            Err(Denied::Identity)
        );
    }
}

/// Complete policy response from Master to a registered Monitor.
#[derive(Serialize, Deserialize)]
pub struct Policy {
    #[serde(flatten)]
    pub snapshot: Snapshot,
    pub keys: HashMap<String, [u8; 32]>,
    pub metrics_access: HashMap<Uuid, MetricsAccess>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub history_routes: HashMap<Uuid, Vec<HistoryRoute>>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub balancers: HashMap<Uuid, Uuid>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub traffic_targets: HashMap<Uuid, crate::traffic::TrafficTarget>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub traffic_routes: HashMap<Uuid, Vec<crate::traffic::TrafficRoute>>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub serial_logs: BTreeSet<Uuid>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub raw_serial_logs: BTreeSet<Uuid>,
}

impl Policy {
    pub fn authorize_serial(
        &self,
        batch: &crate::logs::SerialBatch,
        fingerprint: &[u8; 32],
        now: u64,
    ) -> Result<&Placement, Denied> {
        self.snapshot.check_freshness(now)?;
        if !self
            .snapshot
            .senders
            .get(&batch.source_id)
            .is_some_and(|sender| {
                sender.role == Role::Node
                    && sender.valid_until_ms > now
                    && sender.certificate_sha256 == *fingerprint
            })
        {
            return Err(Denied::Identity);
        }
        let generations = self
            .snapshot
            .placements
            .get(&batch.resource_id)
            .ok_or(Denied::Missing)?;
        let mut active = generations
            .iter()
            .filter(|placement| placement.contains(now));
        let placement = active.next().ok_or(Denied::Missing)?;
        if active.next().is_some()
            || placement.source_id != batch.source_id
            || placement.generation != batch.generation
            || !self.serial_logs.contains(&placement.job_id)
            || (!self.raw_serial_logs.contains(&placement.job_id)
                && batch.records.iter().any(|record| record.text.is_some()))
            || !batch
                .records
                .iter()
                .all(|record| placement.contains(record.observed_at_ms))
        {
            return Err(Denied::Scope);
        }
        Ok(placement)
    }
}

#[derive(Serialize, Deserialize)]
pub struct HistoryRoute {
    pub resource_id: Uuid,
    pub project_id: Uuid,
    pub legacy_project: String,
    pub legacy: bool,
    pub from_ms: u64,
    pub until_ms: Option<u64>,
}

#[derive(Serialize, Deserialize)]
pub struct MetricsAccess {
    pub metrics: bool,
    pub history: bool,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Lease {
    #[serde(default)]
    pub revision: u64,
    pub issued_at_ms: u64,
    pub valid_until_ms: u64,
    pub source_id: String,
    pub monitor_origins: Vec<String>,
    pub collection_interval_ms: u64,
    pub instances: Vec<Resource>,
    #[serde(default)]
    pub serial_logs: Vec<Resource>,
    #[serde(default)]
    pub raw_serial_logs: BTreeSet<Uuid>,
    #[serde(default)]
    pub replay: Vec<ReplayPlacement>,
    pub host: Option<Resource>,
    #[serde(default)]
    pub service: Option<Service>,
    #[serde(default)]
    pub traffic_endpoints: HashMap<Uuid, TrafficLeaseTarget>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct Resource {
    pub resource_id: Uuid,
    pub generation: u64,
    pub store_metrics: bool,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct ReplayPlacement {
    pub resource_id: Uuid,
    pub generation: u64,
    pub from_ms: u64,
    pub until_ms: u64,
}

pub const POLICY_REVISION_HEADER: &str = "x-vmotter-policy-revision";

#[derive(Clone, Deserialize, Serialize)]
pub struct Service {
    pub resource_id: Uuid,
    pub unit: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub struct TrafficLeaseTarget {
    pub endpoints: Vec<String>,
    pub from_minute_ms: u64,
}
