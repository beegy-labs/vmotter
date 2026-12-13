use crate::jobs;
use anyhow::{Context, Result, ensure};
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use axum::{
    Json,
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, Uri, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde::Deserialize;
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

fn session_hash(session: Uuid) -> SessionHash {
    Sha256::digest(session.as_bytes()).into()
}

fn read_sessions(
    client: &mut impl postgres::GenericClient,
) -> Result<HashMap<SessionHash, Instant>> {
    let now = Instant::now();
    let rows = client.query(
        "SELECT token_hash, EXTRACT(EPOCH FROM expires_at - now())::bigint
         FROM vmotter.admin_sessions WHERE expires_at > now()",
        &[],
    )?;
    rows.into_iter()
        .map(|row| {
            let key: &[u8] = row.get(0);
            let remaining: i64 = row.get(1);
            Ok((
                key.try_into()?,
                now + Duration::from_secs(remaining.max(0) as u64),
            ))
        })
        .collect()
}

#[derive(Default)]
struct SessionState {
    active: HashMap<SessionHash, Instant>,
    last_login_attempt: Option<Instant>,
    last_password_attempt: Option<Instant>,
}

pub(crate) struct Auth {
    token: String,
    password_hash: Option<String>,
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
    pub(crate) fn from_env() -> Result<Self> {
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
        Ok(Self {
            token,
            password_hash,
            sessions: Mutex::new(SessionState {
                active: read_sessions(&mut jobs::connect()?)?,
                ..SessionState::default()
            }),
            credential_gate: Arc::default(),
        })
    }

    fn accepts_bearer(&self, headers: &HeaderMap) -> bool {
        matches_bearer(headers, &self.token)
    }

    pub(crate) fn accepts_session(&self, headers: &HeaderMap) -> bool {
        let Some(session) = session_cookie(headers) else {
            return false;
        };
        self.sessions
            .lock()
            .expect("session state")
            .active
            .get(&session_hash(session))
            .is_some_and(|expiry| *expiry > Instant::now())
    }

    fn verify_password(&self, password: &str, stored: Option<&str>) -> bool {
        match stored.or(self.password_hash.as_deref()) {
            Some(hash) => PasswordHash::new(hash).ok().is_some_and(|hash| {
                Argon2::default()
                    .verify_password(password.as_bytes(), &hash)
                    .is_ok()
            }),
            None => bool::from(password.as_bytes().ct_eq(self.token.as_bytes())),
        }
    }
}

fn session_cookie(headers: &HeaderMap) -> Option<Uuid> {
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
    bearer_token(headers)
        .is_some_and(|value| bool::from(value.as_bytes().ct_eq(token.as_bytes())))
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
    State(auth): State<std::sync::Arc<Auth>>,
    request: Request,
    next: Next,
) -> Response {
    if !auth.accepts_bearer(request.headers()) {
        if !auth.accepts_session(request.headers()) {
            return (StatusCode::UNAUTHORIZED, "Sign in to VMOtter.").into_response();
        }
        if !matches!(*request.method(), Method::GET | Method::HEAD)
            && !same_origin(request.headers())
        {
            return (StatusCode::FORBIDDEN, "Invalid request origin.").into_response();
        }
    }
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        "no-store".parse().expect("static header"),
    );
    response
}

pub(crate) async fn login(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    Json(input): Json<Login>,
) -> Response {
    if !same_origin(&headers) {
        return (StatusCode::FORBIDDEN, "Invalid request origin.").into_response();
    }
    if input.username.len() > 100 || input.password.len() > 512 {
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
        let mut db = jobs::connect()?;
        let mut tx = db.transaction()?;
        let row = tx.query_one(
            "SELECT password_hash FROM vmotter.admin_password WHERE id",
            &[],
        )?;
        if !(auth.verify_password(&input.password, row.get(0)) && input.username == "admin") {
            return Ok(None);
        }

        let id = Uuid::new_v4();
        tx.execute(
            "DELETE FROM vmotter.admin_sessions WHERE expires_at <= now()",
            &[],
        )?;
        if let Some(previous) = previous {
            tx.execute(
                "DELETE FROM vmotter.admin_sessions WHERE token_hash = $1",
                &[&&previous[..]],
            )?;
        }
        tx.execute(
            "INSERT INTO vmotter.admin_sessions (token_hash, expires_at)
             VALUES ($1, now() + make_interval(secs => $2))",
            &[&&session_hash(id)[..], &(SESSION_SECONDS as f64)],
        )?;
        tx.execute(
            "DELETE FROM vmotter.admin_sessions WHERE token_hash IN (
                SELECT token_hash FROM vmotter.admin_sessions ORDER BY expires_at DESC OFFSET 64
            )",
            &[],
        )?;
        let active = read_sessions(&mut tx)?;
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

pub(crate) async fn change_password(
    State(auth): State<Arc<Auth>>,
    headers: HeaderMap,
    Json(input): Json<ChangePassword>,
) -> Response {
    if !same_origin(&headers) {
        return credential_error(StatusCode::FORBIDDEN, "invalid_origin");
    }
    let gate = auth.credential_gate.clone().lock_owned().await;
    if !auth.accepts_session(&headers) {
        return credential_error(StatusCode::UNAUTHORIZED, "sign_in_required");
    }
    if input.current_password.is_empty()
        || input.current_password.len() > 512
        || input.new_password.chars().count() < 12
        || input.new_password.len() > 512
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
        let mut db = jobs::connect()?;
        let mut tx = db.transaction()?;
        let row = tx.query_one(
            "SELECT password_hash FROM vmotter.admin_password WHERE id FOR UPDATE",
            &[],
        )?;
        if !verifier.verify_password(&input.current_password, row.get(0)) {
            return Ok(false);
        }
        let salt = SaltString::encode_b64(Uuid::new_v4().as_bytes())
            .map_err(|_| anyhow::anyhow!("could not encode password salt"))?;
        let hash = Argon2::default()
            .hash_password(input.new_password.as_bytes(), &salt)
            .map_err(|_| anyhow::anyhow!("could not hash admin password"))?
            .to_string();
        tx.execute(
            "UPDATE vmotter.admin_password SET password_hash = $1 WHERE id",
            &[&hash],
        )?;
        tx.execute("DELETE FROM vmotter.admin_sessions", &[])?;
        tx.commit()?;
        verifier
            .sessions
            .lock()
            .expect("session state")
            .active
            .clear();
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
            jobs::connect()?.execute(
                "DELETE FROM vmotter.admin_sessions WHERE token_hash = $1",
                &[&&key[..]],
            )?;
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

fn session_response(id: Option<Uuid>) -> Response {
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
