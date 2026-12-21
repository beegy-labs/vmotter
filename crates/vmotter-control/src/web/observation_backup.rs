use axum::{Json, http::header, response::IntoResponse};
use serde::{Deserialize, Serialize};
use std::{fs::File, io::Read};

const REPORT_DIRECTORY: &str = "/etc/vmotter/backup-status";

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum ResultStatus {
    Ok,
    Failed,
}

#[derive(Deserialize, Serialize)]
struct Backup {
    status: ResultStatus,
    last_completed_at: Option<String>,
    capture_started_at: Option<String>,
    failed_at: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Restore {
    status: ResultStatus,
    tested_at: String,
    recovery_point_at: Option<String>,
    elapsed_seconds: Option<u64>,
}

#[derive(Default, Serialize)]
pub(super) struct Status {
    clickhouse: Option<Backup>,
    postgres: Option<Backup>,
    restore: Option<Restore>,
}

fn read_report<T: serde::de::DeserializeOwned>(name: &str) -> Option<T> {
    let file = File::open(format!("{REPORT_DIRECTORY}/{name}.json")).ok()?;
    let mut body = Vec::new();
    file.take(4097).read_to_end(&mut body).ok()?;
    if body.len() > 4096 {
        return None;
    }
    serde_json::from_slice(&body).ok()
}

pub(super) async fn status() -> impl IntoResponse {
    let report = tokio::task::spawn_blocking(|| Status {
        clickhouse: read_report("clickhouse"),
        postgres: read_report("postgres"),
        restore: read_report("restore"),
    })
    .await
    .unwrap_or_default();
    ([(header::CACHE_CONTROL, "no-store")], Json(report))
}
