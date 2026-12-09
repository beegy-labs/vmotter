use anyhow::{Context, Result, ensure};
use argon2::{Argon2, PasswordHash, PasswordVerifier};
use axum::{
    Json,
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, Uri, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use std::{
    collections::HashMap,
    env,
    sync::Mutex,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use uuid::Uuid;

const COOKIE: &str = "__Host-vmotter_session";
const SESSION_SECONDS: u64 = 8 * 60 * 60;

#[derive(Default)]
struct SessionState {
    active: HashMap<Uuid, Instant>,
    last_login_attempt: Option<Instant>,
}

pub(crate) struct Auth {
    token: String,
    password_hash: Option<String>,
    sessions: Mutex<SessionState>,
}

#[derive(Deserialize)]
pub(crate) struct Login {
    username: String,
    password: String,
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
            sessions: Mutex::default(),
        })
    }

    fn accepts_bearer(&self, headers: &HeaderMap) -> bool {
        headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .is_some_and(|value| bool::from(value.as_bytes().ct_eq(self.token.as_bytes())))
    }

    fn accepts_session(&self, headers: &HeaderMap) -> bool {
        let Some(session) = session_cookie(headers) else {
            return false;
        };
        self.sessions
            .lock()
            .expect("session state")
            .active
            .get(&session)
            .is_some_and(|expiry| *expiry > Instant::now())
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

fn same_origin(headers: &HeaderMap) -> bool {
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
    State(auth): State<std::sync::Arc<Auth>>,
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
    let verifier = auth.clone();
    let verified = tokio::task::spawn_blocking(move || {
        let password_matches = match &verifier.password_hash {
            Some(hash) => PasswordHash::new(hash).ok().is_some_and(|hash| {
                Argon2::default()
                    .verify_password(input.password.as_bytes(), &hash)
                    .is_ok()
            }),
            None => bool::from(input.password.as_bytes().ct_eq(verifier.token.as_bytes())),
        };
        password_matches && input.username == "admin"
    })
    .await
    .unwrap_or(false);
    if !verified {
        return (StatusCode::UNAUTHORIZED, "Incorrect username or password.").into_response();
    }

    let id = Uuid::new_v4();
    let mut sessions = auth.sessions.lock().expect("session state");
    let now = Instant::now();
    sessions.active.retain(|_, expiry| *expiry > now);
    if let Some(previous) = session_cookie(&headers) {
        sessions.active.remove(&previous);
    }
    if sessions.active.len() >= 64 {
        if let Some(oldest) = sessions
            .active
            .iter()
            .min_by_key(|(_, expiry)| *expiry)
            .map(|(id, _)| *id)
        {
            sessions.active.remove(&oldest);
        }
    }
    sessions
        .active
        .insert(id, now + Duration::from_secs(SESSION_SECONDS));
    session_response(Some(id))
}

pub(crate) async fn logout(
    State(auth): State<std::sync::Arc<Auth>>,
    headers: HeaderMap,
) -> Response {
    if !same_origin(&headers) {
        return (StatusCode::FORBIDDEN, "Invalid request origin.").into_response();
    }
    if let Some(session) = session_cookie(&headers) {
        auth.sessions
            .lock()
            .expect("session state")
            .active
            .remove(&session);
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
