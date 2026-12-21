use anyhow::{Context, Result, ensure};
use reqwest::{Client, StatusCode, Url};
use serde::Deserialize;
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;
use vmotter_monitor::client::ManagementClient;
use vmotter_observation::{
    Accepted, Batch, Counters, Ingest, Kind, MAX_BODY_BYTES, MAX_RECORDS, Sample, VERSION,
    policy::{Lease, POLICY_REVISION_HEADER},
    queue::{DEFAULT_LIMIT_BYTES, Spool},
};

const MAX_LEASE_MS: u64 = 300_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    master_origin: String,
    ca_certificate: PathBuf,
    identity: PathBuf,
    collector: PathBuf,
    state_directory: PathBuf,
    serial_logs: Option<SerialSettings>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SerialSettings {
    helper: PathBuf,
    log_root: PathBuf,
}

trait LeaseChecks {
    fn valid(&self, now: u64) -> bool;
    fn permits(&self, batch: &Batch) -> bool;
    fn permits_replay(&self, batch: &Batch) -> bool;
}

impl LeaseChecks for Lease {
    fn valid(&self, now: u64) -> bool {
        self.issued_at_ms <= now
            && now < self.valid_until_ms
            && self.valid_until_ms - self.issued_at_ms <= MAX_LEASE_MS
            && (1_000..=60_000).contains(&self.collection_interval_ms)
            && !self.source_id.is_empty()
            && self.source_id.len() <= 128
            && !self.monitor_origins.is_empty()
            && self.monitor_origins.len() <= 16
            && self
                .monitor_origins
                .iter()
                .all(|origin| endpoint(origin, "/ingest/v1/batches").is_ok())
    }

    fn permits(&self, batch: &Batch) -> bool {
        if batch.source_id != self.source_id {
            return false;
        }
        let resource = match batch.kind {
            Kind::InstanceMetrics => self
                .instances
                .iter()
                .find(|resource| resource.resource_id == batch.resource_id),
            Kind::HostMetrics => self.host.as_ref(),
            Kind::ServiceMetrics => None,
        };
        resource.is_some_and(|resource| {
            resource.store_metrics
                && resource.resource_id == batch.resource_id
                && resource.generation == batch.generation
        })
    }
    fn permits_replay(&self, batch: &Batch) -> bool {
        self.permits(batch)
            || (batch.kind == Kind::InstanceMetrics
                && batch.source_id == self.source_id
                && self.replay.iter().any(|placement| {
                    placement.resource_id == batch.resource_id
                        && placement.generation == batch.generation
                        && batch.records.iter().all(|sample| {
                            sample.sampled_at_ms >= placement.from_ms
                                && sample.sampled_at_ms < placement.until_ms
                        })
                }))
    }
}

#[derive(Deserialize)]
struct Collection {
    instances: Vec<CounterSample>,
    host: Option<CounterSample>,
}

#[derive(Deserialize)]
struct CounterSample {
    resource_id: Uuid,
    generation: u64,
    sampled_at_ms: u64,
    #[serde(flatten)]
    counters: Counters,
}

fn now_ms() -> Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_millis()
        .try_into()?)
}

fn endpoint(origin: &str, path: &str) -> Result<Url> {
    let mut url = Url::parse(origin).context("invalid observation service origin")?;
    ensure!(
        url.scheme() == "https"
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none(),
        "observation service requires an HTTPS origin"
    );
    url.set_path(path);
    Ok(url)
}

async fn bounded_body(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            chunk.len() <= limit - bytes.len(),
            "observation response exceeds limit"
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

enum Refresh {
    Updated(Box<Lease>, Option<reqwest::header::HeaderValue>),
    Unchanged,
    Revoked,
}

async fn refresh(
    client: &Client,
    config: &Url,
    tag: Option<&reqwest::header::HeaderValue>,
) -> Result<Refresh> {
    let mut request = client.get(config.clone());
    if let Some(tag) = tag {
        request = request.header(reqwest::header::IF_NONE_MATCH, tag);
    }
    let response = request.send().await?;
    match response.status() {
        StatusCode::NOT_MODIFIED => return Ok(Refresh::Unchanged),
        StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED => return Ok(Refresh::Revoked),
        _ => {}
    }
    let response = response.error_for_status()?;
    let tag = response.headers().get(reqwest::header::ETAG).cloned();
    let lease: Lease = serde_json::from_slice(&bounded_body(response, MAX_BODY_BYTES).await?)?;
    ensure!(lease.valid(now_ms()?), "invalid observation lease");
    Ok(Refresh::Updated(Box::new(lease), tag))
}

async fn collect(program: &Path, lease: &Lease) -> Result<Collection> {
    let mut child = tokio::process::Command::new(program)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let lease_json = serde_json::to_vec(lease)?;
    ensure!(
        lease_json.len() <= MAX_BODY_BYTES,
        "collection lease too large"
    );
    let mut input = child.stdin.take().context("missing collector stdin")?;
    let mut output = child
        .stdout
        .take()
        .context("missing collector stdout")?
        .take((MAX_BODY_BYTES + 1) as u64);
    let mut result = Vec::new();
    let (_, _) = tokio::try_join!(
        async move {
            input.write_all(&lease_json).await?;
            input.shutdown().await
        },
        output.read_to_end(&mut result),
    )?;
    ensure!(
        result.len() <= MAX_BODY_BYTES && child.wait().await?.success(),
        "Node collection failed"
    );
    Ok(serde_json::from_slice(&result)?)
}

fn make_batch(kind: Kind, sample: CounterSample, source_id: &str) -> Batch {
    Batch {
        batch_id: Uuid::new_v4(),
        source_id: source_id.into(),
        kind,
        resource_id: sample.resource_id,
        generation: sample.generation,
        records: vec![Sample {
            event_id: Uuid::new_v4(),
            sampled_at_ms: sample.sampled_at_ms,
            counters: sample.counters,
        }],
    }
}

enum Delivery {
    Accepted,
    Rejected,
    Retry,
}

async fn send(client: &Client, lease: &Lease, request: &Ingest) -> Result<Delivery> {
    let body = serde_json::to_vec(request)?;
    for origin in &lease.monitor_origins {
        let endpoint = endpoint(origin, "/ingest/v1/batches")?;
        let request_builder = client
            .post(endpoint)
            .header("Content-Type", "application/json")
            .header(POLICY_REVISION_HEADER, lease.revision)
            .body(body.clone());
        let Ok(response) = request_builder.send().await else {
            continue;
        };
        match response.status() {
            StatusCode::OK => {
                let decoded = bounded_body(response, MAX_BODY_BYTES).await?;
                let accepted: Accepted = serde_json::from_slice(&decoded)?;
                ensure!(
                    accepted.confirms(request),
                    "incomplete observation confirmation"
                );
                return Ok(Delivery::Accepted);
            }
            StatusCode::BAD_REQUEST | StatusCode::FORBIDDEN | StatusCode::PAYLOAD_TOO_LARGE => {
                return Ok(Delivery::Rejected);
            }
            StatusCode::UNAUTHORIZED => return Ok(Delivery::Retry),
            _ => continue,
        }
    }
    Ok(Delivery::Retry)
}

async fn deliver(client: &Client, lease: &Lease, request: &Ingest) -> Result<Option<usize>> {
    let eligible: Vec<_> = request
        .batches
        .iter()
        .filter(|batch| lease.permits_replay(batch))
        .cloned()
        .collect();
    let mut rejected = request.batches.len() - eligible.len();
    let mut chunks = vec![eligible.as_slice()];
    while let Some(chunk) = chunks.pop() {
        if chunk.is_empty() {
            continue;
        }
        if !lease.valid(now_ms()?) {
            return Ok(None);
        }
        let envelope = Ingest {
            version: VERSION,
            batches: chunk.to_vec(),
        };
        match send(client, lease, &envelope).await? {
            Delivery::Accepted => {}
            Delivery::Retry => return Ok(None),
            Delivery::Rejected if chunk.len() == 1 => rejected += 1,
            Delivery::Rejected => {
                let (left, right) = chunk.split_at(chunk.len() / 2);
                chunks.extend([right, left]);
            }
        }
    }
    Ok(Some(rejected))
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = env::args_os().skip(1);
    let path = args
        .next()
        .context("usage: vmotter-node-observer <settings.json>")?;
    ensure!(
        args.next().is_none(),
        "usage: vmotter-node-observer <settings.json>"
    );
    let settings: Settings =
        serde_json::from_slice(&fs::read(path).context("read Node observer settings")?)?;
    ensure!(
        settings.collector.is_absolute(),
        "collector path must be absolute"
    );
    if let Some(serial) = &settings.serial_logs {
        ensure!(
            serial.helper.is_absolute() && serial.log_root.is_absolute(),
            "serial helper and log root require absolute paths"
        );
    }
    let client = std::sync::Arc::new(ManagementClient::new(
        settings.ca_certificate.clone(),
        settings.identity.clone(),
    )?);
    let config = endpoint(&settings.master_origin, "/api/internal/monitor/v1/config")?;
    let spool = Spool::open(&settings.state_directory, DEFAULT_LIMIT_BYTES)?;
    let (lease_tx, mut lease_rx) = tokio::sync::watch::channel(None::<Lease>);
    let spool = std::sync::Arc::new(tokio::sync::Mutex::new(spool));
    let collector_spool = spool.clone();
    let collector_client = client.clone();
    let policy_spool = spool.clone();
    let policy = tokio::spawn(async move {
        let jitter = ring::rand::generate::<[u8; 2]>(&ring::rand::SystemRandom::new())
            .map(|value| u64::from(u16::from_le_bytes(value.expose())) % 5000)
            .unwrap_or(0);
        tokio::time::sleep(Duration::from_millis(jitter)).await;
        let mut tag = None;
        loop {
            if let Ok(client) = collector_client.current() {
                match refresh(&client, &config, tag.as_ref()).await {
                    Ok(Refresh::Updated(lease, latest_tag)) => {
                        let lease = *lease;
                        let changed = lease_tx.borrow().as_ref().is_none_or(|previous| {
                            previous.source_id != lease.source_id
                                || previous.instances != lease.instances
                                || previous.host != lease.host
                                || previous.replay != lease.replay
                        });
                        if changed {
                            let mut spool = policy_spool.lock().await;
                            let removed = spool.retain(|batch| lease.permits_replay(batch))?;
                            if removed != 0 {
                                eprintln!("Node dropped {removed} revoked metric batches");
                            }
                            lease_tx.send_replace(Some(lease));
                        } else {
                            lease_tx.send_replace(Some(lease));
                        }
                        tag = latest_tag;
                    }
                    Ok(Refresh::Revoked) => {
                        let mut spool = policy_spool.lock().await;
                        let removed = spool.retain(|_| false)?;
                        if removed != 0 {
                            eprintln!("Node dropped {removed} revoked metric batches");
                        }
                        lease_tx.send_replace(None);
                        tag = None;
                    }
                    Ok(Refresh::Unchanged) | Err(_) => {}
                }
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
        #[allow(unreachable_code)]
        Ok::<(), anyhow::Error>(())
    });
    let _serial = settings.serial_logs.map(|serial| {
        let serial_rx = lease_rx.clone();
        let ca_certificate = settings.ca_certificate.clone();
        let identity = settings.identity.clone();
        let state_directory = settings.state_directory.clone();
        tokio::spawn(async move {
            loop {
                let lease = serial_rx.borrow().clone();
                if let Some(lease) =
                    lease.filter(|lease| now_ms().is_ok_and(|now| lease.valid(now)))
                {
                    let outcome = tokio::time::timeout(Duration::from_secs(4), async {
                        let mut helper = tokio::process::Command::new(&serial.helper)
                            .stdin(Stdio::piped())
                            .stdout(Stdio::null())
                            .stderr(Stdio::inherit())
                            .kill_on_drop(true)
                            .spawn()?;
                        let input = serde_json::to_vec(&serde_json::json!({
                            "lease": lease, "ca_certificate": ca_certificate,
                            "identity": identity, "state_directory": state_directory,
                            "log_root": serial.log_root,
                        }))?;
                        let mut stdin = helper
                            .stdin
                            .take()
                            .context("serial helper stdin unavailable")?;
                        stdin.write_all(&input).await?;
                        drop(stdin);
                        ensure!(
                            helper.wait().await?.success(),
                            "serial diagnostic helper failed"
                        );
                        Ok::<(), anyhow::Error>(())
                    })
                    .await;
                    if !matches!(outcome, Ok(Ok(()))) {
                        eprintln!("Node serial diagnostics delayed");
                    }
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        })
    });
    let mut collector_rx = lease_rx.clone();
    let collector = tokio::spawn(async move {
        loop {
            let lease = collector_rx.borrow_and_update().clone();
            let delay = lease
                .as_ref()
                .map_or(5_000, |lease| lease.collection_interval_ms);
            if let Some(lease) = lease.filter(|lease| now_ms().is_ok_and(|now| lease.valid(now))) {
                match tokio::time::timeout(
                    Duration::from_secs(4),
                    collect(&settings.collector, &lease),
                )
                .await
                {
                    Ok(Ok(collection)) if lease.valid(now_ms()?) => {
                        let samples = collection
                            .instances
                            .into_iter()
                            .map(|sample| (Kind::InstanceMetrics, sample))
                            .chain(
                                collection
                                    .host
                                    .into_iter()
                                    .map(|sample| (Kind::HostMetrics, sample)),
                            );
                        let mut spool = collector_spool.lock().await;
                        let current = collector_rx.borrow().clone();
                        let Some(current) =
                            current.filter(|lease| now_ms().is_ok_and(|now| lease.valid(now)))
                        else {
                            continue;
                        };
                        let batches: Vec<_> = samples
                            .map(|(kind, sample)| make_batch(kind, sample, &lease.source_id))
                            .filter(|batch| lease.permits(batch) && current.permits(batch))
                            .collect();
                        for chunk in batches.chunks(MAX_RECORDS) {
                            let request = Ingest {
                                version: VERSION,
                                batches: chunk.to_vec(),
                            };
                            if request.validate(now_ms()?).is_err() {
                                continue;
                            }
                            match spool.enqueue_recent(&request) {
                                Ok(Some(evicted)) => eprintln!(
                                    "Node metric spool evicted {} samples with timestamps {} through {} ms",
                                    evicted.records, evicted.from_ms, evicted.to_ms
                                ),
                                Err(error) => eprintln!(
                                    "Node could not enqueue {} metric samples: {error:?}",
                                    chunk.len()
                                ),
                                Ok(None) => {}
                            }
                        }
                    }
                    _ => eprintln!("Node metric collection did not complete"),
                }
            }
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
        #[allow(unreachable_code)]
        Ok::<(), anyhow::Error>(())
    });
    let delivery = async {
        let mut backoff = 1_u64;
        loop {
            let lease = lease_rx.borrow_and_update().clone();
            let pending = spool.lock().await.oldest_group()?;
            let Some((lease, pending)) = lease.zip(pending) else {
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            };
            if !lease.valid(now_ms()?) {
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }
            let outcome = match client.current() {
                Ok(client) => deliver(&client, &lease, pending.request()).await,
                Err(error) => Err(error),
            };
            match outcome {
                Ok(Some(rejected)) => {
                    spool.lock().await.discard_group(pending)?;
                    if rejected != 0 {
                        eprintln!(
                            "Node dropped {rejected} permanently rejected or revoked metric batches"
                        );
                    }
                    backoff = 1;
                }
                Ok(None) | Err(_) => {
                    let random = ring::rand::generate::<[u8; 1]>(&ring::rand::SystemRandom::new())
                        .map(|bytes| u64::from(bytes.expose()[0]))
                        .unwrap_or(0);
                    tokio::time::sleep(Duration::from_millis(
                        (backoff * 1000 + random).min(30_000),
                    ))
                    .await;
                    backoff = (backoff * 2).min(30);
                }
            }
        }
        #[allow(unreachable_code)]
        Ok::<(), anyhow::Error>(())
    };
    tokio::select! {
        result = delivery => result,
        result = collector => result?,
        result = policy => result.context("policy task stopped")?,
    }
}
