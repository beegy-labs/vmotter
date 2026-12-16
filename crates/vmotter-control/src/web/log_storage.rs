use crate::clock::epoch_seconds_or_zero;
use super::{
    App,
    observation_store::{self, Collection},
};
use axum::{Json, extract::State};
use serde_json::{Value, json};
use std::{
    sync::RwLock,
    time::Duration,
};

const INTERVAL: Duration = Duration::from_secs(60);

// The parts join identifies disks that hold the OTLP logs table. Disk capacity
// is shared with other data on each disk and must not be interpreted as a quota.
const DISKS: &[u8] = b"
    SELECT d.name, d.total_space AS total_bytes, d.free_space AS free_bytes,
           p.log_bytes AS log_bytes
    FROM system.disks AS d INNER JOIN (
        SELECT disk_name, sum(bytes_on_disk) AS log_bytes
        FROM system.parts WHERE active AND database = 'vmotter_otel' AND table = 'otel_logs'
        GROUP BY disk_name
    ) AS p ON d.name = p.disk_name
    ORDER BY d.name
    LIMIT 128 FORMAT JSONEachRow";

// NewPart tracks stored writes at this replica. Merges and mutations are not
// counted as ingestion. The period is processing time, independent of log TTL.
const INTAKE: &[u8] = b"
    SELECT sumIf(rows, error = 0) AS rows, sumIf(size_in_bytes, error = 0) AS bytes
    FROM system.part_log
    WHERE database = 'vmotter_otel' AND table = 'otel_logs' AND event_type = 'NewPart'
        AND event_date >= today() - 1 AND event_time >= now() - INTERVAL 5 MINUTE
    HAVING count() > 0 FORMAT JSONEachRow";

#[derive(Default)]
pub(super) struct Storage(RwLock<Snapshot>);

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Snapshot {
    disks: Reading,
    intake: Reading,
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Reading {
    data: Option<Value>,
    observed_at: Option<u64>,
    failed_at: Option<u64>,
}

impl Reading {
    fn update(&mut self, data: anyhow::Result<Option<Value>>) {
        match data {
            Ok(data) => {
                *self = Self {
                    data,
                    observed_at: Some(epoch_seconds_or_zero()),
                    failed_at: None,
                }
            }
            Err(error) => {
                eprintln!("VMOtter log storage measurement: {error:#}");
                self.failed_at = Some(epoch_seconds_or_zero());
            }
        }
    }

    fn response(&self) -> Value {
        json!({
            "data": self.data,
            "observed_at": self.observed_at,
            "failed_at": self.failed_at,
            "stale": self.observed_at.is_some_and(|at| epoch_seconds_or_zero().saturating_sub(at) >= INTERVAL.as_secs() * 2),
        })
    }
}

#[derive(serde::Deserialize)]
struct Disk {
    name: String,
    total_bytes: Count,
    free_bytes: Count,
    log_bytes: Count,
}

#[derive(serde::Deserialize)]
struct Intake {
    rows: Count,
    bytes: Count,
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum Count {
    Number(u64),
    Text(String),
}

impl Count {
    fn value(self) -> anyhow::Result<u64> {
        Ok(match self {
            Self::Number(value) => value,
            Self::Text(text) => text.parse()?,
        })
    }
}

fn rows<T: serde::de::DeserializeOwned>(
    data: &[u8],
) -> impl Iterator<Item = serde_json::Result<T>> {
    data.split(|byte| *byte == b'\n')
        .filter(|line| !line.iter().all(u8::is_ascii_whitespace))
        .map(serde_json::from_slice::<T>)
}

fn disk_data(data: Vec<u8>) -> anyhow::Result<Option<Value>> {
    let disks = rows::<Disk>(&data)
        .map(|disk| -> anyhow::Result<_> {
            let disk = disk?;
            Ok(json!({
                "name": disk.name, "total_bytes": disk.total_bytes.value()?,
                "free_bytes": disk.free_bytes.value()?, "log_bytes": disk.log_bytes.value()?,
            }))
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    Ok((!disks.is_empty()).then(|| json!(disks)))
}

fn intake_data(data: Vec<u8>) -> anyhow::Result<Option<Value>> {
    let Some(sample) = rows::<Intake>(&data).next().transpose()? else {
        return Ok(None);
    };
    Ok(Some(json!({
        "rows": sample.rows.value()?, "bytes": sample.bytes.value()?, "window_seconds": 300,
    })))
}

pub(super) async fn collect(app: App) {
    let Some(endpoint) = &app.config.log_storage else {
        return;
    };
    let mut interval = observation_store::poll_interval(app.config.shared_observations, INTERVAL);
    loop {
        interval.tick().await;
        let lease =
            match Collection::begin(app.config.shared_observations, "storage", "logs", INTERVAL)
                .await
            {
                Ok(Collection::Skip) => continue,
                Ok(lease) => lease,
                Err(error) => {
                    eprintln!("VMOtter log storage observation lock: {error:#}");
                    continue;
                }
            };
        let (disks, intake) = tokio::join!(endpoint.query(DISKS), endpoint.query(INTAKE));
        let disks = disks.and_then(disk_data);
        let intake = intake.and_then(intake_data);
        if let Collection::Shared(lease) = lease {
            if let Err(error) = lease
                .finish(move |client, kind, source| {
                    let mut snapshot = match client.query_opt(
                    "SELECT sample FROM vmotter.observation_snapshots WHERE kind=$1 AND source=$2",
                    &[&kind,&source],
                )?.and_then(|row| row.get::<_,Option<Value>>(0)) {
                    Some(previous) => serde_json::from_value::<Snapshot>(previous)?,
                    None => Snapshot::default(),
                };
                    snapshot.disks.update(disks);
                    snapshot.intake.update(intake);
                    observation_store::record(
                        client,
                        kind,
                        source,
                        Some(serde_json::to_value(snapshot)?),
                    )
                })
                .await
            {
                eprintln!("VMOtter shared log storage observation: {error:#}");
            }
            continue;
        }
        let mut snapshot = app
            .log_storage
            .0
            .write()
            .expect("write log storage snapshot");
        snapshot.disks.update(disks);
        snapshot.intake.update(intake);
    }
}

pub(super) fn hydrate(app: &App, sample: Option<Value>) {
    if let Some(sample) = sample {
        match serde_json::from_value(sample) {
            Ok(snapshot) => {
                *app.log_storage
                    .0
                    .write()
                    .expect("write shared log storage snapshot") = snapshot
            }
            Err(error) => eprintln!("VMOtter shared log storage snapshot: {error:#}"),
        }
    }
}

pub(super) async fn status(State(app): State<App>) -> Json<Value> {
    let snapshot = app.log_storage.0.read().expect("read log storage snapshot");
    Json(json!({
        "configured": app.config.log_storage.is_some(),
        "disks": snapshot.disks.response(),
        "intake": snapshot.intake.response(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_measurements_are_distinct_from_zero_and_last_success_survives_a_failure() {
        assert!(disk_data(Vec::new()).unwrap().is_none());
        assert!(intake_data(Vec::new()).unwrap().is_none());
        let sample = intake_data(br#"{"rows":"5","bytes":0}"#.to_vec()).unwrap();
        let mut reading = Reading::default();
        reading.update(Ok(sample));
        reading.update(Err(anyhow::anyhow!("request failed")));
        let response = reading.response();
        assert_eq!(response["data"]["rows"], 5);
        assert_eq!(response["data"]["bytes"], 0);
        assert!(response["failed_at"].is_u64());
    }
}
