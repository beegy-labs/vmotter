use super::accounts;
use anyhow::{Context, Result, ensure};
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use axum::{
    Extension, Json,
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, Uri, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    env,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use uuid::Uuid;

const COOKIE: &str = "__Host-vmotter_session";
const SESSION_SECONDS: u64 = 8 * 60 * 60;
type SessionHash = [u8; 32];

pub(crate) fn session_hash(session: Uuid) -> SessionHash {
    Sha256::digest(session.as_bytes()).into()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Role {
    Admin,
    Viewer,
    Project,
}

#[derive(Clone, Copy)]
pub(crate) struct ReadOnly(pub(crate) bool);

#[derive(Clone, Copy)]
pub(crate) struct Principal(pub(crate) Uuid);

pub(crate) fn derive_id(label: &[u8], input: &[u8]) -> Uuid {
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    hash.update(label);
    hash.update(input);
    let hash = hash.finish();
    Uuid::from_bytes(hash.as_ref()[..16].try_into().expect("SHA-256 length"))
}

pub(crate) fn legacy_admin_id(installation: Uuid) -> Uuid {
    derive_id(b"monitor:legacy-admin:", installation.as_bytes())
}

pub(crate) fn audit_actor(tx: &mut postgres::Transaction<'_>, actor: Option<Uuid>) -> anyhow::Result<Uuid> {
    if let Some(actor) = actor {
        return Ok(actor);
    }
    let installation = tx
        .query_one("SELECT id FROM vmotter.fleet_installation WHERE singleton", &[])?
        .get(0);
    Ok(legacy_admin_id(installation))
}


#[derive(Clone)]
pub(crate) struct ProjectScope(pub(crate) String);

struct Session {
    expires_at: Instant,
    role: Role,
}

fn read_sessions(
    client: &mut impl postgres::GenericClient,
    viewer_fingerprint: Option<&SessionHash>,
) -> Result<HashMap<SessionHash, Session>> {
    let now = Instant::now();
    let fingerprint = viewer_fingerprint.map(|hash| hash.as_slice());
    let rows = client.query(
        "SELECT token_hash, EXTRACT(EPOCH FROM expires_at - now())::bigint, 'admin'::text
         FROM vmotter.admin_sessions WHERE expires_at > now()
         UNION ALL
         SELECT token_hash, EXTRACT(EPOCH FROM expires_at - now())::bigint, 'viewer'::text
         FROM vmotter.viewer_sessions WHERE expires_at > now() AND credential_fingerprint = $1",
        &[&fingerprint],
    )?;
    rows.into_iter()
        .map(|row| {
            let key: &[u8] = row.get(0);
            let remaining: i64 = row.get(1);
            let role = if row.get::<_, &str>(2) == "viewer" {
                Role::Viewer
            } else {
                Role::Admin
            };
            Ok((
                key.try_into()?,
                Session {
                    expires_at: now + Duration::from_secs(remaining.max(0) as u64),
                    role,
                },
            ))
        })
        .collect()
}

#[derive(Default)]
struct SessionState {
    active: HashMap<SessionHash, Session>,
    last_login_attempt: Option<Instant>,
    last_password_attempt: Option<Instant>,
}

pub(crate) struct Auth {
    token: String,
    installation_admin: Uuid,
    shared_sessions: bool,
    password_hash: Option<String>,
    viewer_hash: Option<String>,
    viewer_fingerprint: Option<SessionHash>,
    sessions: Mutex<SessionState>,
    credential_gate: Arc<tokio::sync::Mutex<()>>,
}

#[derive(Deserialize)]
pub(crate) struct Login {
    username: String,
    password: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChangePassword {
    current_password: String,
    new_password: String,
}

impl Auth {
    pub(crate) fn from_env(shared_sessions: bool) -> Result<Self> {
        let token = env::var("VMOTTER_ADMIN_TOKEN").context("set VMOTTER_ADMIN_TOKEN")?;
        ensure!(
            token.len() >= 32 && token.bytes().all(|c| c.is_ascii_graphic()),
            "use an admin token of at least 32 ASCII characters"
        );
        let password_hash = env::var("VMOTTER_ADMIN_PASSWORD_HASH").ok();
        if let Some(hash) = &password_hash {
            let hash = PasswordHash::new(hash)
                .map_err(|_| anyhow::anyhow!("invalid admin password hash"))?;
            ensure!(
                hash.algorithm.as_str() == "argon2id",
                "use an Argon2id admin password hash"
            );
        }
        let viewer_hash = env::var("VMOTTER_VIEWER_PASSWORD_HASH").ok();
        if let Some(hash) = &viewer_hash {
            let parsed = PasswordHash::new(hash)
                .map_err(|_| anyhow::anyhow!("invalid viewer password hash"))?;
            ensure!(
                parsed.algorithm.as_str() == "argon2id"
                    && parsed.hash.is_some()
                    && parsed.salt.is_some(),
                "use an Argon2id viewer password hash"
            );
        }
        Self::with_credentials(token, password_hash, viewer_hash, shared_sessions)
    }

    pub(crate) fn with_credentials(
        token: String,
        password_hash: Option<String>,
        viewer_hash: Option<String>,
        shared_sessions: bool,
    ) -> Result<Self> {
        let viewer_fingerprint = viewer_hash
            .as_ref()
            .map(|hash| Sha256::digest(hash.as_bytes()).into());
        let mut db = crate::storage::connect()?;
        Ok(Self {
            token,
            installation_admin: accounts::installation_admin(&mut db)?,
            shared_sessions,
            password_hash,
            viewer_hash,
            viewer_fingerprint,
            sessions: Mutex::new(SessionState {
                active: read_sessions(&mut db, viewer_fingerprint.as_ref())?,
                ..SessionState::default()
            }),
            credential_gate: Arc::default(),
        })
    }

    pub(crate) fn viewer_fingerprint(&self) -> Option<[u8; 32]> {
        self.viewer_fingerprint
    }

    fn accepts_bearer(&self, headers: &HeaderMap) -> bool {
        matches_bearer(headers, &self.token)
    }

    pub(crate) fn accepts_session(&self, headers: &HeaderMap) -> bool {
        self.session_role(headers) == Some(Role::Admin)
    }

    fn session_role(&self, headers: &HeaderMap) -> Option<Role> {
        let session = session_cookie(headers)?;
        self.sessions
            .lock()
            .expect("session state")
            .active
            .get(&session_hash(session))
            .filter(|session| session.expires_at > Instant::now())
            .map(|session| session.role)
    }

    async fn request_role(&self, headers: &HeaderMap) -> Result<Option<Role>> {
        if let Some(cookie) = session_cookie(headers).filter(|cookie| accounts::managed_cookie(*cookie)) {
            let key = session_hash(cookie);
            return tokio::task::spawn_blocking(move || -> Result<_> {
                Ok(accounts::session(&mut crate::storage::connect()?, &key)?
                    .map(|session| session.role))
            }).await?;
        }
        if !self.shared_sessions {
            return Ok(self.session_role(headers));
        }
        let Some(cookie) = session_cookie(headers) else {
            return Ok(None);
        };
        let key = session_hash(cookie);
        let viewer = self.viewer_fingerprint;
        let session = tokio::task::spawn_blocking(move || -> Result<Option<Session>> {
            let fingerprint = viewer.as_ref().map(|hash| hash.as_slice());
            let row = crate::storage::connect()?.query_opt(
                "SELECT 'admin'::text AS role, floor(extract(epoch FROM expires_at - now()))::bigint
                 FROM vmotter.admin_sessions WHERE token_hash=$1 AND expires_at>now()
                 UNION ALL
                 SELECT 'viewer'::text, floor(extract(epoch FROM expires_at - now()))::bigint
                 FROM vmotter.viewer_sessions WHERE token_hash=$1 AND expires_at>now()
                     AND credential_fingerprint=$2",
                &[&&key[..], &fingerprint],
            )?;
            Ok(row.map(|row| Session {
                role: if row.get::<_, &str>(0) == "admin" {
                    Role::Admin
                } else {
                    Role::Viewer
                },
                expires_at: Instant::now()
                    + Duration::from_secs(row.get::<_, i64>(1).max(0) as u64),
            }))
        })
        .await??;
        let mut sessions = self.sessions.lock().expect("session state");
        if let Some(session) = session {
            let role = session.role;
            sessions
                .active
                .retain(|_, cached| cached.expires_at > Instant::now());
            sessions.active.insert(key, session);
            Ok(Some(role))
        } else {
            sessions.active.remove(&key);
            Ok(None)
        }
    }

    pub(crate) async fn check_session(&self, headers: &HeaderMap) -> Result<bool> {
        Ok(self.request_role(headers).await? == Some(Role::Admin))
    }

    fn verify_password(&self, password: &str, stored: Option<&str>) -> bool {
        match stored.or(self.password_hash.as_deref()) {
            Some(hash) => verify_argon2(password, hash),
            None => bool::from(password.as_bytes().ct_eq(self.token.as_bytes())),
        }
    }
}

pub(crate) fn hash_password(password: &str) -> Result<String> {
    let salt = SaltString::encode_b64(Uuid::new_v4().as_bytes())
        .map_err(|_| anyhow::anyhow!("could not encode password salt"))?;
    Ok(Argon2::default().hash_password(password.as_bytes(), &salt)
        .map_err(|_| anyhow::anyhow!("could not hash password"))?.to_string())
}

pub(crate) async fn project_session(headers: &HeaderMap) -> Result<Option<(ProjectScope, Principal)>> {
    let Some(session) = session_cookie(headers) else { return Ok(None); };
    let key = session_hash(session);
    tokio::task::spawn_blocking(move || -> Result<_> {
        let mut db = crate::storage::connect()?;
        if accounts::managed_cookie(session) {
            return Ok(accounts::session(&mut db, &key)?.filter(|session| !session.read_only)
                .and_then(|session| session.project.map(|id| (ProjectScope(id), Principal(session.user_id)))));
        }
        Ok(db.query_opt(
            "SELECT s.project_id,u.id FROM vmotter.project_sessions s
             JOIN vmotter.users u ON u.legacy_project=s.project_id AND u.enabled
             JOIN vmotter.project_members m ON m.project_id=s.project_id AND m.user_id=u.id
             WHERE s.token_hash=$1 AND s.expires_at>now() AND m.role='operator'",
            &[&&key[..]],
        )?.map(|row| (ProjectScope(row.get(0)), Principal(row.get(1)))))
    }).await?
}

pub(crate) fn verify_argon2(password: &str, hash: &str) -> bool {
    PasswordHash::new(hash).ok().is_some_and(|hash| {
        Argon2::default()
            .verify_password(password.as_bytes(), &hash)
            .is_ok()
    })
}

pub(crate) fn session_cookie(headers: &HeaderMap) -> Option<Uuid> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|cookies| cookies.split(';'))
        .filter_map(|cookie| cookie.trim().split_once('='))
        .find_map(|(name, value)| {
            (name == COOKIE)
                .then(|| Uuid::parse_str(value).ok())
                .flatten()
        })
}

pub(crate) fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
}

pub(crate) fn matches_bearer(headers: &HeaderMap, token: &str) -> bool {
    bearer_token(headers).is_some_and(|value| bool::from(value.as_bytes().ct_eq(token.as_bytes())))
}

pub(crate) fn same_origin(headers: &HeaderMap) -> bool {
    let Some(host) = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<Uri>().ok())
        .is_some_and(|origin| {
            let scheme = origin.scheme_str();
            let loopback = origin
                .host()
                .is_some_and(|name| matches!(name, "localhost" | "127.0.0.1" | "[::1]"));
            origin
                .authority()
                .is_some_and(|authority| authority.as_str() == host)
                && (scheme == Some("https") || (scheme == Some("http") && loopback))
        })
}

pub(crate) async fn authenticate(
    State((auth, allow_project)): State<(Arc<Auth>, bool)>,
    mut request: Request,
    next: Next,
) -> Response {
    let mut scope = None;
    let mut read_only = false;
    let mut principal = None;
    let role = if auth.accepts_bearer(request.headers()) {
        Role::Admin
    } else {
        let role = if let Some(cookie) = session_cookie(request.headers()).filter(|cookie| accounts::managed_cookie(*cookie)) {
            let key = session_hash(cookie);
            let active = tokio::task::spawn_blocking(move || -> Result<_> {
                accounts::session(&mut crate::storage::connect()?, &key)
            }).await;
            match active {
                Ok(Ok(Some(session))) if allow_project == (session.role == Role::Project) => {
                    scope = session.project.map(ProjectScope);
                    read_only = session.read_only;
                    principal = Some(Principal(session.user_id));
                    session.role
                }
                Ok(Ok(_)) => return (StatusCode::UNAUTHORIZED, "Sign in to VMOtter.").into_response(),
                _ => return credential_error(StatusCode::SERVICE_UNAVAILABLE, "account_unavailable"),
            }
        } else {
            match auth.request_role(request.headers()).await {
            Ok(Some(Role::Admin)) => {
                principal = Some(Principal(auth.installation_admin));
                Role::Admin
            }
            Ok(Some(role)) => role,
            Ok(None) if allow_project => match project_session(request.headers()).await {
                Ok(Some((project, user))) => {
                    scope = Some(project);
                    principal = Some(user);
                    Role::Project
                }
                Ok(None) => return (StatusCode::UNAUTHORIZED, "Sign in to VMOtter.").into_response(),
                Err(error) => {
                    eprintln!("VMOtter project session verification: {error:#}");
                    return credential_error(StatusCode::SERVICE_UNAVAILABLE, "account_unavailable");
                }
            },
            Ok(None) => return (StatusCode::UNAUTHORIZED, "Sign in to VMOtter.").into_response(),
            Err(error) => {
                eprintln!("VMOtter session verification: {error:#}");
                return credential_error(StatusCode::SERVICE_UNAVAILABLE, "account_unavailable");
            }
        }
        };
        if !matches!(*request.method(), Method::GET | Method::HEAD) {
            // Token issuance narrows a live read-only session and still requires same-origin.
            let read_request = request.method() == Method::POST
                && (matches!(request.uri().path(), "/monitor-token" | "/account/project")
                    || request.uri().path().strip_prefix("/vks/clusters/")
                        .and_then(|path| path.strip_suffix("/kubeconfig"))
                        .is_some_and(|id| id.parse::<Uuid>().is_ok()))
                || request.method() == Method::DELETE
                    && request.uri().path().strip_prefix("/vks/clusters/")
                        .and_then(|path| path.split_once("/credentials/"))
                        .is_some_and(|(cluster,credential)| cluster.parse::<Uuid>().is_ok()
                            && credential.parse::<Uuid>().is_ok())
                || request.method() == Method::PUT && request.uri().path() == "/account/password";
            if (role == Role::Viewer || read_only) && !read_request {
                return (StatusCode::FORBIDDEN, "This account has read-only access.").into_response();
            }
            if !same_origin(request.headers()) {
                return (StatusCode::FORBIDDEN, "Invalid request origin.").into_response();
            }
        }
        role
    };
    if allow_project && role == Role::Viewer {
        return (StatusCode::FORBIDDEN, "Console access is required.").into_response();
    }
    if role == Role::Admin {
        scope = Some(ProjectScope(crate::jobs::DEFAULT_PROJECT.to_owned()));
    }
    if let Some(scope) = scope {
        request.extensions_mut().insert(scope);
    }
    request.extensions_mut().insert(role);
    if let Some(principal) = principal { request.extensions_mut().insert(principal); }
    request.extensions_mut().insert(ReadOnly(read_only || role == Role::Viewer));
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        "no-store".parse().expect("static header"),
    );
    response
}

pub(crate) async fn require_admin(request: Request, next: Next) -> Response {
    if request.extensions().get::<Role>() != Some(&Role::Admin) {
        return (StatusCode::FORBIDDEN, "Administrator access is required.").into_response();
    }
    next.run(request).await
}

pub(crate) async fn session(
    Extension(role): Extension<Role>, Extension(read_only): Extension<ReadOnly>, headers: HeaderMap,
) -> Json<serde_json::Value> {
    let managed = session_cookie(&headers).is_some_and(accounts::managed_cookie);
    Json(json!({ "role": role, "read_only": read_only.0, "managed": managed }))
}

pub(crate) async fn login(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    Json(input): Json<Login>,
) -> Response {
    login_on_surface(auth, headers, input, true).await
}

pub(crate) async fn console_login(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    Json(input): Json<Login>,
) -> Response {
    login_on_surface(auth, headers, input, false).await
}

async fn login_on_surface(
    auth: Arc<Auth>,
    headers: HeaderMap,
    input: Login,
    allow_viewer: bool,
) -> Response {
    if !same_origin(&headers) {
        return (StatusCode::FORBIDDEN, "Invalid request origin.").into_response();
    }
    if input.username.len() > 100 || input.password.len() > PASSWORD_MAX_BYTES {
        return (StatusCode::BAD_REQUEST, "Invalid credentials.").into_response();
    }
    {
        let mut sessions = auth.sessions.lock().expect("session state");
        let now = Instant::now();
        if sessions
            .last_login_attempt
            .is_some_and(|last| now.duration_since(last) < Duration::from_secs(1))
        {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                "Wait a moment before trying again.",
            )
                .into_response();
        }
        sessions.last_login_attempt = Some(now);
    }
    let gate = auth.credential_gate.clone().lock_owned().await;
    let previous = session_cookie(&headers).map(session_hash);
    let verified = tokio::task::spawn_blocking(move || -> Result<Option<Uuid>> {
        let _gate = gate;
        let mut db = crate::storage::connect()?;
        let mut tx = db.transaction()?;
        match accounts::login(&mut tx, &input.username, &input.password, allow_viewer)? {
            accounts::Login::Managed(cookie) => {
                if let Some(previous) = previous {
                    revoke_session(&mut tx, &previous)?;
                }
                tx.commit()?;
                if let Some(previous) = previous {
                    auth.sessions.lock().expect("session state").active.remove(&previous);
                }
                return Ok(Some(cookie));
            }
            accounts::Login::Rejected => return Ok(None),
            accounts::Login::Legacy => {}
        }
        let mut project = None;
        let role = match input.username.as_str() {
            "admin" => {
                let row = tx.query_one("SELECT password_hash FROM vmotter.admin_password WHERE id FOR UPDATE", &[])?;
                if !auth.verify_password(&input.password, row.get(0)) { return Ok(None); }
                Role::Admin
            }
            "viewer" if allow_viewer && auth.viewer_hash.as_ref()
                .is_some_and(|hash| verify_argon2(&input.password, hash)) => Role::Viewer,
            username if !allow_viewer => {
                let Some(account) = tx.query_opt(
                    "SELECT project_id, password_hash FROM vmotter.project_accounts WHERE username=$1 FOR UPDATE",
                    &[&username],
                )? else { return Ok(None); };
                if !verify_argon2(&input.password, account.get(1)) { return Ok(None); }
                project = Some(account.get::<_, String>(0));
                Role::Project
            }
            _ => return Ok(None),
        };
        let id = Uuid::new_v4();
        let key = session_hash(id);
        if let Some(previous) = previous {
            revoke_session(&mut tx, &previous)?;
        }
        match role {
            Role::Admin => {
                tx.execute("DELETE FROM vmotter.admin_sessions WHERE expires_at <= now()", &[])?;
                tx.execute(
                    "INSERT INTO vmotter.admin_sessions (token_hash, expires_at)
                     VALUES ($1, now() + make_interval(secs => $2))",
                    &[&&key[..], &(SESSION_SECONDS as f64)],
                )?;
                tx.execute(
                    "DELETE FROM vmotter.admin_sessions WHERE token_hash IN (
                         SELECT token_hash FROM vmotter.admin_sessions ORDER BY expires_at DESC OFFSET 64
                     )", &[],
                )?;
            }
            Role::Viewer => {
                let fingerprint = auth.viewer_fingerprint.context("viewer credential missing")?;
                tx.execute("DELETE FROM vmotter.viewer_sessions WHERE expires_at <= now()", &[])?;
                tx.execute(
                    "INSERT INTO vmotter.viewer_sessions (token_hash, expires_at, credential_fingerprint)
                     VALUES ($1, now() + make_interval(secs => $2), $3)",
                    &[&&key[..], &(SESSION_SECONDS as f64), &&fingerprint[..]],
                )?;
                tx.execute(
                    "DELETE FROM vmotter.viewer_sessions WHERE token_hash IN (
                         SELECT token_hash FROM vmotter.viewer_sessions ORDER BY expires_at DESC OFFSET 64
                     )", &[],
                )?;
            }
            Role::Project => {
                let project = project.context("missing authenticated project")?;
                tx.execute("DELETE FROM vmotter.project_sessions WHERE expires_at <= now()", &[])?;
                tx.execute(
                    "INSERT INTO vmotter.project_sessions (token_hash, project_id, expires_at)
                     VALUES ($1, $2, now() + make_interval(secs => $3))",
                    &[&&key[..], &project, &(SESSION_SECONDS as f64)],
                )?;
                tx.execute(
                    "DELETE FROM vmotter.project_sessions WHERE token_hash IN (
                         SELECT token_hash FROM vmotter.project_sessions WHERE project_id=$1
                         ORDER BY expires_at DESC OFFSET 32
                     )", &[&project],
                )?;
            }
        }
        let active = read_sessions(&mut tx, auth.viewer_fingerprint.as_ref())?;
        tx.commit()?;
        auth.sessions.lock().expect("session state").active = active;
        Ok(Some(id))
    })
    .await;
    match verified {
        Ok(Ok(Some(id))) => session_response(Some(id)),
        Ok(Ok(None)) => {
            (StatusCode::UNAUTHORIZED, "Incorrect username or password.").into_response()
        }
        _ => credential_error(StatusCode::SERVICE_UNAVAILABLE, "account_unavailable"),
    }
}

pub(crate) const PASSWORD_MIN_CHARACTERS: usize = 12;
pub(crate) const PASSWORD_MAX_BYTES: usize = 512;

pub(crate) async fn change_password(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    Json(input): Json<ChangePassword>,
) -> Response {
    if !same_origin(&headers) {
        return credential_error(StatusCode::FORBIDDEN, "invalid_origin");
    }
    if let Some(cookie) = session_cookie(&headers).filter(|cookie| accounts::managed_cookie(*cookie)) {
        return match tokio::task::spawn_blocking(move || accounts::change_password(
            &session_hash(cookie), &input.current_password, &input.new_password,
        )).await {
            Ok(Ok(true)) => session_response(None),
            Ok(Ok(false)) => credential_error(StatusCode::BAD_REQUEST, "incorrect_current_password"),
            Ok(Err(accounts::Failure::Invalid)) => credential_error(StatusCode::BAD_REQUEST, "invalid_password_length"),
            _ => credential_error(StatusCode::SERVICE_UNAVAILABLE, "account_unavailable"),
        };
    }
    let gate = auth.credential_gate.clone().lock_owned().await;
    if !auth.accepts_session(&headers) {
        return credential_error(StatusCode::UNAUTHORIZED, "sign_in_required");
    }
    if input.current_password.is_empty()
        || input.current_password.len() > PASSWORD_MAX_BYTES
        || input.new_password.chars().count() < PASSWORD_MIN_CHARACTERS
        || input.new_password.len() > PASSWORD_MAX_BYTES
    {
        return credential_error(StatusCode::BAD_REQUEST, "invalid_password_length");
    }
    if input.new_password == input.current_password {
        return credential_error(StatusCode::BAD_REQUEST, "password_unchanged");
    }
    {
        let mut sessions = auth.sessions.lock().expect("session state");
        let now = Instant::now();
        if sessions
            .last_password_attempt
            .is_some_and(|last| now.duration_since(last) < Duration::from_secs(1))
        {
            return credential_error(StatusCode::TOO_MANY_REQUESTS, "password_rate_limited");
        }
        sessions.last_password_attempt = Some(now);
    }
    let verifier = auth.clone();
    let updated = tokio::task::spawn_blocking(move || -> Result<bool> {
        let _gate = gate;
        let mut db = crate::storage::connect()?;
        let mut tx = db.transaction()?;
        let row = tx.query_one(
            "SELECT password_hash FROM vmotter.admin_password WHERE id FOR UPDATE",
            &[],
        )?;
        if !verifier.verify_password(&input.current_password, row.get(0)) {
            return Ok(false);
        }
        let hash = hash_password(&input.new_password)?;
        tx.execute(
            "UPDATE vmotter.admin_password SET password_hash = $1 WHERE id",
            &[&hash],
        )?;
        tx.execute(
            "DELETE FROM vmotter.admin_sessions",
            &[],
        )?;
        tx.commit()?;
        verifier
            .sessions
            .lock()
            .expect("session state")
            .active
            .retain(|_, session| session.role == Role::Viewer);
        Ok(true)
    })
    .await;
    match updated {
        Ok(Ok(true)) => session_response(None),
        Ok(Ok(false)) => credential_error(StatusCode::BAD_REQUEST, "incorrect_current_password"),
        _ => credential_error(StatusCode::SERVICE_UNAVAILABLE, "account_unavailable"),
    }
}

fn credential_error(status: StatusCode, code: &'static str) -> Response {
    (status, Json(json!({ "code": code }))).into_response()
}

fn revoke_session(client: &mut impl postgres::GenericClient, key: &SessionHash) -> Result<()> {
    client.execute(
        "WITH admins AS (DELETE FROM vmotter.admin_sessions WHERE token_hash = $1),
              viewers AS (DELETE FROM vmotter.viewer_sessions WHERE token_hash = $1),
              managed AS (DELETE FROM vmotter.user_sessions WHERE token_hash = $1)
         DELETE FROM vmotter.project_sessions WHERE token_hash = $1",
        &[&&key[..]],
    )?;
    Ok(())
}

pub(crate) async fn logout(
    State(auth): State<std::sync::Arc<Auth>>,
    headers: HeaderMap,
) -> Response {
    if !same_origin(&headers) {
        return (StatusCode::FORBIDDEN, "Invalid request origin.").into_response();
    }
    if let Some(session) = session_cookie(&headers) {
        let gate = auth.credential_gate.clone().lock_owned().await;
        let revoked = tokio::task::spawn_blocking(move || -> Result<()> {
            let _gate = gate;
            let key = session_hash(session);
            revoke_session(&mut crate::storage::connect()?, &key)?;
            auth.sessions
                .lock()
                .expect("session state")
                .active
                .remove(&key);
            Ok(())
        })
        .await;
        if !matches!(revoked, Ok(Ok(()))) {
            return credential_error(StatusCode::SERVICE_UNAVAILABLE, "account_unavailable");
        }
    }
    session_response(None)
}

pub(crate) fn session_response(id: Option<Uuid>) -> Response {
    let value = match id {
        Some(id) => format!("{id}; Max-Age={SESSION_SECONDS}"),
        None => "; Max-Age=0".into(),
    };
    (
        [
            (
                header::SET_COOKIE,
                format!("{COOKIE}={value}; Path=/; Secure; HttpOnly; SameSite=Strict"),
            ),
            (header::CACHE_CONTROL, "no-store".into()),
        ],
        Json(serde_json::json!({"ok": true})),
    )
        .into_response()
}
