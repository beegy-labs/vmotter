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
const RANGE: &str = include_str!(concat!(env!("OUT_DIR"), "/metrics_range_v1.sql"));
const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
const METRICS_FLUSH_INTERVAL_MS: u64 = 400;
const WRITE_CONNECTIONS: usize = 12;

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
        tokio::time::timeout(Duration::from_millis(250), self.permits.acquire())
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

pub struct LogSelection {
    pub raw: bool,
    pub from: u64,
    pub to: u64,
    pub before: (u64, Uuid),
}

pub struct JournalSelection {
    pub kind: vmotter_observation::journal::Kind,
    pub project: Option<Uuid>,
    pub resource: Option<Uuid>,
    pub before: i64,
    pub from: i64,
    pub to: i64,
}

pub struct FleetEventSelection<'a> {
    pub region: &'a str,
    pub host: Uuid,
    pub search: &'a str,
    pub anchor: i64,
    pub event: i64,
    pub offset: i64,
    pub recent: bool,
}

pub struct MetricsStore {
    legacy_reader: Option<Connection>,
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
#[derive(Clone, Copy, Eq, Hash, PartialEq)]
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
            legacy_reader: None,
            reader: Connection::new(reader, 8)?,
            writer: Connection::new(writer, WRITE_CONNECTIONS)?,
        })
    }

    pub fn with_legacy_reader(mut self, legacy: Option<ConnectionSettings>) -> Result<Self> {
        if let Some(legacy) = legacy {
            ensure!(
                legacy.username != self.writer.username,
                "use a separate legacy read account"
            );
            self.legacy_reader = Some(Connection::new(legacy, 4)?);
        }
        Ok(self)
    }

    pub async fn legacy_range(
        &self,
        project: &str,
        resource: Uuid,
        from: u64,
        to: u64,
    ) -> Result<Vec<Sample>, StorageError> {
        let Some(reader) = self.legacy_reader.as_ref() else {
            return Ok(Vec::new());
        };
        if Window::new(from, to, 5000, 5000).is_none() {
            return Err(StorageError::Invalid);
        }
        let _permit = reader.acquire().await?;
        let sql = b"SELECT sampled_at_ms,
            toString(cpu_time_ns) AS cpu, vcpus,
            toString(network_rx_bytes) AS rx, toString(network_tx_bytes) AS tx,
            toString(disk_read_bytes) AS reads, toString(disk_write_bytes) AS writes,
            toString(disk_read_requests) AS read_iops, toString(disk_write_requests) AS write_iops
            FROM instance_samples FINAL
            WHERE project_id={project:String} AND vm_id={resource:UUID}
                AND sampled_at_ms>={from:UInt64} AND sampled_at_ms<{to:UInt64}
            ORDER BY sampled_at_ms
            SETTINGS max_execution_time=2,max_rows_to_read=1000000,max_result_rows=86402,output_format_json_quote_64bit_integers=1
            FORMAT JSONEachRow";
        let mut response = reader
            .post(
                &[
                    ("param_project", project.to_owned()),
                    ("param_resource", resource.to_string()),
                    ("param_from", from.to_string()),
                    ("param_to", to.to_string()),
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
            if chunk.len() > MAX_RESPONSE_BYTES - bytes.len() {
                return Err(StorageError::Unavailable);
            }
            bytes.extend_from_slice(&chunk);
        }
        #[derive(Deserialize)]
        struct Legacy {
            #[serde(deserialize_with = "decimal_u64")]
            sampled_at_ms: u64,
            vcpus: Option<u32>,
            cpu: Option<vmotter_observation::Counter>,
            rx: Option<vmotter_observation::Counter>,
            tx: Option<vmotter_observation::Counter>,
            reads: Option<vmotter_observation::Counter>,
            writes: Option<vmotter_observation::Counter>,
            read_iops: Option<vmotter_observation::Counter>,
            write_iops: Option<vmotter_observation::Counter>,
        }
        serde_json::Deserializer::from_slice(&bytes)
            .into_iter::<Legacy>()
            .map(|row| {
                row.map(|row| Sample {
                    event_id: Uuid::nil(),
                    sampled_at_ms: row.sampled_at_ms,
                    counters: vmotter_observation::Counters {
                        cpu_time_ns: row.cpu,
                        vcpus: row.vcpus,
                        network_rx_bytes: row.rx,
                        network_tx_bytes: row.tx,
                        disk_read_bytes: row.reads,
                        disk_write_bytes: row.writes,
                        disk_read_requests: row.read_iops,
                        disk_write_requests: row.write_iops,
                        ..Default::default()
                    },
                })
                .map_err(|_| StorageError::Unavailable)
            })
            .collect()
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
                    ("async_insert", "1".into()),
                    ("wait_for_async_insert", "1".into()),
                    ("async_insert_use_adaptive_busy_timeout", "0".into()),
                    (
                        "async_insert_busy_timeout_ms",
                        METRICS_FLUSH_INTERVAL_MS.to_string(),
                    ),
                    ("wait_end_of_query", "1".into()),
                ],
                body,
            )
            .await?;
        // ClickHouse can coalesce small Node batches, but each request waits for
        // its flush before we acknowledge any events. Reject exception bodies.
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

    pub async fn insert_logs(
        &self,
        series: &MetricSeries,
        entries: &[vmotter_observation::logs::SerialRecord],
    ) -> Result<(), StorageError> {
        #[derive(Serialize)]
        struct Row<'a> {
            installation_id: Uuid,
            project_id: Uuid,
            resource_id: Uuid,
            generation: u64,
            #[serde(flatten)]
            entry: &'a vmotter_observation::logs::SerialRecord,
        }
        let _permit = self.writer.acquire().await?;
        let mut body = b"INSERT INTO observation_serial_logs_v1 FORMAT JSONEachRow\n".to_vec();
        for entry in entries {
            serde_json::to_writer(
                &mut body,
                &Row {
                    installation_id: series.installation_id,
                    project_id: series.project_id,
                    resource_id: series.resource_id,
                    generation: series.generation,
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

    pub async fn read_logs(
        &self,
        series: &MetricSeries,
        selection: LogSelection,
    ) -> Result<Vec<vmotter_observation::logs::SerialRecord>, StorageError> {
        let _permit = self.reader.acquire().await?;
        let sql = b"SELECT event_id,min(observed_at_ms) AS event_time,any(code) AS log_code,
                if({raw:UInt8}=1,any(text),NULL) AS line
            FROM observation_serial_logs_v1 WHERE installation_id={installation:UUID}
                AND project_id={project:UUID} AND resource_id={resource:UUID} AND generation={generation:UInt64}
                AND observed_at_ms>={from:UInt64} AND observed_at_ms<{to:UInt64}
                AND (observed_at_ms,event_id)<({time:UInt64},{before:UUID})
            GROUP BY event_id HAVING uniqExact(tuple(observed_at_ms,code,text))=1
            ORDER BY event_time DESC,event_id DESC LIMIT 101
            SETTINGS max_execution_time=2,max_rows_to_read=1000000,output_format_json_quote_64bit_integers=0
            FORMAT JSONEachRow";
        let mut response = self
            .reader
            .post(
                &[
                    ("param_installation", series.installation_id.to_string()),
                    ("param_project", series.project_id.to_string()),
                    ("param_resource", series.resource_id.to_string()),
                    ("param_generation", series.generation.to_string()),
                    ("param_from", selection.from.to_string()),
                    ("param_to", selection.to.to_string()),
                    ("param_time", selection.before.0.to_string()),
                    ("param_before", selection.before.1.to_string()),
                    ("param_raw", u8::from(selection.raw).to_string()),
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
            if chunk.len() > 128 * 1024 - bytes.len() {
                return Err(StorageError::Unavailable);
            }
            bytes.extend_from_slice(&chunk);
        }
        #[derive(Deserialize)]
        struct StoredLog {
            event_id: Uuid,
            event_time: u64,
            log_code: vmotter_observation::logs::Code,
            line: Option<String>,
        }
        serde_json::Deserializer::from_slice(&bytes)
            .into_iter::<StoredLog>()
            .map(|item| {
                item.map(|item| vmotter_observation::logs::SerialRecord {
                    event_id: item.event_id,
                    observed_at_ms: item.event_time,
                    code: item.log_code,
                    text: item.line,
                })
                .map_err(|_| StorageError::Unavailable)
            })
            .collect()
    }

    pub async fn journal_cursor(&self, installation: Uuid) -> Result<i64, StorageError> {
        let _permit = self.reader.acquire().await?;
        let body = b"SELECT max(checkpoint) FROM observation_journal_checkpoint_v1 WHERE installation_id={installation:UUID} FORMAT TabSeparated";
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

    pub async fn save_journal_cursor(
        &self,
        installation: Uuid,
        checkpoint: i64,
    ) -> Result<(), StorageError> {
        let _permit = self.writer.acquire().await?;
        let mut body =
            b"INSERT INTO observation_journal_checkpoint_v1 FORMAT JSONEachRow\n".to_vec();
        serde_json::to_writer(
            &mut body,
            &serde_json::json!({
                "installation_id":installation,"checkpoint":checkpoint,
            }),
        )
        .map_err(|_| StorageError::Invalid)?;
        body.push(b'\n');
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
                AND action!='fleet_host_event' AND id<{before:Int64} AND occurred_at_ms>={from:Int64} AND occurred_at_ms<{to:Int64}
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

    pub async fn fleet_events(
        &self,
        installation: Uuid,
        selection: &FleetEventSelection<'_>,
    ) -> Result<serde_json::Value, StorageError> {
        let _permit = self.reader.acquire().await?;
        let sql = b"WITH source AS (
                SELECT assumeNotNull(any(data)) AS payload, JSONExtractInt(payload,'id') AS event_id,
                    JSONExtractString(payload,'region_id') AS region_id
                FROM observation_journal_v1
                WHERE installation_id={installation:UUID} AND kind='audit' AND action='fleet_host_event'
                    AND data IS NOT NULL
                    AND ({host:UUID}=toUUID('00000000-0000-0000-0000-000000000000') OR resource_id={host:UUID})
                GROUP BY id HAVING uniqExact(data)=1 AND event_id>0
            ), matched AS (
                SELECT * FROM source WHERE
                    ({anchor:Int64}=0 OR event_id<={anchor:Int64})
                    AND ({event:Int64}=0 OR event_id={event:Int64})
                    AND ({region:String}='' OR if(region_id='', 'unassigned', region_id)={region:String})
                    AND ({search:String}='' OR positionCaseInsensitiveUTF8(concat(
                      JSONExtractString(payload,'actor'),' ',JSONExtractString(payload,'source'),' ',
                      JSONExtractString(payload,'action'),' ',JSONExtractString(payload,'worker_name'),' ',
                      JSONExtractString(payload,'site'),' ',JSONExtractString(payload,'zone'),' ',
                      JSONExtractString(payload,'region')), {search:String})>0)
            )
            SELECT if({anchor:Int64}=0,(SELECT max(event_id) FROM source), {anchor:Int64}) AS anchor,
                if({recent:UInt8},0,(SELECT count() FROM matched)) AS total,
                groupArray(payload) AS entries
            FROM (SELECT payload FROM matched ORDER BY event_id DESC
                  LIMIT {limit:UInt64} OFFSET {offset:UInt64})
            SETTINGS max_execution_time=2,max_rows_to_read=1000000,output_format_json_quote_64bit_integers=0
            FORMAT JSONEachRow";
        let mut response = self.reader.post(&[
            ("param_installation", installation.to_string()),
            ("param_host", selection.host.to_string()),
            ("param_region", selection.region.to_owned()),
            ("param_search", selection.search.to_owned()),
            ("param_anchor", selection.anchor.to_string()),
            ("param_event", selection.event.to_string()),
            ("param_offset", selection.offset.to_string()),
            ("param_recent", u8::from(selection.recent).to_string()),
            ("param_limit", if selection.recent { "5" } else { "25" }.to_owned()),
        ], sql.to_vec()).await?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| StorageError::Unavailable)? {
            if chunk.len() > 2 * 1024 * 1024 - bytes.len() {
                return Err(StorageError::Unavailable);
            }
            bytes.extend_from_slice(&chunk);
        }
        #[derive(Deserialize)]
        struct Page {
            anchor: i64,
            total: i64,
            entries: Vec<String>,
        }
        let page: Page = serde_json::from_slice(&bytes).map_err(|_| StorageError::Unavailable)?;
        let mut rows: Vec<serde_json::Value> = page.entries.into_iter()
            .map(|entry| serde_json::from_str(&entry))
            .collect::<Result<_,_>>().map_err(|_| StorageError::Unavailable)?;
        rows.sort_unstable_by_key(|row| std::cmp::Reverse(row["id"].as_i64()));
        let next = selection.offset + 25;
        Ok(serde_json::json!({
            "rows": rows,
            "total": (!selection.recent).then_some(page.total),
            "anchor": page.anchor,
            "next_offset": (next < page.total).then_some(next),
            "previous_offset": (selection.offset > 0).then_some((selection.offset - 25).max(0))
        }))
    }

    pub async fn installation_history(
        &self, installation: Uuid, action: &str, cluster: &str, from: u64, to: u64, step: u64,
    ) -> Result<Vec<serde_json::Value>, StorageError> {
        self.installation_rows(&[
            ("param_installation", installation.to_string()), ("param_action", action.to_owned()),
            ("param_cluster", cluster.to_owned()), ("param_from", from.to_string()),
            ("param_to", to.to_string()), ("param_step", step.to_string()),
        ], b"SELECT bucket AS time_ms, max(observed_at) AS sampled_at_ms, argMax(payload,(observed_at,id)) AS payload
          FROM (
            SELECT intDiv(occurred_at_ms,{step:Int64})*{step:Int64} AS bucket, id,
                   assumeNotNull(data) AS payload, occurred_at_ms AS observed_at,
                   JSONExtractString(payload,'cluster') AS cluster_id,
                   coalesce(nullIf(JSONExtractString(payload,'uid'),''), JSONExtractString(payload,'host')) AS source
            FROM observation_journal_v1
            WHERE installation_id={installation:UUID} AND kind='installation_metric'
              AND action={action:String} AND data IS NOT NULL
              AND occurred_at_ms>={from:Int64} AND occurred_at_ms<{to:Int64}
              AND ({cluster:String}='' OR cluster_id={cluster:String})
          ) GROUP BY cluster_id,source,bucket
          ORDER BY bucket DESC LIMIT 24001
          SETTINGS max_execution_time=3,max_rows_to_read=1000000,output_format_json_quote_64bit_integers=0
          FORMAT JSONEachRow").await
    }

    pub async fn physical_history(
        &self, installation: Uuid, hosts: &std::collections::BTreeSet<Uuid>, from: u64, to: u64, step: u64,
    ) -> Result<Vec<serde_json::Value>, StorageError> {
        if hosts.is_empty() { return Ok(Vec::new()); }
        let allowed = format!("[{}]", hosts.iter().map(|id| format!("'{id}'")).collect::<Vec<_>>().join(","));
        self.installation_rows(&[
            ("param_installation", installation.to_string()), ("param_hosts", allowed),
            ("param_from", from.to_string()), ("param_to", to.to_string()), ("param_step", step.to_string()),
        ], b"SELECT toString(resource_id) AS host, time_ms, tupleElement(sample,1) AS sampled_at_ms,
                 tupleElement(sample,2) AS cpu_time_ns, tupleElement(sample,3) AS vcpus,
                 tupleElement(sample,4) AS memory, tupleElement(sample,5) AS available,
                 tupleElement(sample,6) AS rx, tupleElement(sample,7) AS tx
              FROM (
                SELECT resource_id,intDiv(sampled_at_ms,{step:UInt64})*{step:UInt64} AS time_ms,
                  argMax(tuple(sampled_at_ms,toString(cpu_time_ns),vcpus,toString(host_memory_total_bytes),
                     toString(host_memory_available_bytes),toString(network_rx_bytes),toString(network_tx_bytes)),
                     (sampled_at_ms,event_id)) AS sample
                FROM observation_metrics_v1 WHERE installation_id={installation:UUID}
                  AND kind='host_metrics' AND has({hosts:Array(UUID)},resource_id)
                  AND sampled_at_ms>={from:UInt64} AND sampled_at_ms<{to:UInt64}
                GROUP BY resource_id,time_ms
                ORDER BY time_ms DESC LIMIT 24001
              ) SETTINGS max_execution_time=3,max_rows_to_read=1000000,output_format_json_quote_64bit_integers=0
                FORMAT JSONEachRow").await
    }

    async fn installation_rows(
        &self, parameters: &[(&str, String)], sql: &[u8],
    ) -> Result<Vec<serde_json::Value>, StorageError> {
        let _permit = self.reader.acquire().await?;
        let mut response = self.reader.post(parameters, sql.to_vec()).await?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| StorageError::Unavailable)? {
            if chunk.len() > 8 * 1024 * 1024 - bytes.len() { return Err(StorageError::Busy); }
            bytes.extend_from_slice(&chunk);
        }
        let rows: Vec<serde_json::Value> = serde_json::Deserializer::from_slice(&bytes)
            .into_iter().collect::<Result<_,_>>().map_err(|_| StorageError::Unavailable)?;
        if rows.len() > 24_000 { return Err(StorageError::Busy); }
        Ok(rows)
    }

    pub async fn insert_traffic(
        &self,
        installation: Uuid,
        source: &str,
        records: &[(Uuid, &vmotter_observation::traffic::TrafficFragment)],
    ) -> Result<(), StorageError> {
        #[derive(Serialize)]
        struct Row<'a> {
            installation_id: Uuid,
            project_id: Uuid,
            source_id: &'a str,
            #[serde(flatten)]
            fragment: &'a vmotter_observation::traffic::TrafficFragment,
        }
        let _permit = self.writer.acquire().await?;
        let mut body =
            b"INSERT INTO observation_traffic_fragments_v1 FORMAT JSONEachRow\n".to_vec();
        for &(project, fragment) in records {
            serde_json::to_writer(
                &mut body,
                &Row {
                    installation_id: installation,
                    project_id: project,
                    source_id: source,
                    fragment,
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

    pub async fn direct_traffic_windows(
        &self,
        installation: Uuid,
        selection: &JournalSelection,
    ) -> Result<Vec<serde_json::Value>, StorageError> {
        let sql = b"SELECT intDiv(minute_ms,1000) AS window_start,
            sum(toUInt128(tupleElement(sample,1))) AS requests,
            sum(toUInt128(tupleElement(sample,2))) AS errors_5xx,
            sum(toUInt128(tupleElement(sample,3))) AS received_bytes,
            sum(toUInt128(tupleElement(sample,4))) AS sent_bytes,
            uniqExact(source_id) AS observed_edges
         FROM (
            SELECT minute_ms,source_id,event_id,any(data) AS sample
            FROM (
                SELECT minute_ms,source_id,event_id,
                       tuple(requests,errors_5xx,received_bytes,sent_bytes,hostname) AS data
                FROM observation_traffic_fragments_v1 WHERE installation_id={installation:UUID}
                    AND project_id={project:UUID} AND balancer_id={resource:UUID}
                    AND minute_ms>={from:UInt64} AND minute_ms<{to:UInt64}
            ) GROUP BY minute_ms,source_id,event_id HAVING uniqExact(data)=1
         ) GROUP BY minute_ms ORDER BY minute_ms
           SETTINGS max_execution_time=2,max_rows_to_read=1000000,output_format_json_quote_64bit_integers=1
           FORMAT JSONEachRow";
        self.traffic_rows(installation, selection, sql).await
    }

    pub async fn traffic_windows(
        &self,
        installation: Uuid,
        selection: &JournalSelection,
    ) -> Result<Vec<serde_json::Value>, StorageError> {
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
        self.traffic_rows(installation, selection, sql).await
    }

    async fn traffic_rows(
        &self,
        installation: Uuid,
        selection: &JournalSelection,
        sql: &[u8],
    ) -> Result<Vec<serde_json::Value>, StorageError> {
        let _permit = self.reader.acquire().await?;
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
        self.range_typed(series, generations, Kind::InstanceMetrics, from_ms, to_ms)
            .await
    }

    pub async fn range_typed(
        &self,
        series: &MetricSeries,
        generations: &[u64],
        kind: Kind,
        from_ms: u64,
        to_ms: u64,
    ) -> Result<Vec<RangeRow>, StorageError> {
        let kind = match kind {
            Kind::InstanceMetrics => "instance_metrics",
            Kind::HostMetrics => "host_metrics",
            Kind::ServiceMetrics => "service_metrics",
        };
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
                    ("param_kind", kind.to_owned()),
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
