use super::*;
use axum::http::Uri;
use std::{
    collections::{BTreeSet, VecDeque},
    process::Stdio,
};
use tokio::io::AsyncWriteExt;
use vmotter_worker::InstanceMetrics;

pub(super) const HISTORY_WINDOWS_HOURS: [u32; 2] = [1, 24];

const SAMPLE_INTERVAL: Duration = Duration::from_secs(30);
const MAX_BUFFERED_SAMPLES: usize = 360;
const INSERT_BATCH: usize = 120;
const MAX_TRACKED_VMS: usize = 6;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    endpoint: String,
    netrc: Option<PathBuf>,
    ca_certificate: Option<PathBuf>,
    #[serde(default)]
    pub(super) instances: BTreeSet<Uuid>,
    #[serde(default)]
    pub(super) load_balancers: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Endpoint {
    endpoint: String,
    netrc: Option<PathBuf>,
    ca_certificate: Option<PathBuf>,
}

struct Connection<'a> {
    endpoint: &'a str,
    netrc: Option<&'a FilePath>,
    ca_certificate: Option<&'a FilePath>,
}

impl Endpoint {
    fn connection(&self) -> Connection<'_> {
        Connection {
            endpoint: &self.endpoint,
            netrc: self.netrc.as_deref(),
            ca_certificate: self.ca_certificate.as_deref(),
        }
    }

    pub(super) fn validate(&self) -> Result<()> {
        self.connection().validate()
    }

    pub(super) async fn query(&self, body: &[u8]) -> Result<Vec<u8>> {
        self.connection().query(body).await
    }
}

#[derive(Serialize)]
struct Sample {
    project_id: String,
    vm_id: Uuid,
    #[serde(flatten)]
    metrics: InstanceMetrics,
}

impl Connection<'_> {
    fn validate(&self) -> Result<()> {
        let endpoint: Uri = self.endpoint.parse().context("invalid metrics endpoint")?;
        let host = endpoint
            .host()
            .context("missing metrics endpoint hostname")?;
        ensure!(
            endpoint
                .authority()
                .is_some_and(|authority| !authority.as_str().contains('@'))
                && endpoint.path() == "/"
                && endpoint.query().is_none(),
            "use the ClickHouse server origin without credentials or query parameters"
        );
        ensure!(
            endpoint.scheme_str() == Some("https")
                || (endpoint.scheme_str() == Some("http")
                    && host
                        .trim_matches(['[', ']'])
                        .parse::<IpAddr>()
                        .is_ok_and(|ip| ip.is_loopback())),
            "ClickHouse requires HTTPS or a loopback HTTP endpoint"
        );
        ensure!(
            self.netrc.as_ref().is_none_or(|path| path.is_absolute()),
            "the ClickHouse netrc file must use an absolute path"
        );
        ensure!(
            self.ca_certificate.as_ref().is_none_or(|path| {
                endpoint.scheme_str() == Some("https") && path.is_absolute()
            }),
            "the ClickHouse CA requires HTTPS and an absolute certificate path"
        );
        Ok(())
    }

    async fn query(&self, body: &[u8]) -> Result<Vec<u8>> {
        let mut command = Command::new("curl");
        command.args([
            "-q",
            "--silent",
            "--fail",
            "--connect-timeout",
            "3",
            "--max-time",
            "8",
            "--max-filesize",
            "2097152",
            "--noproxy",
            "*",
            "--header",
            "Content-Type: text/plain",
            "--data-binary",
            "@-",
        ]);
        if let Some(netrc) = &self.netrc {
            command.arg("--netrc-file").arg(netrc);
        }
        if let Some(ca) = &self.ca_certificate {
            command.arg("--cacert").arg(ca);
        }
        let mut child = command
            .arg("--url")
            .arg(self.endpoint)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .context("start ClickHouse request")?;
        timeout(Duration::from_secs(10), async {
            let mut stdin = child.stdin.take().context("open ClickHouse request body")?;
            stdin.write_all(body).await?;
            drop(stdin);
            let output = child.wait_with_output().await?;
            ensure!(output.status.success(), "ClickHouse request failed");
            Ok(output.stdout)
        })
        .await
        .context("ClickHouse request timed out")?
    }
}

impl Settings {
    fn connection(&self) -> Connection<'_> {
        Connection {
            endpoint: &self.endpoint,
            netrc: self.netrc.as_deref(),
            ca_certificate: self.ca_certificate.as_deref(),
        }
    }

    pub(super) fn validate(&self) -> Result<()> {
        self.connection().validate()?;
        ensure!(
            self.instances.len() <= MAX_TRACKED_VMS
                && (self.load_balancers || !self.instances.is_empty()),
            "configure between one and {MAX_TRACKED_VMS} telemetry VM IDs"
        );
        Ok(())
    }

    pub(super) async fn query(&self, body: &[u8]) -> Result<Vec<u8>> {
        self.connection().query(body).await
    }

    async fn insert(&self, samples: impl Iterator<Item = &Sample>) -> Result<()> {
        let mut body = b"INSERT INTO vmotter.instance_samples FORMAT JSONEachRow\n".to_vec();
        for sample in samples {
            serde_json::to_writer(&mut body, sample)?;
            body.push(b'\n');
        }
        self.query(&body).await?;
        Ok(())
    }
}

pub(super) async fn collect(app: App) {
    let Some(config) = &app.config.instance_history else {
        return;
    };
    let mut interval = tokio::time::interval(SAMPLE_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut pending: VecDeque<Sample> = VecDeque::new();
    loop {
        interval.tick().await;
        match task::spawn_blocking(jobs::list_instances).await {
            Ok(Ok(instances)) => {
                let mut probed = task::JoinSet::new();
                for job in instances
                    .into_iter()
                    .filter(|job| job.deletion_state.is_none())
                {
                    let Some(vm_id) = instance_uuid(&job) else {
                        continue;
                    };
                    if !config.instances.contains(&vm_id) {
                        continue;
                    }
                    let config = Arc::clone(&app.config);
                    probed.spawn(async move {
                        let metrics = sample_instance(&config, &job, vm_id).await?;
                        ensure!(
                            metrics.sampled_at_ms.is_some(),
                            "worker did not provide a sample timestamp"
                        );
                        Ok::<_, anyhow::Error>(Sample {
                            project_id: job.project_id,
                            vm_id,
                            metrics,
                        })
                    });
                }
                while let Some(result) = probed.join_next().await {
                    match result {
                        Ok(Ok(sample)) => pending.push_back(sample),
                        Ok(Err(error)) => eprintln!("VMOtter metrics sample: {error:#}"),
                        Err(error) => eprintln!("VMOtter metrics sampling task: {error}"),
                    }
                }
            }
            Ok(Err(error)) => eprintln!("VMOtter metrics inventory: {error:#}"),
            Err(error) => eprintln!("VMOtter metrics inventory task: {error}"),
        }
        if pending.len() > MAX_BUFFERED_SAMPLES {
            let dropped = pending.len() - MAX_BUFFERED_SAMPLES;
            pending.drain(..dropped);
            eprintln!("VMOtter instance history dropped {dropped} buffered samples");
        }
        let count = pending.len().min(INSERT_BATCH);
        if count > 0 {
            match config.insert(pending.iter().take(count)).await {
                Ok(()) => {
                    pending.drain(..count);
                }
                Err(error) => eprintln!("VMOtter instance history: {error:#}"),
            }
        }
    }
}

#[derive(Deserialize)]
pub(super) struct HistoryQuery {
    hours: Option<u32>,
}

impl HistoryQuery {
    pub(super) fn hours(self) -> Result<u32, ApiError> {
        let hours = self.hours.unwrap_or(HISTORY_WINDOWS_HOURS[0]);
        if !HISTORY_WINDOWS_HOURS.contains(&hours) {
            return Err((
                StatusCode::BAD_REQUEST,
                "Choose a 1-hour or 24-hour window.",
            ));
        }
        Ok(hours)
    }
}

pub(super) async fn history(
    State(app): State<App>,
    Path(id): Path<Uuid>,
    axum::Extension(auth::ProjectScope(project)): axum::Extension<auth::ProjectScope>,
    Query(query): Query<HistoryQuery>,
) -> Result<Json<Vec<InstanceMetrics>>, ApiError> {
    let unavailable = (StatusCode::NOT_FOUND, "Instance history is not enabled.");
    let config = app.config.instance_history.as_ref().ok_or(unavailable)?;
    let hours = query.hours()?;
    let job = task::spawn_blocking(move || jobs::get_in_project(id, &project))
        .await
        .map_err(internal)?
        .map_err(internal)?
        .filter(|job| job.status == "succeeded" && job.deletion_state.is_none())
        .ok_or(unavailable)?;
    if !super::observation_modes::legacy_allowed(&app, id, true).await? {
        return Err(unavailable);
    }
    let vm = instance_uuid(&job)
        .filter(|vm| config.instances.contains(vm))
        .ok_or(unavailable)?;
    let project = job.project_id;
    if !crate::identity::project_accounts::valid_slug(&project) {
        return Err(unavailable);
    }
    let sql = format!(
        "SELECT * EXCEPT (project_id, vm_id) FROM vmotter.instance_samples FINAL
         WHERE project_id = '{project}' AND vm_id = toUUID('{vm}')
         AND sampled_at_ms >= toUnixTimestamp64Milli(now64(3) - INTERVAL {hours} HOUR)
         ORDER BY sampled_at_ms DESC LIMIT 3000
         SETTINGS output_format_json_quote_64bit_integers = 0 FORMAT JSONEachRow"
    );
    let output = config.query(sql.as_bytes()).await.map_err(|_| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "Instance history is temporarily unavailable.",
        )
    })?;
    let mut samples = serde_json::Deserializer::from_slice(&output)
        .into_iter::<InstanceMetrics>()
        .collect::<serde_json::Result<Vec<_>>>()
        .map_err(internal)?;
    samples.reverse();
    Ok(Json(samples))
}
