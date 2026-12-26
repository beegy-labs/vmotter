use super::{
    ApiError, App,
    observation_registration::{self, Authority, Issuer},
};
use crate::identity::auth::{self, Role as AccountRole, derive_id};
use anyhow::{Context, Result, ensure};
use axum::{
    Extension, Json, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
    routing::get,
};
use postgres::Transaction;
use ring::{
    digest,
    signature::{Ed25519KeyPair, KeyPair},
};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs,
    net::SocketAddr,
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use tokio::{net::TcpListener, sync::RwLock, task};
use uuid::Uuid;
use vmotter_observation::{
    METRICS_RETENTION_MS,
    policy::{
        HistoryRoute, Lease, MetricsAccess, POLICY_FRESHNESS_MS, Placement, Policy,
        ReplayPlacement, Resource, Role, Sender, Service, SessionGrant, Snapshot,
        TrafficLeaseTarget,
    },
    tls::{self, TlsSettings, VerifiedCertificate},
    token::{self, Claims, Scope, ScopeType},
};

const DEFAULT_COLLECTION_MS: u64 = 5_000;
const QUERY_URL: &str = "/monitor/v1";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    listen: SocketAddr,
    tls: TlsSettings,
    issuer: String,
    key_id: String,
    signing_key: PathBuf,
    #[serde(default)]
    previous_keys: HashMap<String, [u8; 32]>,
    monitor_origins: Vec<String>,
    #[serde(default)]
    monitor_locations: BTreeMap<String, MonitorLocation>,
    #[serde(default)]
    monitors: Vec<ClientIdentity>,
    enrollment: Option<Issuer>,
    #[serde(default)]
    audit_read: bool,
    #[serde(default)]
    raw_log_read: bool,
    #[serde(default)]
    collect_instance_metrics: bool,
    #[serde(default)]
    collect_instance_logs: bool,
    #[serde(default)]
    collect_balancer_traffic: bool,
    #[serde(default)]
    nodes: BTreeMap<String, Node>,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct MonitorLocation {
    region_id: Uuid,
    zone_id: Uuid,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClientIdentity {
    certificate_sha256: [u8; 32],
    valid_until_ms: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Node {
    host_id: Uuid,
    identity: ClientIdentity,
    #[serde(default)]
    host_collector: bool,
}

pub(super) struct Master {
    issuer: String,
    key_id: String,
    key: Ed25519KeyPair,
    keys: HashMap<String, [u8; 32]>,
    monitor_origins: Vec<String>,
    monitor_locations: BTreeMap<String, MonitorLocation>,
    monitors: HashMap<[u8; 32], u64>,
    nodes: BTreeMap<String, Node>,
    viewer_fingerprint: Option<[u8; 32]>,
    pub(super) authority: Option<Authority>,
    audit_read: bool,
    pub(super) raw_log_read: bool,
    collect_instance_metrics: bool,
    collect_instance_logs: bool,
    collect_balancer_traffic: bool,
    private_balancer_suffix: Option<String>,
    policy: RwLock<Option<Arc<Policy>>>,
}

impl Settings {
    pub(super) fn prepare(
        self,
        viewer_fingerprint: Option<[u8; 32]>,
        private_balancer_suffix: Option<String>,
    ) -> Result<(Arc<Master>, SocketAddr, tls::Acceptor)> {
        let authority = self.enrollment.map(Authority::new).transpose()?;
        let tls = if authority.is_some() {
            tls::enrollment_acceptor(self.tls)?
        } else {
            tls::acceptor(self.tls)?
        };
        let mut identities = HashSet::new();
        let mut hosts = HashSet::new();
        ensure!(
            self.listen.port() != 0,
            "Master observation listener requires a port"
        );
        ensure!(
            !self.issuer.is_empty(),
            "Master observation issuer is empty"
        );
        ensure!(
            !self.key_id.is_empty()
                && self.key_id.len() <= 64
                && self
                    .key_id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')),
            "invalid Master observation key ID"
        );
        ensure!(
            (!self.monitors.is_empty() || authority.is_some())
                && self
                    .monitors
                    .iter()
                    .all(|peer| identities.insert(peer.certificate_sha256)),
            "configure distinct Monitor identities"
        );
        ensure!(
            self.nodes.values().all(|node| !node.host_id.is_nil()
                && hosts.insert(node.host_id)
                && identities.insert(node.identity.certificate_sha256)),
            "configure distinct Node hosts and certificates"
        );
        ensure!(
            !self.monitor_origins.is_empty()
                && self.monitor_origins.len() <= 16
                && self
                    .monitor_origins
                    .iter()
                    .all(|origin| tls::management_origin(origin).is_ok()),
            "configure HTTPS Monitor origins"
        );
        ensure!(
            self.monitor_locations.is_empty()
                || (self.monitor_locations.len() == self.monitor_origins.len()
                    && self.monitor_origins.iter().all(|origin| self
                        .monitor_locations
                        .get(origin)
                        .is_some_and(
                            |location| !location.region_id.is_nil() && !location.zone_id.is_nil()
                        ))),
            "configure a region and zone for each Monitor origin"
        );
        let key_bytes =
            fs::read(self.signing_key).context("read Master observation signing key")?;
        let key = Ed25519KeyPair::from_pkcs8_maybe_unchecked(&key_bytes)
            .map_err(|_| anyhow::anyhow!("invalid Master observation signing key"))?;
        let mut keys = self.previous_keys;
        ensure!(
            keys.insert(self.key_id.clone(), key.public_key().as_ref().try_into()?)
                .is_none(),
            "Master observation key IDs overlap"
        );
        let master = Arc::new(Master {
            issuer: self.issuer,
            key_id: self.key_id,
            key,
            keys,
            monitor_origins: self.monitor_origins,
            monitor_locations: self.monitor_locations,
            monitors: self
                .monitors
                .into_iter()
                .map(|peer| (peer.certificate_sha256, peer.valid_until_ms))
                .collect(),
            nodes: self.nodes,
            authority,
            audit_read: self.audit_read,
            raw_log_read: self.raw_log_read,
            collect_instance_metrics: self.collect_instance_metrics,
            collect_instance_logs: self.collect_instance_logs,
            collect_balancer_traffic: self.collect_balancer_traffic,
            private_balancer_suffix,
            viewer_fingerprint,
            policy: RwLock::new(None),
        });
        Ok((master, self.listen, tls))
    }
}

pub(super) async fn serve(
    master: Arc<Master>,
    listener: TcpListener,
    acceptor: tls::Acceptor,
) -> Result<()> {
    let background = master.clone();
    let refresh = async move {
        let mut interval = crate::clock::delayed_interval(Duration::from_secs(2));
        loop {
            interval.tick().await;
            let master = background.clone();
            match task::spawn_blocking(move || master.build_policy()).await {
                Ok(Ok(policy)) => *background.policy.write().await = Some(Arc::new(policy)),
                _ => eprintln!("VMOtter Master observation policy refresh failed"),
            }
        }
    };
    let router = Router::new()
        .route("/api/internal/monitor/v1/state", get(state))
        .route("/api/internal/monitor/v1/journal", get(journal))
        .route(
            "/api/internal/monitor/v1/audit-access",
            axum::routing::post(super::observation_audit::approve),
        )
        .route("/api/internal/monitor/v1/config", get(config))
        .route(
            "/api/internal/monitor/v1/enroll",
            axum::routing::post(observation_registration::enroll),
        )
        .route(
            "/api/internal/monitor/v1/renew",
            axum::routing::post(observation_registration::renew),
        )
        .layer(axum::extract::DefaultBodyLimit::max(16 * 1024))
        .with_state(master);
    tokio::select! {
        result = tls::serve(listener, router, acceptor) => result?,
        _ = refresh => unreachable!(),
    }
    Ok(())
}

pub(super) fn epoch_ms() -> u64 {
    std::time::UNIX_EPOCH
        .elapsed()
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

fn account_id(installation: Uuid, role: AccountRole, project: Option<Uuid>) -> Uuid {
    match role {
        AccountRole::Admin => crate::identity::auth::legacy_admin_id(installation),
        AccountRole::Viewer => derive_id(b"monitor:legacy-viewer:", installation.as_bytes()),
        AccountRole::Project => derive_id(
            b"monitor:legacy-project:",
            project.expect("project session").as_bytes(),
        ),
    }
}

fn read_scopes() -> BTreeSet<Scope> {
    [
        Scope::Metrics,
        Scope::History,
        Scope::Events,
        Scope::Traffic,
        Scope::Logs,
    ]
    .into()
}

fn installation_scopes(role: AccountRole, audit_enabled: bool) -> BTreeSet<Scope> {
    let mut scopes = BTreeSet::new();
    if matches!(role, AccountRole::Admin | AccountRole::Viewer) {
        scopes.insert(Scope::Metrics);
        scopes.insert(Scope::Events);
        if role == AccountRole::Admin {
            scopes.insert(Scope::Logs);
        }
    }
    if role == AccountRole::Admin && audit_enabled {
        scopes.insert(Scope::Audit);
    }
    scopes
}

fn project_scopes(role: AccountRole, raw_enabled: bool) -> BTreeSet<Scope> {
    let mut scopes = read_scopes();
    if role == AccountRole::Admin && raw_enabled {
        scopes.insert(Scope::RawLogs);
    }
    scopes
}

fn parse_role(value: &str) -> AccountRole {
    match value {
        "admin" => AccountRole::Admin,
        "viewer" => AccountRole::Viewer,
        _ => AccountRole::Project,
    }
}

pub(super) const SESSION_ROWS: &str = "
    SELECT 'admin'::text AS role, token_hash, NULL::uuid AS project, expires_at, NULL::uuid AS user_id, 1::bigint AS version
    FROM vmotter.admin_sessions
    UNION ALL
    SELECT 'viewer'::text, token_hash, NULL::uuid, expires_at, NULL::uuid, 1::bigint
    FROM vmotter.viewer_sessions WHERE credential_fingerprint=$1
    UNION ALL
    SELECT 'project'::text, session.token_hash, project.observation_id, session.expires_at, u.id, coalesce(u.version,1)
    FROM vmotter.project_sessions session JOIN vmotter.projects project ON project.id=session.project_id
    LEFT JOIN vmotter.users u ON u.legacy_project=project.id
    UNION ALL
    SELECT CASE WHEN s.project_id IS NOT NULL THEN 'project' ELSE u.installation_role END,
           s.token_hash,p.observation_id,s.expires_at,u.id,u.version
    FROM vmotter.user_sessions s JOIN vmotter.users u ON s.user_id=u.id
    LEFT JOIN vmotter.projects p ON p.id=s.project_id
    WHERE u.enabled AND (p.id IS NOT NULL OR u.installation_role IS NOT NULL)";

impl Master {
    async fn current(&self, now: u64) -> Result<Arc<Policy>, StatusCode> {
        self.policy
            .read()
            .await
            .as_ref()
            .filter(|policy| policy.snapshot.check_freshness(now).is_ok())
            .cloned()
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)
    }

    fn build_policy(&self) -> Result<Policy> {
        let mut db = crate::storage::connect()?;
        // A VM update can commit after the repeatable-read snapshot but before
        // FOR SHARE locks the job. Retry the whole aborted transaction once.
        match self.policy_transaction(&mut db) {
            Err(error)
                if error.downcast_ref::<postgres::Error>().and_then(postgres::Error::code)
                    == Some(&postgres::error::SqlState::T_R_SERIALIZATION_FAILURE) =>
            {
                self.policy_transaction(&mut db)
            }
            result => result,
        }
    }

    fn policy_transaction(&self, db: &mut postgres::Client) -> Result<Policy> {
        let mut tx = db
            .build_transaction()
            .isolation_level(postgres::IsolationLevel::RepeatableRead)
            .start()?;
        tx.batch_execute("SET LOCAL statement_timeout='2500ms'")?;
        let current_revision: i64 = tx.query_one(
            "SELECT revision FROM vmotter.observation_policy_revision WHERE singleton FOR UPDATE",
            &[],
        )?.get(0);
        let now = epoch_ms();
        let installation_id = tx
            .query_one(
                "SELECT id FROM vmotter.fleet_installation WHERE singleton",
                &[],
            )?
            .get(0);
        let (senders, worker_sources) = self.registered_nodes(&mut tx, now)?;
        let (placements, metrics_access, serial_logs, raw_serial_logs) =
            self.reconcile_placements(&mut tx, &worker_sources, now)?;
        let rows = tx.query(&format!("SELECT role, token_hash, project, floor(extract(epoch FROM expires_at)*1000)::bigint,user_id,version FROM ({SESSION_ROWS}) sessions WHERE expires_at>clock_timestamp()"), &[&self.viewer_fingerprint.as_ref().map(|value| value.as_slice())])?;
        let mut sessions = HashMap::new();
        for row in rows {
            let role = parse_role(row.get(0));
            let hash: &[u8] = row.get(1);
            let project: Option<Uuid> = row.get(2);
            let valid_until_ms: i64 = row.get(3);
            let grant = SessionGrant {
                user_id: row
                    .get::<_, Option<Uuid>>(4)
                    .unwrap_or_else(|| account_id(installation_id, role, project)),
                permission_version: u64::try_from(row.get::<_, i64>(5))?,
                valid_until_ms: valid_until_ms.try_into()?,
                installation: installation_scopes(role, self.audit_read),
                all_projects: if project.is_none() {
                    project_scopes(role, self.raw_log_read)
                } else {
                    BTreeSet::new()
                },
                projects: project.map(|id| (id, read_scopes())).into_iter().collect(),
            };
            ensure!(
                sessions
                    .insert(derive_id(b"monitor:session:", hash), grant)
                    .is_none(),
                "duplicate observation session"
            );
        }
        if self.collect_balancer_traffic {
            tx.execute(
                "INSERT INTO vmotter.observation_balancer_policy (balancer_id, mode)
                 SELECT b.id, 'monitor' FROM vmotter.load_balancer_identities b
                 WHERE NOT EXISTS (
                     SELECT 1 FROM vmotter.observation_balancer_policy p WHERE p.balancer_id=b.id
                 )
                 FOR SHARE OF b
                 ON CONFLICT (balancer_id) DO NOTHING",
                &[],
            )?;
        }
        let balancers: HashMap<Uuid, Uuid> = tx
            .query(
                "SELECT b.id,p.observation_id FROM vmotter.load_balancer_identities b
             JOIN vmotter.projects p ON p.id=b.project_id
             JOIN vmotter.observation_balancer_policy policy ON policy.balancer_id=b.id AND policy.mode='monitor'",
                &[],
            )?
            .into_iter()
            .map(|row| (row.get(0), row.get(1)))
            .collect();
        let mut history_routes = HashMap::<Uuid, Vec<HistoryRoute>>::new();
        for row in tx.query(
            "SELECT job_id,resource_id,project_id,legacy_project,legacy,from_ms,until_ms
             FROM vmotter.observation_history_routes WHERE NOT revoked AND (until_ms IS NULL OR until_ms>$1)
             ORDER BY job_id,from_ms,id",
            &[&(now.saturating_sub(METRICS_RETENTION_MS) as i64)],
        )? {
            let job = row.get(0);
            if !metrics_access
                .get(&job)
                .is_some_and(|access| access.history)
            {
                continue;
            }
            history_routes.entry(job).or_default().push(HistoryRoute {
                resource_id: row.get(1),
                project_id: row.get(2),
                legacy_project: row.get(3),
                legacy: row.get(4),
                from_ms: u64::try_from(row.get::<_, i64>(5))?,
                until_ms: row
                    .get::<_, Option<i64>>(6)
                    .map(u64::try_from)
                    .transpose()?,
            });
        }
        let traffic_targets = tx.query(
            "SELECT b.id,p.observation_id,b.hostname,policy.direct_since_ms
             FROM vmotter.load_balancer_identities b JOIN vmotter.projects p ON p.id=b.project_id
             JOIN vmotter.observation_balancer_policy policy ON policy.balancer_id=b.id
             WHERE policy.direct_edge AND policy.mode IN ('shadow','monitor') AND policy.direct_since_ms IS NOT NULL",
            &[],
        )?.into_iter().map(|row| {
            let host = row.get::<_,String>(2);
            let mut endpoints = Vec::with_capacity(2);
            if let Some(suffix) = &self.private_balancer_suffix {
                endpoints.push(crate::networking::edge::private_load_balancer_name(&host,suffix));
            }
            endpoints.push(host);
            (row.get::<_,Uuid>(0),vmotter_observation::traffic::TrafficTarget {
                project_id:row.get(1),endpoints,
                from_minute_ms:(row.get::<_,i64>(3).max(0) as u64).div_ceil(60_000)*60_000,
            })
        }).collect();
        let mut traffic_routes =
            HashMap::<Uuid, Vec<vmotter_observation::traffic::TrafficRoute>>::new();
        for row in tx.query(
            "SELECT balancer_id,from_minute_ms,until_minute_ms
             FROM vmotter.observation_direct_traffic_routes
             WHERE until_minute_ms IS NULL OR until_minute_ms > $1
             ORDER BY balancer_id,from_minute_ms",
            &[&(now.saturating_sub(86_400_000) as i64)],
        )? {
            let balancer = row.get(0);
            if balancers.contains_key(&balancer) {
                traffic_routes.entry(balancer).or_default().push(
                    vmotter_observation::traffic::TrafficRoute {
                        from_minute_ms: u64::try_from(row.get::<_, i64>(1))?,
                        until_minute_ms: row
                            .get::<_, Option<i64>>(2)
                            .map(u64::try_from)
                            .transpose()?,
                    },
                );
            }
        }
        let mut policy = Policy {
            history_routes,
            balancers,
            traffic_targets,
            traffic_routes,
            serial_logs,
            raw_serial_logs,
            keys: self.keys.clone(),
            metrics_access,
            snapshot: Snapshot {
                installation_id,
                revision: 0,
                issued_at_ms: 0,
                valid_until_ms: 0,
                senders,
                placements,
                sessions,
            },
        };
        // Serialize through Value so hash-map iteration order does not affect the revision.
        let state = serde_json::to_vec(&serde_json::to_value(&policy)?)?;
        ensure!(
            state.len() < 16 * 1024 * 1024 - 128,
            "observation policy exceeds snapshot limit"
        );
        let hash = digest::digest(&digest::SHA256, &state);
        let revision = tx
            .query_opt(
                "UPDATE vmotter.observation_policy_revision SET revision=revision+1,body_sha256=$1
             WHERE singleton AND body_sha256 IS DISTINCT FROM $1 RETURNING revision",
                &[&hash.as_ref()],
            )?
            .map_or(current_revision, |row| row.get::<_, i64>(0));
        tx.commit()?;
        policy.snapshot.revision = revision.try_into()?;
        policy.snapshot.issued_at_ms = now;
        policy.snapshot.valid_until_ms = now + POLICY_FRESHNESS_MS;
        Ok(policy)
    }

    fn registered_nodes(
        &self,
        tx: &mut Transaction<'_>,
        now: u64,
    ) -> Result<(HashMap<String, Sender>, HashMap<String, String>)> {
        let mut senders = HashMap::new();
        let mut workers = HashMap::new();
        let hosts = tx.query("SELECT id,worker_name FROM vmotter.fleet_hosts", &[])?;
        for row in hosts {
            let host_id: Uuid = row.get(0);
            let worker: String = row.get(1);
            let Some(node) = self
                .nodes
                .get(&worker)
                .filter(|node| node.host_id == host_id && node.identity.valid_until_ms > now)
            else {
                continue;
            };
            let source = host_id.to_string();
            workers.insert(worker, source.clone());
            senders.insert(
                source,
                Sender {
                    role: Role::Node,
                    host_id,
                    certificate_sha256: node.identity.certificate_sha256,
                    valid_until_ms: node.identity.valid_until_ms,
                    host_collector: node.host_collector,
                    service_id: None,
                },
            );
        }
        if self.authority.is_some() {
            for row in tx.query(
                "SELECT r.host_id,h.worker_name,r.certificate_sha256,r.certificate_until_ms,r.host_collector,r.role
                 FROM vmotter.observation_registration r JOIN vmotter.fleet_hosts h ON h.id=r.host_id
                 WHERE r.role<>'monitor' AND NOT r.revoked AND r.certificate_until_ms>$1", &[&(now as i64)],
            )? {
                let fingerprint: &[u8] = row.get(2);
                let host_id: Uuid = row.get(0);
                let name: &str = row.get(5);
                let role = match name {
                    "master" => Role::Master,
                    "edge" => Role::Edge,
                    _ => Role::Node,
                };
                let (source, service_id) = if role == Role::Node {
                    let worker: String = row.get(1);
                    if self.nodes.contains_key(&worker) { continue; }
                    let source = host_id.to_string();
                    workers.insert(worker, source.clone());
                    (source,None)
                } else {
                    let source = format!("{name}.{host_id}");
                    let id = derive_id(b"monitor:service:", source.as_bytes());
                    (source, Some(id))
                };
                ensure!(senders.insert(source, Sender {
                    role, host_id, certificate_sha256: fingerprint.try_into()?,
                    valid_until_ms: u64::try_from(row.get::<_, i64>(3))?, host_collector: row.get(4),
                    service_id,
                }).is_none(), "duplicate observation registration");
            }
        }
        Ok((senders, workers))
    }

    pub(super) fn statically_configured(&self, host: Uuid) -> bool {
        self.nodes.values().any(|node| node.host_id == host)
    }

    fn reconcile_placements(
        &self,
        tx: &mut Transaction<'_>,
        worker_sources: &HashMap<String, String>,
        now: u64,
    ) -> Result<(
        HashMap<Uuid, Vec<Placement>>,
        HashMap<Uuid, MetricsAccess>,
        BTreeSet<Uuid>,
        BTreeSet<Uuid>,
    )> {
        if self.collect_instance_metrics && !worker_sources.is_empty() {
            let workers: Vec<&str> = worker_sources.keys().map(String::as_str).collect();
            tx.execute(
                "INSERT INTO vmotter.observation_instance_policy
                    (job_id,store_metrics,metrics,history,metrics_mode,history_mode,store_serial)
                 SELECT j.id,true,true,true,'monitor','monitor',$2
                 FROM vmotter.jobs j
                 WHERE j.host=ANY($1) AND j.status='succeeded' AND j.deletion_state IS NULL
                   AND j.monitoring_slot IS NULL AND jsonb_typeof(j.result->'id')='string'
                   AND NOT EXISTS (
                       SELECT 1 FROM vmotter.observation_instance_policy f WHERE f.job_id=j.id
                   )
                 FOR SHARE OF j
                 ON CONFLICT (job_id) DO NOTHING",
                &[&workers, &self.collect_instance_logs],
            )?;
        }
        let rows = tx.query(
            "SELECT j.id, j.result->>'id', p.observation_id, j.host, coalesce(f.metrics_mode='monitor',f.metrics), coalesce(f.history_mode='monitor',f.history), f.store_metrics, f.store_serial, f.store_raw_serial
             FROM vmotter.observation_instance_policy f JOIN vmotter.jobs j ON f.job_id=j.id
             JOIN vmotter.projects p ON j.project_id=p.id
             WHERE (f.store_metrics OR f.store_serial) AND j.status='succeeded' AND j.deletion_state IS NULL
               AND j.monitoring_slot IS NULL AND j.result ? 'id'
             FOR SHARE OF j, f, p",
            &[],
        )?;
        let mut desired = BTreeMap::new();
        let mut collisions = HashSet::new();
        for row in rows {
            let Ok(resource) = row.get::<_, &str>(1).parse::<Uuid>() else {
                continue;
            };
            if resource.is_nil() {
                continue;
            }
            let worker: &str = row.get(3);
            let Some(source) = worker_sources.get(worker) else {
                continue;
            };
            if desired
                .insert(
                    resource,
                    (
                        row.get::<_, Uuid>(0),
                        row.get::<_, Uuid>(2),
                        source.clone(),
                        MetricsAccess {
                            metrics: row.get(4),
                            history: row.get(5),
                        },
                        row.get::<_, bool>(6),
                        row.get::<_, bool>(7),
                        row.get::<_, bool>(8),
                    ),
                )
                .is_some()
            {
                collisions.insert(resource);
            }
        }
        for resource in collisions {
            desired.remove(&resource);
        }
        let now = i64::try_from(now)?;
        let expired = now.saturating_sub(METRICS_RETENTION_MS as i64);
        tx.execute(
            "DELETE FROM vmotter.observation_placements WHERE until_ms<$1",
            &[&expired],
        )?;
        let mut placements = HashMap::<Uuid, Vec<Placement>>::new();
        let mut matched = HashSet::new();
        for row in tx.query(
            "SELECT resource_id, generation, job_id, project_id, source_id, from_ms, until_ms, store_metrics
                             FROM vmotter.observation_placements ORDER BY resource_id, generation",
            &[],
        )? {
            let resource_id = row.get(0);
            let generation: i64 = row.get(1);
            let job_id = row.get(2);
            let project_id = row.get(3);
            let source_id: String = row.get(4);
            let from_ms: i64 = row.get(5);
            let mut until_ms: Option<i64> = row.get(6);
            let store_metrics: bool = row.get(7);
            if until_ms.is_none() {
                if desired
                    .get(&resource_id)
                    .is_some_and(|(job, project, source, _, stored, _, _)| {
                        *job == job_id && *project == project_id && *source == source_id && *stored == store_metrics
                    })
                {
                    matched.insert(resource_id);
                } else {
                    let end = from_ms.max(now);
                    tx.execute("UPDATE vmotter.observation_placements SET until_ms=$1 WHERE resource_id=$2 AND generation=$3 AND until_ms IS NULL",
                               &[&end, &resource_id, &generation])?;
                    until_ms = Some(end);
                }
            }
            placements.entry(resource_id).or_default().push(Placement {
                job_id,
                resource_id,
                project_id,
                source_id,
                generation: generation.try_into()?,
                from_ms: from_ms.try_into()?,
                until_ms: until_ms.map(u64::try_from).transpose()?,
                store_metrics,
            });
        }
        let mut metrics_access = HashMap::new();
        let mut serial_logs = BTreeSet::new();
        let mut raw_serial_logs = BTreeSet::new();
        for (
            resource_id,
            (job_id, project_id, source_id, access, store_metrics, store_serial, store_raw_serial),
        ) in desired
        {
            if store_serial {
                serial_logs.insert(job_id);
                if store_raw_serial && self.raw_log_read {
                    raw_serial_logs.insert(job_id);
                }
            }
            metrics_access.insert(job_id, access);
            if matched.contains(&resource_id) {
                continue;
            }
            let history = placements.entry(resource_id).or_default();
            let start = history
                .last()
                .and_then(|placement| placement.until_ms)
                .map_or(now, |end| now.max(end as i64));
            let generation: i64 = tx.query_one(
                "INSERT INTO vmotter.observation_placements(resource_id,job_id,project_id,source_id,from_ms,store_metrics)
                 VALUES($1,$2,$3,$4,$5,$6) RETURNING generation",
                &[&resource_id, &job_id, &project_id, &source_id, &start, &store_metrics],
            )?.get(0);
            history.push(Placement {
                job_id,
                resource_id,
                project_id,
                source_id,
                generation: generation.try_into()?,
                from_ms: start.try_into()?,
                until_ms: None,
                store_metrics,
            });
        }
        Ok((placements, metrics_access, serial_logs, raw_serial_logs))
    }
}

pub(super) async fn require_monitor(
    master: &Master,
    peer: Option<Extension<VerifiedCertificate>>,
    now: u64,
) -> Result<(), StatusCode> {
    let Extension(peer) = peer.ok_or(StatusCode::UNAUTHORIZED)?;
    let pinned = master
        .monitors
        .get(&peer.0)
        .is_some_and(|until| *until > now);
    if !pinned {
        if master.authority.is_none() {
            return Err(StatusCode::FORBIDDEN);
        }
        let live = task::spawn_blocking(move || -> Result<bool> {
            Ok(crate::storage::connect()?
                .query_opt(
                    "SELECT 1 FROM vmotter.observation_registration WHERE certificate_sha256=$1
                 AND role='monitor' AND NOT revoked AND certificate_until_ms>$2",
                    &[&&peer.0[..], &(now as i64)],
                )?
                .is_some())
        })
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        if !live {
            return Err(StatusCode::FORBIDDEN);
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct JournalQuery {
    #[serde(default)]
    after: i64,
}

async fn journal(
    State(master): State<Arc<Master>>,
    peer: Option<Extension<VerifiedCertificate>>,
    Query(query): Query<JournalQuery>,
) -> Result<impl IntoResponse, StatusCode> {
    require_monitor(&master, peer, epoch_ms()).await?;
    if query.after < 0 {
        return Err(StatusCode::BAD_REQUEST);
    }
    use vmotter_observation::journal::{Entry, Kind, MAX_PAGE_BYTES, MAX_PAGE_ENTRIES};

    let body = task::spawn_blocking(move || -> Result<Vec<u8>> {
        let rows = crate::storage::connect()?.query(
            "SELECT id,kind,project_id,resource_id,action,occurred_at_ms,data::text
             FROM vmotter.observation_journal WHERE id>$1 ORDER BY id LIMIT $2",
            &[&query.after, &MAX_PAGE_ENTRIES],
        )?;
        let mut body = vec![b'['];
        for row in rows {
            let entry = Entry {
                id: row.get(0),
                kind: match row.get::<_, &str>(1) {
                    "event" => Kind::Event,
                    "traffic" => Kind::Traffic,
                    "installation_metric" => Kind::InstallationMetric,
                    _ => Kind::Audit,
                },
                data: row.get(6),
                project_id: row.get(2),
                resource_id: row.get(3),
                action: row.get(4),
                occurred_at_ms: row.get(5),
            };
            let encoded = serde_json::to_vec(&entry)?;
            let needs_comma = body.len() > 1;
            if body.len() + usize::from(needs_comma) + encoded.len() + 1 > MAX_PAGE_BYTES {
                ensure!(
                    needs_comma,
                    "single observation journal entry exceeds page limit"
                );
                break;
            }
            if needs_comma {
                body.push(b',');
            }
            body.extend(encoded);
        }
        body.push(b']');
        Ok(body)
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok((
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::CONTENT_TYPE, "application/json"),
        ],
        body,
    ))
}

async fn state(
    State(master): State<Arc<Master>>,
    peer: Option<Extension<VerifiedCertificate>>,
) -> Result<impl IntoResponse, StatusCode> {
    let now = epoch_ms();
    require_monitor(&master, peer, now).await?;
    let policy = master.current(now).await?;
    let body = serde_json::to_vec(policy.as_ref()).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok((
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::CONTENT_TYPE, "application/json"),
        ],
        body,
    ))
}

fn ordered_origins(
    origins: &[String],
    locations: &BTreeMap<String, MonitorLocation>,
    sender_location: MonitorLocation,
) -> Vec<String> {
    let (same_zone, other_zone): (Vec<_>, Vec<_>) = origins
        .iter()
        .filter(|origin| locations[*origin].region_id == sender_location.region_id)
        .partition(|origin| locations[*origin].zone_id == sender_location.zone_id);
    same_zone.into_iter().chain(other_zone).cloned().collect()
}

async fn sender_origins(master: &Master, host_id: Uuid) -> Result<Vec<String>, StatusCode> {
    if master.monitor_locations.is_empty() {
        return Ok(master.monitor_origins.clone());
    }
    let location = task::spawn_blocking(move || -> Result<Option<MonitorLocation>> {
        let mut db = crate::storage::connect()?;
        let mut tx = db.transaction()?;
        tx.batch_execute("SET LOCAL statement_timeout='2500ms'")?;
        let row = tx.query_opt(
            "SELECT z.region_id,z.id FROM vmotter.fleet_hosts h
             JOIN vmotter.fleet_sites s ON s.id=h.site_id
             JOIN vmotter.network_zones z ON z.id=s.zone_id WHERE h.id=$1",
            &[&host_id],
        )?;
        Ok(row.map(|row| MonitorLocation {
            region_id: row.get(0),
            zone_id: row.get(1),
        }))
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
    .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let origins = ordered_origins(&master.monitor_origins, &master.monitor_locations, location);
    if origins.is_empty() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(origins)
}

async fn config(
    State(master): State<Arc<Master>>,
    peer: Option<Extension<VerifiedCertificate>>,
    headers: HeaderMap,
) -> Result<axum::response::Response, StatusCode> {
    let Extension(peer) = peer.ok_or(StatusCode::UNAUTHORIZED)?;
    let now = epoch_ms();
    let policy = master.current(now).await?;
    let sender = policy
        .snapshot
        .senders
        .iter()
        .find(|(_, sender)| sender.certificate_sha256 == peer.0 && sender.valid_until_ms > now);
    let Some((source_id, sender)) = sender else {
        if master.authority.is_none() {
            return Err(StatusCode::FORBIDDEN);
        }
        // Issuance commits before the client installs the credential and before
        // the background policy refresh. Either side can observe the change first.
        // Keep the queued samples without granting a lease to an old credential.
        let pending = task::spawn_blocking(move || -> Result<bool> {
            let mut db = crate::storage::connect()?;
            let mut tx = db.transaction()?;
            tx.batch_execute("SET LOCAL statement_timeout='2500ms'")?;
            Ok(tx
                .query_one(
                    "SELECT EXISTS (SELECT 1 FROM vmotter.observation_registration
                 WHERE certificate_until_ms>$2 AND NOT revoked AND role<>'monitor'
                 AND (certificate_sha256=$1
                      OR (previous_sha256=$1 AND previous_until_ms>$2)))",
                    &[&&peer.0[..], &(now as i64)],
                )?
                .get(0))
        })
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        return Err(if pending {
            StatusCode::SERVICE_UNAVAILABLE
        } else {
            StatusCode::FORBIDDEN
        });
    };
    let monitor_origins = sender_origins(&master, sender.host_id).await?;
    let origin_hash = digest::digest(&digest::SHA256, monitor_origins.join("\n").as_bytes());
    let origin_tag: String = origin_hash
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let tag = format!(
        "\"{}-{}-{}-{origin_tag}\"",
        source_id, policy.snapshot.revision, policy.snapshot.issued_at_ms
    );
    if headers
        .get(header::IF_NONE_MATCH)
        .is_some_and(|value| value.as_bytes() == tag.as_bytes())
    {
        return Ok((
            StatusCode::NOT_MODIFIED,
            [
                (header::CACHE_CONTROL, "no-store".to_owned()),
                (header::ETAG, tag),
            ],
        )
            .into_response());
    }
    let mut instances = Vec::new();
    let mut replay = Vec::new();
    let mut serial_logs = Vec::new();
    let mut raw_serial_logs = BTreeSet::new();
    for generations in policy.snapshot.placements.values() {
        let Some(active) = generations
            .iter()
            .find(|placement| placement.until_ms.is_none() && placement.from_ms <= now)
        else {
            continue;
        };
        if active.source_id == *source_id && policy.serial_logs.contains(&active.job_id) {
            if policy.raw_serial_logs.contains(&active.job_id) {
                raw_serial_logs.insert(active.resource_id);
            }
            serial_logs.push(Resource {
                resource_id: active.resource_id,
                generation: active.generation,
                store_metrics: false,
            });
        }
        if active.source_id == *source_id && active.store_metrics {
            instances.push(Resource {
                resource_id: active.resource_id,
                generation: active.generation,
                store_metrics: true,
            });
        }
        for placement in generations.iter().filter(|placement| {
            active.store_metrics
                && placement.job_id == active.job_id
                && placement.project_id == active.project_id
                && placement.source_id == *source_id
                && placement.store_metrics
        }) {
            if let Some(until_ms) = placement.until_ms {
                replay.push(ReplayPlacement {
                    resource_id: placement.resource_id,
                    generation: placement.generation,
                    from_ms: placement.from_ms,
                    until_ms,
                });
            }
        }
    }
    serial_logs.sort_unstable_by_key(|resource| resource.resource_id);
    instances.sort_unstable_by_key(|resource| resource.resource_id);
    replay.sort_unstable_by_key(|placement| (placement.resource_id, placement.generation));
    Ok((
        [
            (header::CACHE_CONTROL, "no-store".to_owned()),
            (header::ETAG, tag),
        ],
        Json(Lease {
            revision: policy.snapshot.revision,
            replay,
            serial_logs,
            raw_serial_logs,
            issued_at_ms: policy.snapshot.issued_at_ms,
            valid_until_ms: (policy.snapshot.issued_at_ms + 300_000).min(sender.valid_until_ms),
            source_id: source_id.clone(),
            traffic_endpoints: if sender.role == Role::Edge {
                policy
                    .traffic_targets
                    .iter()
                    .map(|(&id, target)| {
                        (
                            id,
                            TrafficLeaseTarget {
                                endpoints: target.endpoints.clone(),
                                from_minute_ms: target.from_minute_ms,
                            },
                        )
                    })
                    .collect()
            } else {
                HashMap::new()
            },
            service: sender.service_id.map(|resource_id| Service {
                resource_id,
                unit: if sender.role == Role::Edge {
                    "vmotter-edge.service"
                } else {
                    "vmotter-master.service"
                }
                .to_owned(),
            }),
            monitor_origins,
            collection_interval_ms: DEFAULT_COLLECTION_MS,
            instances,
            host: sender.host_collector.then_some(Resource {
                resource_id: sender.host_id,
                generation: 1,
                store_metrics: true,
            }),
        }),
    )
        .into_response())
}

pub(super) async fn services(
    State(app): State<App>,
    Extension(role): Extension<AccountRole>,
) -> Result<impl IntoResponse, ApiError> {
    if !matches!(role, AccountRole::Admin | AccountRole::Viewer) {
        return Err((StatusCode::NOT_FOUND, "Monitor services unavailable."));
    }
    let master = app
        .observation_master
        .as_ref()
        .ok_or((StatusCode::NOT_FOUND, "Monitor is disabled."))?;
    let now = epoch_ms();
    let policy = master
        .current(now)
        .await
        .map_err(|status| (status, "Monitor policy unavailable."))?;
    let mut services = Vec::new();
    let mut hosts = Vec::new();
    for sender in policy
        .snapshot
        .senders
        .values()
        .filter(|sender| sender.valid_until_ms > now)
    {
        if let Some(id) = sender.service_id {
            services.push(serde_json::json!({
                "id":id,"host_id":sender.host_id,"role":sender.role,"logs":role==AccountRole::Admin
            }));
        }
        if sender.host_collector {
            hosts.push(sender.host_id);
        }
    }
    hosts.sort_unstable();
    services.sort_unstable_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({
            "services":services,"hosts":hosts,"audit":master.audit_read && role==AccountRole::Admin,
        })),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TokenRequest {
    project_id: Option<String>,
    scope_type: Option<ScopeType>,
    scopes: BTreeSet<Scope>,
}

pub(super) async fn issue_token(
    State(app): State<App>,
    Extension(role): Extension<AccountRole>,
    headers: HeaderMap,
    Json(request): Json<TokenRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let master = app
        .observation_master
        .as_ref()
        .ok_or((StatusCode::NOT_FOUND, "Monitor is disabled."))?;
    let scope_type = request.scope_type.unwrap_or(ScopeType::Project);
    let valid_scopes = match scope_type {
        ScopeType::Project => {
            request.project_id.is_some()
                && request
                    .scopes
                    .is_subset(&project_scopes(role, master.raw_log_read))
        }
        ScopeType::Installation => {
            request.project_id.is_none()
                && request
                    .scopes
                    .is_subset(&installation_scopes(role, master.audit_read))
        }
    };
    if !auth::same_origin(&headers) || request.scopes.is_empty() || !valid_scopes {
        return Err((StatusCode::FORBIDDEN, "Monitor scope or origin is invalid."));
    }
    let cookie =
        auth::session_cookie(&headers).ok_or((StatusCode::UNAUTHORIZED, "Sign in to VMOtter."))?;
    let hash = auth::session_hash(cookie);
    let viewer = master.viewer_fingerprint;
    let project_id = task::spawn_blocking(move || -> Result<Option<Option<Uuid>>> {
        let row = crate::storage::connect()?.query_opt(
            &format!("SELECT session.role, requested.observation_id FROM ({SESSION_ROWS}) session
                      LEFT JOIN vmotter.projects requested ON requested.id=$3
                      WHERE session.token_hash=$2 AND session.expires_at>clock_timestamp()
                        AND ($3::text IS NULL AND session.project IS NULL
                             OR requested.observation_id IS NOT NULL
                                AND (session.project IS NULL OR session.project=requested.observation_id))"),
            &[&viewer.as_ref().map(|value| value.as_slice()), &&hash[..], &request.project_id],
        )?;
        Ok(row.filter(|row| parse_role(row.get(0)) == role).map(|row| row.get(1)))
    }).await.map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "Monitor authorization unavailable."))?
        .map_err(|_| (StatusCode::SERVICE_UNAVAILABLE, "Monitor authorization unavailable."))?
        .ok_or((StatusCode::NOT_FOUND, "Monitoring account not found."))?;
    let now = epoch_ms();
    let policy = master
        .current(now)
        .await
        .map_err(|status| (status, "Monitor policy unavailable."))?;
    let installation_id = policy.snapshot.installation_id;
    let session_id = derive_id(b"monitor:session:", &hash);
    let grant = policy
        .snapshot
        .sessions
        .get(&session_id)
        .filter(|grant| grant.valid_until_ms > now)
        .ok_or((
            StatusCode::SERVICE_UNAVAILABLE,
            "Monitor policy is synchronizing.",
        ))?;
    let claims = Claims {
        iss: master.issuer.clone(),
        aud: String::new(),
        sub: grant.user_id,
        installation_id,
        scope_type,
        project_id,
        scopes: request.scopes,
        session_id,
        permission_version: grant.permission_version,
        iat: 0,
        exp: 0,
    };
    for scope in &claims.scopes {
        policy
            .snapshot
            .authorize(&claims, *scope, now)
            .map_err(|_| (StatusCode::FORBIDDEN, "Monitor scope denied."))?;
    }
    let access_token =
        token::sign(&master.key, &master.key_id, claims, now / 1000).map_err(|_| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "Monitor token unavailable.",
            )
        })?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({
            "access_token": access_token, "expires_at": now / 1000 + token::TOKEN_LIFETIME_SECONDS,
            "monitor_url": QUERY_URL,
        })),
    ))
}

#[cfg(test)]
mod tests {
    #[test]
    fn prefers_sender_zone_and_excludes_other_regions() {
        let local = super::MonitorLocation {
            region_id: uuid::Uuid::from_u128(1),
            zone_id: uuid::Uuid::from_u128(2),
        };
        let regional = super::MonitorLocation {
            zone_id: uuid::Uuid::from_u128(3),
            ..local
        };
        let remote = super::MonitorLocation {
            region_id: uuid::Uuid::from_u128(4),
            zone_id: uuid::Uuid::from_u128(5),
        };
        let origins = ["remote", "regional", "local-first", "local-second"].map(String::from);
        let locations = origins
            .iter()
            .cloned()
            .zip([remote, regional, local, local])
            .collect();
        assert_eq!(
            super::ordered_origins(&origins, &locations, local),
            ["local-first", "local-second", "regional"]
        );
    }

    use super::*;
    use ring::rand::SystemRandom;

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn journal_triggers_survive_schema_replay_without_duplicate_or_direct_traffic() -> Result<()> {
        crate::storage::initialize()?;
        let mut db = crate::storage::connect()?;
        let job = Uuid::new_v4();
        let lb = Uuid::new_v4();
        db.execute(
            "INSERT INTO vmotter.jobs(id,request_id,host,name,image,status,private_dns_label,public_dns_label)
             VALUES ($1,$1,'first','audit-vm','test','queued','audit-vm','audit-vm')",
            &[&job],
        )?;
        db.execute(
            "INSERT INTO vmotter.observation_instance_policy(job_id) VALUES ($1)",
            &[&job],
        )?;
        db.execute(
            "INSERT INTO vmotter.load_balancer_identities(id,hostname) VALUES ($1,'journal.example.test')",
            &[&lb],
        )?;
        db.execute(
            "INSERT INTO vmotter.observation_balancer_policy(balancer_id,mode,direct_edge,direct_since_ms)
             VALUES ($1,'monitor',true,120000)",
            &[&lb],
        )?;
        crate::storage::initialize()?;
        db.execute(
            "UPDATE vmotter.observation_instance_policy SET store_serial=true WHERE job_id=$1",
            &[&job],
        )?;
        db.execute(
            "INSERT INTO vmotter.load_balancer_samples_pending(project_id,load_balancer_id,hostname,window_start,counters)
             SELECT 'default',$1,'journal.example.test',minute,jsonb_build_object('requests',3) FROM (VALUES (60),(120)) AS times(minute)",
            &[&lb],
        )?;
        let audit = db.query(
            "SELECT data#>>'{before,serial_logs}',data#>>'{after,serial_logs}'
             FROM vmotter.observation_journal WHERE resource_id=$1 AND action='instance_observation_policy_changed'
             ORDER BY id",
            &[&job],
        )?;
        assert_eq!(audit.len(), 2);
        assert_eq!(audit[1].get::<_, String>(0), "false");
        assert_eq!(audit[1].get::<_, String>(1), "true");
        let traffic = db.query_one(
            "SELECT occurred_at_ms FROM vmotter.observation_journal WHERE resource_id=$1 AND action='closed_minute'",
            &[&lb],
        )?;
        assert_eq!(traffic.get::<_, i64>(0), 60_000);
        Ok(())
    }

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn durable_placement_policy_and_session_revocation() -> Result<()> {
        crate::storage::initialize()?;
        crate::storage::initialize()?;
        let mut db = crate::storage::connect()?;
        let host: Uuid = db
            .query_one(
                "INSERT INTO vmotter.fleet_hosts (worker_name) VALUES ('first') RETURNING id",
                &[],
            )?
            .get(0);
        let other: Uuid = db
            .query_one(
                "INSERT INTO vmotter.fleet_hosts (worker_name) VALUES ('second') RETURNING id",
                &[],
            )?
            .get(0);
        let private = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
            .map_err(|_| anyhow::anyhow!("generate test key"))?;
        let key = Ed25519KeyPair::from_pkcs8(private.as_ref())
            .map_err(|_| anyhow::anyhow!("read test key"))?;
        let mut master = Master {
            issuer: "test".into(),
            key_id: "test".into(),
            keys: HashMap::from([("test".into(), key.public_key().as_ref().try_into()?)]),
            key,
            monitor_origins: vec!["https://monitor.example.test/".into()],
            monitor_locations: BTreeMap::new(),
            monitors: HashMap::new(),
            authority: None,
            audit_read: false,
            raw_log_read: false,
            collect_instance_metrics: false,
            collect_instance_logs: false,
            collect_balancer_traffic: false,
            private_balancer_suffix: None,
            viewer_fingerprint: None,
            policy: RwLock::new(None),
            nodes: BTreeMap::from([("first".into(), host), ("second".into(), other)].map(
                |(name, host_id)| {
                    (
                        name,
                        Node {
                            host_id,
                            host_collector: true,
                            identity: ClientIdentity {
                                certificate_sha256: [7; 32],
                                valid_until_ms: epoch_ms() + 120_000,
                            },
                        },
                    )
                },
            )),
        };
        let fleet_event_id: i64 = db.query_one(
            "INSERT INTO vmotter.fleet_host_events(host_id,actor,source,action,details)
             VALUES($1,'test-admin','console','registered','{}') RETURNING id",
            &[&host],
        )?.get(0);
        let mirrored: serde_json::Value = db.query_one(
            "SELECT data FROM vmotter.observation_journal WHERE resource_id=$1 AND action='fleet_host_event'",
            &[&host],
        )?.get(0);
        assert_eq!(mirrored["id"], fleet_event_id);
        assert_eq!(mirrored["worker_name"], "first");
        let job = Uuid::new_v4();
        let resource = Uuid::new_v4();
        let hash = auth::session_hash(Uuid::new_v4());
        db.execute("INSERT INTO vmotter.jobs(id, request_id, host, name, image, status, result, private_dns_label, public_dns_label)
                    VALUES($1, $1, 'first', 'observation-vm', 'test', 'succeeded', $2, 'observe-vm', 'observe-vm')",
                    &[&job, &serde_json::json!({"id":resource})])?;
        db.execute("INSERT INTO vmotter.admin_sessions(token_hash, expires_at) VALUES ($1, clock_timestamp() + interval '5 minutes')", &[&&hash[..]])?;
        let initial = master.build_policy()?;
        let session = derive_id(b"monitor:session:", &hash);
        assert!(initial.snapshot.placements.is_empty());
        assert_eq!(
            initial.snapshot.sessions[&session].all_projects,
            read_scopes()
        );
        master.collect_instance_metrics = true;
        let enabled = master.build_policy()?;
        assert!(enabled.metrics_access[&job].metrics);
        assert!(enabled.metrics_access[&job].history);
        let first = &enabled.snapshot.placements[&resource][0];
        assert_eq!(first.source_id, host.to_string());
        assert!(enabled.snapshot.revision > initial.snapshot.revision);
        assert_eq!(
            enabled.snapshot.revision,
            master.build_policy()?.snapshot.revision
        );
        // Reproduce a move committed between taking the policy snapshot and
        // locking the job. The refresh must publish the new placement once.
        let mut moving = db.transaction()?;
        moving.execute("UPDATE vmotter.jobs SET host='second' WHERE id=$1", &[&job])?;
        let moved = std::thread::scope(|scope| -> Result<_> {
            let refresh = scope.spawn(|| master.build_policy());
            let start = std::time::Instant::now();
            loop {
                let blocked: bool = moving.query_one(
                    "SELECT EXISTS(SELECT 1 FROM pg_locks WHERE NOT granted
                     AND pg_backend_pid()=ANY(pg_blocking_pids(pid)))",
                    &[],
                )?.get(0);
                if blocked {
                    break;
                }
                ensure!(start.elapsed() < Duration::from_secs(2), "refresh did not lock the job");
                std::thread::sleep(Duration::from_millis(10));
            }
            moving.commit()?;
            refresh.join().unwrap()
        })?;
        let placements = &moved.snapshot.placements[&resource];
        assert_eq!(placements.len(), 2);
        assert!(
            placements[0]
                .until_ms
                .is_some_and(|end| end <= placements[1].from_ms)
        );
        assert_eq!(placements[1].source_id, other.to_string());
        assert!(placements[1].generation > first.generation);
        db.execute("UPDATE vmotter.observation_instance_policy SET store_metrics=false,metrics=false,history=false,metrics_mode='disabled',history_mode='disabled' WHERE job_id=$1", &[&job])?;
        db.execute(
            "DELETE FROM vmotter.admin_sessions WHERE token_hash=$1",
            &[&&hash[..]],
        )?;
        let revoked = master.build_policy()?;
        assert!(revoked.snapshot.placements.is_empty());
        assert!(!revoked.snapshot.sessions.contains_key(&session));
        assert!(revoked.snapshot.revision > moved.snapshot.revision);
        Ok(())
    }
}
