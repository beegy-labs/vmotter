//! Bounded ClickHouse access for version 1 metric samples.

use anyhow::{Context, Result, ensure};
use reqwest::{Client, Response, Url};
use serde::{Deserialize, Serialize};
use std::{net::IpAddr, time::Duration};
use tokio::sync::{Semaphore, SemaphorePermit};
use uuid::Uuid;
use vmotter_observation::{
    Accepted, Ingest, Kind, Sample,
    history::Window,
    policy::{Denied, Snapshot},
};

const INSERT: &str = "INSERT INTO observation_metrics_v1 FORMAT JSONEachRow\n";
const RANGE: &str = include_str!("../sql/metrics_range_v1.sql");
const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectionSettings {
    pub endpoint: String,
    pub database: String,
    pub username: String,
    pub password_file: std::path::PathBuf,
}

struct Connection {
    client: Client,
    origin: Url,
    username: String,
    password: String,
    database: String,
    permits: Semaphore,
    waiting: Semaphore,
}

impl Connection {
    fn new(settings: ConnectionSettings, limit: usize) -> Result<Self> {
        let origin = Url::parse(&settings.endpoint).context("invalid ClickHouse origin")?;
        let local = origin
            .host_str()
            .and_then(|host| host.trim_matches(['[', ']']).parse::<IpAddr>().ok())
            .is_some_and(|ip| ip.is_loopback());
        ensure!(
            origin.scheme() == "https" || (origin.scheme() == "http" && local),
            "ClickHouse requires HTTPS or loopback HTTP"
        );
        ensure!(
            origin.path() == "/"
                && origin.query().is_none()
                && origin.fragment().is_none()
                && origin.username().is_empty()
                && origin.password().is_none(),
            "ClickHouse endpoint must be an origin without credentials"
        );
        ensure!(
            !settings.username.is_empty()
                && !settings.database.is_empty()
                && settings.password_file.is_absolute(),
            "invalid ClickHouse account settings"
        );
        let password = std::fs::read_to_string(settings.password_file)
            .context("read ClickHouse password file")?
            .trim_end_matches(['\r', '\n'])
            .to_owned();
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .pool_max_idle_per_host(limit)
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(5))
            .build()
            .context("build ClickHouse client")?;
        Ok(Self {
            client,
            origin,
            username: settings.username,
            password,
            database: settings.database,
            permits: Semaphore::new(limit),
            waiting: Semaphore::new(limit * 8),
        })
    }

    async fn acquire(&self) -> Result<SemaphorePermit<'_>, StorageError> {
        if let Ok(permit) = self.permits.try_acquire() {
            return Ok(permit);
        }
        let _waiting = self.waiting.try_acquire().map_err(|_| StorageError::Busy)?;
        tokio::time::timeout(Duration::from_millis(100), self.permits.acquire())
            .await
            .map_err(|_| StorageError::Busy)?
            .map_err(|_| StorageError::Unavailable)
    }

    async fn post(
        &self,
        parameters: &[(&str, String)],
        body: Vec<u8>,
    ) -> Result<Response, StorageError> {
        let mut url = self.origin.clone();
        url.query_pairs_mut()
            .append_pair("database", &self.database)
            .extend_pairs(parameters);
        let response = self
            .client
            .post(url)
            .basic_auth(&self.username, Some(&self.password))
            .body(body)
            .send()
            .await
            .map_err(|_| StorageError::Unavailable)?;
        if !response.status().is_success() {
            return Err(StorageError::Unavailable);
        }
        Ok(response)
    }
}

pub struct JournalSelection {
    pub kind: vmotter_observation::journal::Kind,
    pub project: Option<Uuid>,
    pub resource: Option<Uuid>,
    pub before: i64,
    pub from: i64,
    pub to: i64,
}

pub struct MetricsStore {
    reader: Connection,
    writer: Connection,
}

#[derive(Debug)]
pub enum StorageError {
    Invalid,
    Policy(Denied),
    Busy,
    Unavailable,
}

#[derive(Serialize)]
struct StoredSample<'a> {
    installation_id: Uuid,
    project_id: Uuid,
    resource_id: Uuid,
    generation: u64,
    kind: Kind,
    source_id: &'a str,
    received_at_ms: u64,
    #[serde(flatten)]
    sample: &'a Sample,
}

/// Resource mapping and project authorization are performed by the caller
/// before constructing this scope from the active policy.
pub struct MetricSeries {
    pub installation_id: Uuid,
    pub project_id: Uuid,
    pub resource_id: Uuid,
    pub generation: u64,
}

#[derive(Deserialize)]
pub struct RangeRow {
    #[serde(deserialize_with = "decimal_u64")]
    pub generation: u64,
    #[serde(deserialize_with = "decimal_u64")]
    pub first_received_at_ms: u64,
    #[serde(flatten)]
    pub sample: SqlSample,
}

impl RangeRow {
    pub fn into_sample(self) -> (u64, Sample) {
        (
            self.generation,
            Sample {
                sampled_at_ms: self.sample.sampled_at_ms,
                event_id: self.sample.event_id,
                counters: self.sample.counters,
            },
        )
    }
}

#[derive(Deserialize)]
pub struct SqlSample {
    #[serde(deserialize_with = "decimal_u64")]
    pub sampled_at_ms: u64,
    pub event_id: Uuid,
    #[serde(flatten)]
    pub counters: vmotter_observation::Counters,
}

fn decimal_u64<'de, D: serde::Deserializer<'de>>(value: D) -> Result<u64, D::Error> {
    vmotter_observation::Counter::deserialize(value).map(|counter| counter.0)
}

impl MetricsStore {
    pub fn new(reader: ConnectionSettings, writer: ConnectionSettings) -> Result<Self> {
        ensure!(
            reader.username != writer.username,
            "use distinct ClickHouse read and write accounts"
        );
        ensure!(
            reader.database == writer.database,
            "use the same observation database"
        );
        Ok(Self {
            reader: Connection::new(reader, 8)?,
            writer: Connection::new(writer, 4)?,
        })
    }

    pub async fn insert(
        &self,
        request: &Ingest,
        policy: &Snapshot,
        peer_certificate: &[u8; 32],
        now_ms: u64,
    ) -> Result<Accepted, StorageError> {
        request
            .validate(now_ms)
            .map_err(|_| StorageError::Invalid)?;
        let mut authorized = Vec::with_capacity(request.batches.len());
        for batch in &request.batches {
            let project = policy
                .authorize_batch(batch, peer_certificate, now_ms)
                .map_err(StorageError::Policy)?;
            authorized.push((batch, project.unwrap_or_default()));
        }
        let _permit = self.writer.acquire().await?;
        let mut body = INSERT.as_bytes().to_vec();
        for (batch, project_id) in authorized {
            for sample in &batch.records {
                serde_json::to_writer(
                    &mut body,
                    &StoredSample {
                        installation_id: policy.installation_id,
                        project_id,
                        resource_id: batch.resource_id,
                        generation: batch.generation,
                        kind: batch.kind,
                        source_id: &batch.source_id,
                        received_at_ms: now_ms,
                        sample,
                    },
                )
                .map_err(|_| StorageError::Invalid)?;
                body.push(b'\n');
            }
        }
        let mut response = self
            .writer
            .post(
                &[
                    ("async_insert", "0".into()),
                    ("wait_end_of_query", "1".into()),
                ],
                body,
            )
            .await?;
        // A successful synchronous INSERT has an empty response. Hold the
        // permit until ClickHouse finishes and reject exception bodies.
        if response
            .chunk()
            .await
            .map_err(|_| StorageError::Unavailable)?
            .is_some()
        {
            return Err(StorageError::Unavailable);
        }
        Ok(Accepted {
            accepted: request.batches.iter().map(|batch| batch.batch_id).collect(),
        })
    }

    pub async fn ready(&self, write: bool) -> bool {
        let (connection, permission) = if write {
            (&self.writer, "INSERT")
        } else {
            (&self.reader, "SELECT")
        };
        let Ok(_permit) = connection.permits.try_acquire() else {
            return false;
        };
        let sql = format!("CHECK GRANT {permission} ON observation_metrics_v1");
        let Ok(mut response) = connection.post(&[], sql.into_bytes()).await else {
            return false;
        };
        if !matches!(response.chunk().await, Ok(Some(bytes)) if bytes.as_ref() == b"1\n") {
            return false;
        }
        let Ok(mut response) = connection
            .post(&[], b"EXISTS TABLE observation_metrics_v1".to_vec())
            .await
        else {
            return false;
        };
        matches!(response.chunk().await, Ok(Some(bytes)) if bytes.as_ref() == b"1\n")
    }

    pub async fn journal_cursor(&self, installation: Uuid) -> Result<i64, StorageError> {
        let _permit = self.reader.acquire().await?;
        let body = b"SELECT max(id) FROM observation_journal_v1 WHERE installation_id={installation:UUID} FORMAT TabSeparated";
        let output = self
            .reader
            .post(
                &[("param_installation", installation.to_string())],
                body.to_vec(),
            )
            .await?
            .text()
            .await
            .map_err(|_| StorageError::Unavailable)?;
        output.trim().parse().map_err(|_| StorageError::Unavailable)
    }

    pub async fn insert_journal(
        &self,
        installation: Uuid,
        entries: &[vmotter_observation::journal::Entry],
    ) -> Result<(), StorageError> {
        #[derive(Serialize)]
        struct Row<'a> {
            installation_id: Uuid,
            #[serde(flatten)]
            entry: &'a vmotter_observation::journal::Entry,
        }
        let _permit = self.writer.acquire().await?;
        let mut body = b"INSERT INTO observation_journal_v1 FORMAT JSONEachRow\n".to_vec();
        for entry in entries {
            serde_json::to_writer(
                &mut body,
                &Row {
                    installation_id: installation,
                    entry,
                },
            )
            .map_err(|_| StorageError::Invalid)?;
            body.push(b'\n');
        }
        let mut response = self
            .writer
            .post(&[("async_insert", "0".into())], body)
            .await?;
        if response
            .chunk()
            .await
            .map_err(|_| StorageError::Unavailable)?
            .is_some()
        {
            return Err(StorageError::Unavailable);
        }
        Ok(())
    }

    pub async fn read_journal(
        &self,
        installation: Uuid,
        selection: &JournalSelection,
    ) -> Result<Vec<vmotter_observation::journal::Entry>, StorageError> {
        let _permit = self.reader.acquire().await?;
        let sql = b"SELECT
              id,
              tupleElement(any(record),1) AS kind,
              tupleElement(any(record),2) AS project_id,
              tupleElement(any(record),3) AS resource_id,
              tupleElement(any(record),4) AS action,
              tupleElement(any(record),5) AS occurred_at_ms,
              tupleElement(any(record),6) AS data
            FROM (
              SELECT id,tuple(kind,project_id,resource_id,action,occurred_at_ms,data) AS record
              FROM observation_journal_v1 WHERE installation_id={installation:UUID}
                AND kind={kind:String} AND (kind='audit' OR project_id={project:UUID})
                AND ({resource:UUID}=toUUID('00000000-0000-0000-0000-000000000000') OR resource_id={resource:UUID})
                AND id<{before:Int64} AND occurred_at_ms>={from:Int64} AND occurred_at_ms<{to:Int64}
            ) GROUP BY id HAVING uniqExact(record)=1 ORDER BY id DESC LIMIT 101
            SETTINGS max_execution_time=2,max_rows_to_read=1000000,output_format_json_quote_64bit_integers=0
            FORMAT JSONEachRow";
        let mut response = self
            .reader
            .post(
                &[
                    ("param_installation", installation.to_string()),
                    ("param_kind", selection.kind.as_str().to_string()),
                    (
                        "param_project",
                        selection.project.unwrap_or_default().to_string(),
                    ),
                    (
                        "param_resource",
                        selection.resource.unwrap_or_default().to_string(),
                    ),
                    ("param_before", selection.before.to_string()),
                    ("param_from", selection.from.to_string()),
                    ("param_to", selection.to.to_string()),
                ],
                sql.to_vec(),
            )
            .await?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| StorageError::Unavailable)?
        {
            if chunk.len() > 256 * 1024 - bytes.len() {
                return Err(StorageError::Unavailable);
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::Deserializer::from_slice(&bytes)
            .into_iter()
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| StorageError::Unavailable)
    }

    pub async fn traffic_windows(
        &self,
        installation: Uuid,
        selection: &JournalSelection,
    ) -> Result<Vec<serde_json::Value>, StorageError> {
        let _permit = self.reader.acquire().await?;
        let sql = b"SELECT intDiv(minute,1000) AS window_start,
               sum(toUInt64OrZero(JSONExtractString(assumeNotNull(payload),'requests'))) AS requests,
               sum(toUInt64OrZero(JSONExtractString(assumeNotNull(payload),'errors_5xx'))) AS errors_5xx,
               sum(toUInt64OrZero(JSONExtractString(assumeNotNull(payload),'received_bytes'))) AS received_bytes,
               sum(toUInt64OrZero(JSONExtractString(assumeNotNull(payload),'sent_bytes'))) AS sent_bytes
            FROM (
                SELECT id, min(occurred_at_ms) AS minute, any(data) AS payload
                FROM observation_journal_v1 WHERE installation_id={installation:UUID}
                    AND kind='traffic' AND project_id={project:UUID} AND resource_id={resource:UUID}
                    AND occurred_at_ms>={from:Int64} AND occurred_at_ms<{to:Int64}
                GROUP BY id HAVING uniqExact(tuple(occurred_at_ms,data))=1
            ) GROUP BY minute ORDER BY window_start
            SETTINGS max_execution_time=2,max_rows_to_read=1000000
            FORMAT JSONEachRow";
        let mut response = self
            .reader
            .post(
                &[
                    ("param_installation", installation.to_string()),
                    (
                        "param_project",
                        selection.project.unwrap_or_default().to_string(),
                    ),
                    (
                        "param_resource",
                        selection.resource.unwrap_or_default().to_string(),
                    ),
                    ("param_from", selection.from.to_string()),
                    ("param_to", selection.to.to_string()),
                ],
                sql.to_vec(),
            )
            .await?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| StorageError::Unavailable)?
        {
            if chunk.len() > 512 * 1024 - bytes.len() {
                return Err(StorageError::Unavailable);
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::Deserializer::from_slice(&bytes)
            .into_iter()
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| StorageError::Unavailable)
    }

    pub async fn range(
        &self,
        series: &MetricSeries,
        from_ms: u64,
        to_ms: u64,
    ) -> Result<Vec<RangeRow>, StorageError> {
        self.range_generations(series, &[series.generation], from_ms, to_ms)
            .await
    }

    pub async fn range_generations(
        &self,
        series: &MetricSeries,
        generations: &[u64],
        from_ms: u64,
        to_ms: u64,
    ) -> Result<Vec<RangeRow>, StorageError> {
        if generations.is_empty() || generations.len() > 4096 {
            return Err(StorageError::Invalid);
        }
        let generations = serde_json::to_string(generations).map_err(|_| StorageError::Invalid)?;
        if Window::new(from_ms, to_ms, 5000, 5000).is_none() {
            return Err(StorageError::Invalid);
        }
        let _permit = self.reader.acquire().await?;
        let mut response = self
            .reader
            .post(
                &[
                    ("param_installation_id", series.installation_id.to_string()),
                    ("param_project_id", series.project_id.to_string()),
                    ("param_resource_id", series.resource_id.to_string()),
                    ("param_generations", generations),
                    ("param_from_ms", from_ms.to_string()),
                    ("param_to_ms", to_ms.to_string()),
                ],
                RANGE.as_bytes().to_vec(),
            )
            .await?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| StorageError::Unavailable)?
        {
            if chunk.len() > MAX_RESPONSE_BYTES - bytes.len() {
                return Err(StorageError::Unavailable);
            }
            bytes.extend_from_slice(&chunk);
        }
        bytes
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_slice(line).map_err(|_| StorageError::Unavailable))
            .collect()
    }
}
