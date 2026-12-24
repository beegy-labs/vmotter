use anyhow::{Context, Result, ensure};
use axum::{Json, Router, http::StatusCode, routing::get};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use std::{env, fs, net::SocketAddr};
use tokio::net::TcpListener;
use vmotter_monitor::storage::{ConnectionSettings, MetricsStore};
mod api;
mod journal;
mod installation_history;
mod logs;
mod sync;
mod traffic;
use vmotter_observation::tls;

use vmotter_observation::{MAX_BODY_BYTES, MAX_RECORDS, VERSION};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    management_listen: SocketAddr,
    query_listen: SocketAddr,
    runtime: Option<RuntimeSettings>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuntimeSettings {
    management_tls: tls::TlsSettings,
    master: sync::MasterSettings,
    reader: ConnectionSettings,
    writer: ConnectionSettings,
    legacy_reader: Option<ConnectionSettings>,
    #[serde(default)]
    journal: bool,
    #[serde(default)]
    logs: bool,
}

impl Settings {
    fn validate(&self) -> Result<()> {
        for addr in [self.management_listen, self.query_listen] {
            ensure!(addr.port() != 0, "listeners require nonzero ports");
        }
        ensure!(
            self.query_listen.ip().is_loopback(),
            "query listener requires a loopback proxy"
        );
        ensure!(
            self.runtime.is_some() || self.management_listen.ip().is_loopback(),
            "management listener requires TLS or a loopback health-only address"
        );
        ensure!(
            self.management_listen != self.query_listen,
            "management and query require distinct listeners"
        );
        Ok(())
    }
}

async fn live() -> Json<serde_json::Value> {
    Json(json!({
        "status": "live",
        "version": VERSION,
        "max_body_bytes": MAX_BODY_BYTES,
        "max_records": MAX_RECORDS
    }))
}

async fn unready() -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"status": "unready"})),
    )
}

fn management_router() -> Router {
    Router::new()
        .route("/livez", get(live))
        .route("/readyz", get(unready))
        .route("/readyz/write", get(unready))
}

fn query_router() -> Router {
    Router::new()
        .route("/livez", get(live))
        .route("/readyz", get(unready))
        .route("/readyz/read", get(unready))
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = env::args_os().skip(1);
    let path = args
        .next()
        .context("usage: vmotter-monitor <settings.json>")?;
    ensure!(
        args.next().is_none(),
        "usage: vmotter-monitor <settings.json>"
    );
    let contents = fs::read(path).context("read Monitor settings")?;
    let settings: Settings = serde_json::from_slice(&contents).context("parse Monitor settings")?;
    settings.validate()?;
    let management = TcpListener::bind(settings.management_listen)
        .await
        .context("bind management")?;
    let query = TcpListener::bind(settings.query_listen)
        .await
        .context("bind query")?;
    if let Some(runtime) = settings.runtime {
        let acceptor = tls::acceptor(runtime.management_tls)?;
        let runtime = Arc::new(api::Runtime {
            history: api::HistoryCache::default(),
            journal: runtime.journal,
            logs: runtime.logs,
            store: MetricsStore::new(runtime.reader, runtime.writer)?
                .with_legacy_reader(runtime.legacy_reader)?,
            policy: sync::PolicySync::new(runtime.master)?,
        });
        if runtime.journal {
            tokio::spawn(journal::replicate(runtime.clone()));
        }
        let sync = runtime.clone();
        tokio::spawn(async move { sync.policy.run().await });
        tokio::try_join!(
            tls::serve(management, api::management(runtime.clone()), acceptor),
            axum::serve(query, api::query(runtime)).into_future(),
        )?;
        return Ok(());
    }
    tokio::try_join!(
        axum::serve(management, management_router()).into_future(),
        axum::serve(query, query_router()).into_future(),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    #[tokio::test]
    async fn health_and_listener_roles_are_independent() {
        for (router, uri, expected) in [
            (query_router(), "/livez", StatusCode::OK),
            (
                query_router(),
                "/readyz/read",
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            (query_router(), "/readyz/write", StatusCode::NOT_FOUND),
            (
                management_router(),
                "/readyz/write",
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            (management_router(), "/readyz/read", StatusCode::NOT_FOUND),
        ] {
            let response = router
                .oneshot(Request::get(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), expected);
        }
    }

    #[test]
    fn listener_config_fails_closed() {
        assert!(serde_json::from_str::<Settings>("{}").is_err());
        for (query, valid) in [
            ("127.0.0.1:2020", true),
            ("127.0.0.1:2010", false),
            ("0.0.0.0:2020", false),
        ] {
            let settings = Settings {
                management_listen: "127.0.0.1:2010".parse().unwrap(),
                query_listen: query.parse().unwrap(),
                runtime: None,
            };
            assert_eq!(settings.validate().is_ok(), valid);
        }
    }
}
