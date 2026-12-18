use super::{ApiError, App};
use crate::identity::auth::{self, Role as AccountRole};
use anyhow::{Context, Result, ensure};
use axum::{
    Extension, Json, Router,
    extract::State,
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
        Lease, MetricsAccess, POLICY_FRESHNESS_MS, Placement, Policy, Resource, Role, Sender,
        SessionGrant, Snapshot,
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
    monitors: Vec<ClientIdentity>,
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
    policy: RwLock<Option<Arc<Policy>>>,
}

impl Settings {
    pub(super) fn prepare(
        self,
        viewer_fingerprint: Option<[u8; 32]>,
    ) -> Result<(Arc<Master>, SocketAddr, tls::Acceptor)> {
        let tls = tls::acceptor(self.tls)?;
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
            !self.monitors.is_empty()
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
        .route("/api/internal/monitor/v1/config", get(config))
        .with_state(master);
    tokio::select! {
        result = tls::serve(listener, router, acceptor) => result?,
        _ = refresh => unreachable!(),
    }
    Ok(())
}

fn epoch_ms() -> u64 {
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
    [Scope::Metrics, Scope::History].into()
}

fn parse_role(value: &str) -> AccountRole {
    match value {
        "admin" => AccountRole::Admin,
        "viewer" => AccountRole::Viewer,
        _ => AccountRole::Project,
    }
}

const SESSION_ROWS: &str = "
    SELECT 'admin'::text AS role, token_hash, NULL::uuid AS project, expires_at
    FROM vmotter.admin_sessions
    UNION ALL
    SELECT 'viewer'::text, token_hash, NULL::uuid, expires_at
    FROM vmotter.viewer_sessions WHERE credential_fingerprint=$1
    UNION ALL
    SELECT 'project'::text, session.token_hash, project.observation_id, session.expires_at
    FROM vmotter.project_sessions session JOIN vmotter.projects project ON project.id=session.project_id";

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
        let mut senders = HashMap::new();
        for (worker, node) in &self.nodes {
            if node.identity.valid_until_ms <= now
                || tx
                    .query_opt(
                        "SELECT 1 FROM vmotter.fleet_hosts WHERE id=$1 AND worker_name=$2",
                        &[&node.host_id, worker],
                    )?
                    .is_none()
            {
                continue;
            }
            senders.insert(
                node.host_id.to_string(),
                Sender {
                    role: Role::Node,
                    host_id: node.host_id,
                    certificate_sha256: node.identity.certificate_sha256,
                    valid_until_ms: node.identity.valid_until_ms,
                    host_collector: node.host_collector,
                },
            );
        }
        let (placements, metrics_access) = self.reconcile_placements(&mut tx, &senders, now)?;
        let rows = tx.query(&format!("SELECT role, token_hash, project, floor(extract(epoch FROM expires_at)*1000)::bigint FROM ({SESSION_ROWS}) sessions WHERE expires_at>clock_timestamp()"), &[&self.viewer_fingerprint.as_ref().map(|value| value.as_slice())])?;
        let mut sessions = HashMap::new();
        for row in rows {
            let role = parse_role(row.get(0));
            let hash: &[u8] = row.get(1);
            let project: Option<Uuid> = row.get(2);
            let valid_until_ms: i64 = row.get(3);
            let grant = SessionGrant {
                user_id: account_id(installation_id, role, project),
                permission_version: 1,
                valid_until_ms: valid_until_ms.try_into()?,
                installation: BTreeSet::new(),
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
        let mut policy = Policy {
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

    fn reconcile_placements(
        &self,
        tx: &mut Transaction<'_>,
        senders: &HashMap<String, Sender>,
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
            let Some(node) = self.nodes.get(worker) else {
                continue;
            };
            let source = node.host_id.to_string();
            if senders.contains_key(&source)
                && desired
                    .insert(
                        resource,
                        (
                            row.get::<_, Uuid>(0),
                            row.get::<_, Uuid>(2),
                            source,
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

async fn state(
    State(master): State<Arc<Master>>,
    Extension(peer): Extension<VerifiedCertificate>,
) -> Result<impl IntoResponse, StatusCode> {
    let now = epoch_ms();
    if !master
        .monitors
        .get(&peer.0)
        .is_some_and(|until| *until > now)
    {
        return Err(StatusCode::FORBIDDEN);
    }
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
    Extension(peer): Extension<VerifiedCertificate>,
) -> Result<impl IntoResponse, StatusCode> {
    let now = epoch_ms();
    let policy = master.current(now).await?;
    let (source_id, sender) = policy
        .snapshot
        .senders
        .iter()
        .find(|(_, sender)| sender.certificate_sha256 == peer.0 && sender.valid_until_ms > now)
        .ok_or(StatusCode::FORBIDDEN)?;
    let instances = policy
        .snapshot
        .placements
        .values()
        .flatten()
        .filter(|placement| {
            placement.source_id == *source_id
                && placement.from_ms <= now
                && placement.until_ms.is_none()
        })
        .map(|placement| Resource {
            resource_id: placement.resource_id,
            generation: placement.generation,
            store_metrics: true,
        })
        .collect();
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(Lease {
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
    project_id: String,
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
    if !auth::same_origin(&headers)
        || request.scopes.is_empty()
        || !request.scopes.is_subset(&read_scopes())
    {
        return Err((StatusCode::FORBIDDEN, "Monitor scope or origin is invalid."));
    }
    let cookie =
        auth::session_cookie(&headers).ok_or((StatusCode::UNAUTHORIZED, "Sign in to VMOtter."))?;
    let hash = auth::session_hash(cookie);
    let viewer = master.viewer_fingerprint;
    let project_id = task::spawn_blocking(move || -> Result<Option<Uuid>> {
        let row = crate::storage::connect()?.query_opt(
            &format!(
                "SELECT session.role, requested.observation_id FROM ({SESSION_ROWS}) session
                      JOIN vmotter.projects requested ON requested.id=$3
                      WHERE session.token_hash=$2 AND session.expires_at>clock_timestamp()
                        AND (session.project IS NULL OR session.project=requested.observation_id)"
            ),
            &[
                &viewer.as_ref().map(|value| value.as_slice()),
                &&hash[..],
                &request.project_id,
            ],
        )?;
        Ok(row
            .filter(|row| parse_role(row.get(0)) == role)
            .map(|row| row.get(1)))
    })
    .await
    .map_err(|_| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "Monitor authorization unavailable.",
        )
    })?
    .map_err(|_| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "Monitor authorization unavailable.",
        )
    })?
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
        sub: account_id(installation_id, role, Some(project_id)),
        installation_id,
        scope_type: ScopeType::Project,
        project_id: Some(project_id),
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
