use super::{
    ApiError, App,
    observation_registration::{self, Authority, Issuer},
};
use crate::identity::auth::{self, Role as AccountRole};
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
        Lease, MetricsAccess, POLICY_FRESHNESS_MS, Placement, Policy, ReplayPlacement, Resource,
        Role, Sender, SessionGrant, Snapshot,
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
    monitors: Vec<ClientIdentity>,
    enrollment: Option<Issuer>,
    #[serde(default)]
    audit_read: bool,
    #[serde(default)]
    nodes: BTreeMap<String, Node>,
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
    monitors: HashMap<[u8; 32], u64>,
    nodes: BTreeMap<String, Node>,
    viewer_fingerprint: Option<[u8; 32]>,
    pub(super) authority: Option<Authority>,
    audit_read: bool,
    policy: RwLock<Option<Arc<Policy>>>,
}

impl Settings {
    pub(super) fn prepare(
        self,
        viewer_fingerprint: Option<[u8; 32]>,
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
                && self.monitor_origins.iter().all(|origin| origin
                    .parse::<axum::http::Uri>()
                    .is_ok_and(|uri| uri.scheme_str() == Some("https")
                        && uri
                            .authority()
                            .is_some_and(|host| !host.as_str().contains('@'))
                        && uri.path() == "/"
                        && uri.query().is_none()
                        && !origin.contains('#'))),
            "configure HTTPS Monitor origins"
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
            monitors: self
                .monitors
                .into_iter()
                .map(|peer| (peer.certificate_sha256, peer.valid_until_ms))
                .collect(),
            nodes: self.nodes,
            authority,
            audit_read: self.audit_read,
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

fn derive_id(label: &[u8], input: &[u8]) -> Uuid {
    let mut hash = digest::Context::new(&digest::SHA256);
    hash.update(label);
    hash.update(input);
    let hash = hash.finish();
    Uuid::from_bytes(hash.as_ref()[..16].try_into().expect("SHA-256 length"))
}

fn account_id(installation: Uuid, role: AccountRole, project: Option<Uuid>) -> Uuid {
    match role {
        AccountRole::Admin => derive_id(b"monitor:legacy-admin:", installation.as_bytes()),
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
    ]
    .into()
}

fn parse_role(value: &str) -> AccountRole {
    match value {
        "admin" => AccountRole::Admin,
        "viewer" => AccountRole::Viewer,
        _ => AccountRole::Project,
    }
}

const SESSION_ROWS: &str = "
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
        let mut tx = db.transaction()?;
        tx.batch_execute("SET LOCAL statement_timeout='2500ms'")?;
        tx.query_one(
            "SELECT revision FROM vmotter.observation_policy_revision WHERE singleton FOR UPDATE",
            &[],
        )?;
        let now = epoch_ms();
        let installation_id = tx
            .query_one(
                "SELECT id FROM vmotter.fleet_installation WHERE singleton",
                &[],
            )?
            .get(0);
        let (senders, worker_sources) = self.registered_nodes(&mut tx, now)?;
        let (placements, metrics_access) =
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
                installation: if self.audit_read && role == AccountRole::Admin {
                    [Scope::Audit].into()
                } else {
                    BTreeSet::new()
                },
                all_projects: if project.is_none() {
                    read_scopes()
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
        let balancers = tx
            .query(
                "SELECT b.id,p.observation_id FROM vmotter.load_balancer_identities b
             JOIN vmotter.projects p ON p.id=b.project_id",
                &[],
            )?
            .into_iter()
            .map(|row| (row.get(0), row.get(1)))
            .collect();
        let mut policy = Policy {
            balancers,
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
        let revision: i64 = tx.query_one(
            "UPDATE vmotter.observation_policy_revision
             SET revision=revision + CASE WHEN body_sha256 IS DISTINCT FROM $1 THEN 1 ELSE 0 END, body_sha256=$1
             WHERE singleton RETURNING revision", &[&hash.as_ref()],
        )?.get(0);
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
                },
            );
        }
        if self.authority.is_some() {
            for row in tx.query(
                "SELECT r.host_id,h.worker_name,r.certificate_sha256,r.certificate_until_ms,r.host_collector
                 FROM vmotter.observation_registration r JOIN vmotter.fleet_hosts h ON h.id=r.host_id
                 WHERE r.role='node' AND NOT r.revoked AND r.certificate_until_ms>$1", &[&(now as i64)],
            )? {
                let fingerprint: &[u8] = row.get(2);
                let host_id: Uuid = row.get(0);
                let source = host_id.to_string();
                let worker: String = row.get(1);
                if self.nodes.contains_key(&worker) {
                    continue;
                }
                workers.insert(worker, source.clone());
                ensure!(senders.insert(source, Sender {
                    role: Role::Node, host_id, certificate_sha256: fingerprint.try_into()?,
                    valid_until_ms: u64::try_from(row.get::<_, i64>(3))?, host_collector: row.get(4),
                }).is_none(), "duplicate Node registration");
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
    ) -> Result<(HashMap<Uuid, Vec<Placement>>, HashMap<Uuid, MetricsAccess>)> {
        let rows = tx.query(
            "SELECT j.id, j.result->>'id', p.observation_id, j.host, coalesce(f.metrics_mode='monitor',f.metrics), coalesce(f.history_mode='monitor',f.history)
             FROM vmotter.observation_instance_policy f JOIN vmotter.jobs j ON f.job_id=j.id
             JOIN vmotter.projects p ON j.project_id=p.id
             WHERE f.store_metrics AND j.status='succeeded' AND j.deletion_state IS NULL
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
            "SELECT resource_id, generation, job_id, project_id, source_id, from_ms, until_ms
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
            if until_ms.is_none() {
                if desired
                    .get(&resource_id)
                    .is_some_and(|(job, project, source, _)| {
                        *job == job_id && *project == project_id && *source == source_id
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
                store_metrics: true,
            });
        }
        let mut metrics_access = HashMap::new();
        for (resource_id, (job_id, project_id, source_id, access)) in desired {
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
                "INSERT INTO vmotter.observation_placements(resource_id,job_id,project_id,source_id,from_ms)
                 VALUES($1,$2,$3,$4,$5) RETURNING generation",
                &[&resource_id, &job_id, &project_id, &source_id, &start],
            )?.get(0);
            history.push(Placement {
                job_id,
                resource_id,
                project_id,
                source_id,
                generation: generation.try_into()?,
                from_ms: start.try_into()?,
                until_ms: None,
                store_metrics: true,
            });
        }
        Ok((placements, metrics_access))
    }
}

async fn require_monitor(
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
    let items = task::spawn_blocking(
        move || -> Result<Vec<vmotter_observation::journal::Entry>> {
            let rows = crate::storage::connect()?.query(
                "SELECT id,kind,project_id,resource_id,action,occurred_at_ms,data::text
             FROM vmotter.observation_journal WHERE id>$1 ORDER BY id LIMIT 250",
                &[&query.after],
            )?;
            Ok(rows
                .into_iter()
                .map(|row| vmotter_observation::journal::Entry {
                    id: row.get(0),
                    kind: match row.get::<_, &str>(1) {
                        "event" => vmotter_observation::journal::Kind::Event,
                        "traffic" => vmotter_observation::journal::Kind::Traffic,
                        _ => vmotter_observation::journal::Kind::Audit,
                    },
                    data: row.get(6),
                    project_id: row.get(2),
                    resource_id: row.get(3),
                    action: row.get(4),
                    occurred_at_ms: row.get(5),
                })
                .collect())
        },
    )
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(items)))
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

async fn config(
    State(master): State<Arc<Master>>,
    peer: Option<Extension<VerifiedCertificate>>,
) -> Result<impl IntoResponse, StatusCode> {
    let Extension(peer) = peer.ok_or(StatusCode::UNAUTHORIZED)?;
    let now = epoch_ms();
    let policy = master.current(now).await?;
    let (source_id, sender) = policy
        .snapshot
        .senders
        .iter()
        .find(|(_, sender)| sender.certificate_sha256 == peer.0 && sender.valid_until_ms > now)
        .ok_or(StatusCode::FORBIDDEN)?;
    let mut instances = Vec::new();
    let mut replay = Vec::new();
    for generations in policy.snapshot.placements.values() {
        let Some(active) = generations.iter().find(|placement| {
            placement.until_ms.is_none() && placement.from_ms <= now && placement.store_metrics
        }) else {
            continue;
        };
        if active.source_id == *source_id {
            instances.push(Resource {
                resource_id: active.resource_id,
                generation: active.generation,
                store_metrics: true,
            });
        }
        for placement in generations.iter().filter(|placement| {
            placement.job_id == active.job_id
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
    instances.sort_unstable_by_key(|resource| resource.resource_id);
    replay.sort_unstable_by_key(|placement| (placement.resource_id, placement.generation));
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(Lease {
            revision: policy.snapshot.revision,
            replay,
            issued_at_ms: policy.snapshot.issued_at_ms,
            valid_until_ms: policy.snapshot.valid_until_ms.min(sender.valid_until_ms),
            source_id: source_id.clone(),
            monitor_origins: master.monitor_origins.clone(),
            collection_interval_ms: DEFAULT_COLLECTION_MS,
            instances,
            host: sender.host_collector.then_some(Resource {
                resource_id: sender.host_id,
                generation: 1,
                store_metrics: true,
            }),
        }),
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
            request.project_id.is_some() && request.scopes.is_subset(&read_scopes())
        }
        ScopeType::Installation => {
            request.project_id.is_none()
                && role == AccountRole::Admin
                && master.audit_read
                && request.scopes == [Scope::Audit].into()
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
        .ok_or((StatusCode::NOT_FOUND, "Monitor project not found."))?;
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
    use super::*;
    use ring::rand::SystemRandom;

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
        let master = Master {
            issuer: "test".into(),
            key_id: "test".into(),
            keys: HashMap::from([("test".into(), key.public_key().as_ref().try_into()?)]),
            key,
            monitor_origins: vec!["https://monitor.example.test/".into()],
            monitors: HashMap::new(),
            authority: None,
            audit_read: false,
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
        db.execute(
            "INSERT INTO vmotter.observation_instance_policy(job_id,store_metrics,metrics,history)
                    VALUES($1,true,true,true)",
            &[&job],
        )?;
        let enabled = master.build_policy()?;
        let first = &enabled.snapshot.placements[&resource][0];
        assert_eq!(first.source_id, host.to_string());
        assert!(enabled.snapshot.revision > initial.snapshot.revision);
        assert_eq!(
            enabled.snapshot.revision,
            master.build_policy()?.snapshot.revision
        );
        db.execute("UPDATE vmotter.jobs SET host='second' WHERE id=$1", &[&job])?;
        let moved = master.build_policy()?;
        let placements = &moved.snapshot.placements[&resource];
        assert_eq!(placements.len(), 2);
        assert!(
            placements[0]
                .until_ms
                .is_some_and(|end| end <= placements[1].from_ms)
        );
        assert_eq!(placements[1].source_id, other.to_string());
        assert!(placements[1].generation > first.generation);
        db.execute("UPDATE vmotter.observation_instance_policy SET store_metrics=false,metrics=false,history=false WHERE job_id=$1", &[&job])?;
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
