use crate::{
    auth::{self, Auth},
    dns::DnsConfig,
    jobs::{self, Job},
};
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    middleware::from_fn_with_state,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    net::SocketAddr,
    path::{Path as FilePath, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{net::TcpListener, process::Command, runtime, sync::Semaphore, task, time::timeout};
use tower_http::services::ServeDir;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Worker {
    ssh_target: String,
    #[serde(default)]
    sudo: bool,
    binary: PathBuf,
    storage: PathBuf,
    #[serde(default)]
    network: Option<String>,
    images: BTreeMap<String, PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    #[serde(default)]
    ssh_config: Option<PathBuf>,
    workers: BTreeMap<String, Worker>,
    #[serde(default)]
    dns: Option<DnsConfig>,
}

#[derive(Clone)]
struct App {
    config: Arc<Config>,
    slots: Arc<Semaphore>,
}

#[derive(Serialize)]
struct WorkerSummary {
    name: String,
    images: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateRequest {
    request_id: Uuid,
    host: String,
    name: String,
    image: String,
}

type ApiError = (StatusCode, &'static str);

fn internal(error: impl std::fmt::Display) -> ApiError {
    eprintln!("VMOtter API: {error}");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        "The operation failed. Check the management log.",
    )
}

pub fn serve(bind: SocketAddr, config: &FilePath, dashboard: &FilePath) -> Result<()> {
    ensure!(
        bind.ip().is_loopback(),
        "bind the dashboard to loopback and use an SSH tunnel or an HTTPS proxy"
    );
    ensure!(
        dashboard.join("index.html").is_file(),
        "build the dashboard before starting the server"
    );
    let auth = Arc::new(Auth::from_env()?);
    let config: Config =
        serde_json::from_slice(&fs::read(config)?).context("read the worker configuration")?;
    ensure!(!config.workers.is_empty(), "configure at least one worker");
    for worker in config.workers.values() {
        ensure!(
            !worker.ssh_target.starts_with('-')
                && !worker.ssh_target.is_empty()
                && worker
                    .ssh_target
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._@-:".contains(&c)),
            "invalid worker SSH target"
        );
        ensure!(
            worker.binary.is_absolute()
                && worker.storage.is_absolute()
                && !worker.images.is_empty()
                && worker.images.values().all(|image| image.is_absolute()),
            "worker binary, storage, and image paths must be absolute"
        );
    }
    if let Some(dns) = &config.dns {
        dns.validate()?;
    }
    jobs::initialize()?;
    let app = App {
        config: Arc::new(config),
        slots: Arc::new(Semaphore::new(1)),
    };
    runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?
        .block_on(async {
            let queue_app = app.clone();
            task::spawn(async move {
                let mut interval = tokio::time::interval(Duration::from_secs(2));
                loop {
                    interval.tick().await;
                    if queue_app.slots.available_permits() == 0 {
                        continue;
                    }
                    match task::spawn_blocking(jobs::next_queued).await {
                        Ok(Ok(Some(job))) => enqueue(queue_app.clone(), &job),
                        Ok(Ok(None)) => {}
                        Ok(Err(error)) => eprintln!("VMOtter could not read the queue: {error:#}"),
                        Err(error) => eprintln!("VMOtter queue task failed: {error}"),
                    }
                }
            });
            if app.config.dns.is_some() {
                let config = app.config.clone();
                task::spawn(async move {
                    let mut interval = tokio::time::interval(Duration::from_secs(10));
                    loop {
                        interval.tick().await;
                        let config = config.clone();
                        match task::spawn_blocking(move || {
                            config.dns.as_ref().map(DnsConfig::reconcile).transpose()
                        })
                        .await
                        {
                            Ok(Ok(_)) => {}
                            Ok(Err(error)) => eprintln!("VMOtter could not update DNS: {error:#}"),
                            Err(error) => eprintln!("VMOtter DNS task failed: {error}"),
                        }
                    }
                });
            }
            let api = Router::new()
                .route("/workers", get(workers))
                .route("/jobs", get(list_jobs).post(create_job))
                .route("/jobs/{id}/run", post(retry_job))
                .layer(from_fn_with_state(auth.clone(), auth::authenticate))
                .with_state(app);
            let router = Router::new()
                .nest("/api", api)
                .route("/api/login", post(auth::login).with_state(auth.clone()))
                .route("/api/logout", post(auth::logout).with_state(auth))
                .fallback_service(ServeDir::new(dashboard));
            eprintln!("VMOtter Admin listening on {bind}");
            axum::serve(TcpListener::bind(bind).await?, router).await?;
            Ok(())
        })
}

async fn workers(State(app): State<App>) -> Json<Vec<WorkerSummary>> {
    Json(
        app.config
            .workers
            .iter()
            .map(|(name, worker)| WorkerSummary {
                name: name.clone(),
                images: worker.images.keys().cloned().collect(),
            })
            .collect(),
    )
}

#[derive(Serialize)]
struct JobView {
    #[serde(flatten)]
    job: Job,
    dns_name: Option<String>,
    private_ip: Option<std::net::Ipv4Addr>,
}

async fn list_jobs(State(app): State<App>) -> Result<Json<Vec<JobView>>, ApiError> {
    let views = task::spawn_blocking(move || -> Result<Vec<JobView>> {
        let dns = app.config.dns.as_ref();
        let published = dns.and_then(|dns| dns.published().ok()).unwrap_or_default();
        Ok(jobs::list()?
            .into_iter()
            .map(|job| {
                let dns_name = dns.and_then(|dns| {
                    let instance = job.result.as_ref()?;
                    let id = Uuid::parse_str(instance["id"].as_str()?).ok()?;
                    let name = format!("cloud.private.{id}.{}", dns.suffix);
                    published.contains_key(&name).then_some(name)
                });
                let private_ip = dns_name
                    .as_ref()
                    .and_then(|name| published.get(name))
                    .copied();
                JobView {
                    job,
                    dns_name,
                    private_ip,
                }
            })
            .collect())
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    Ok(Json(views))
}

async fn create_job(
    State(app): State<App>,
    Json(input): Json<CreateRequest>,
) -> Result<Json<Job>, ApiError> {
    let known = app
        .config
        .workers
        .get(&input.host)
        .is_some_and(|worker| worker.images.contains_key(&input.image));
    let valid_name = input.name.starts_with(|c: char| c.is_ascii_lowercase())
        && input.name.len() <= 41
        && input
            .name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-');
    if !known || !valid_name {
        return Err((
            StatusCode::BAD_REQUEST,
            "Select a configured worker and image, and enter a valid VM name.",
        ));
    }
    let job = task::spawn_blocking(move || {
        jobs::queue_create(input.request_id, &input.host, &input.name, &input.image)
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    enqueue(app, &job);
    Ok(Json(job))
}

async fn retry_job(State(app): State<App>, Path(id): Path<Uuid>) -> Result<Json<Job>, ApiError> {
    let job = task::spawn_blocking(move || jobs::retry(id))
        .await
        .map_err(internal)?
        .map_err(internal)?
        .ok_or((StatusCode::NOT_FOUND, "Job not found."))?;
    enqueue(app, &job);
    Ok(Json(job))
}

fn enqueue(app: App, job: &Job) {
    if job.status == "succeeded" {
        return;
    }
    let id = job.id;
    // Jobs left queued can be re-submitted after a restart.
    if let Ok(permit) = app.slots.clone().try_acquire_owned() {
        let runtime = runtime::Handle::current();
        task::spawn_blocking(move || {
            let _permit = permit;
            if let Err(error) =
                jobs::dispatch(id, |job| runtime.block_on(execute(&app.config, job)))
            {
                eprintln!("VMOtter could not dispatch job {id}: {error:#}");
            }
        });
    }
}

async fn execute(config: &Config, job: &Job) -> Result<Value> {
    let worker = config
        .workers
        .get(&job.host)
        .context("worker no longer configured")?;
    let image = worker
        .images
        .get(&job.image)
        .context("image no longer configured")?;
    let mut args = vec![
        worker
            .binary
            .to_str()
            .context("invalid worker binary path")?,
        "create",
        &job.name,
        "--image",
        image.to_str().context("invalid worker image path")?,
        "--storage",
        worker
            .storage
            .to_str()
            .context("invalid worker storage path")?,
    ];
    if worker.sudo {
        args.splice(0..0, ["sudo", "-n", "--"]);
    }
    if let Some(network) = &worker.network {
        args.extend(["--network", network]);
    }
    let command = args
        .into_iter()
        .map(|value| format!("'{}'", value.replace('\'', "'\"'\"'")))
        .collect::<Vec<_>>()
        .join(" ");
    let mut ssh = Command::new("ssh");
    if let Some(path) = &config.ssh_config {
        ssh.arg("-F").arg(path);
    }
    let output = timeout(
        Duration::from_secs(180),
        ssh.args([
            "-o",
            "BatchMode=yes",
            "-o",
            "StrictHostKeyChecking=yes",
            "-o",
            "ConnectTimeout=8",
            "--",
            &worker.ssh_target,
            &command,
        ])
        .kill_on_drop(true)
        .output(),
    )
    .await
    .context("worker command timed out")??;
    ensure!(
        output.status.success(),
        "worker returned {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value =
        serde_json::from_slice(&output.stdout).context("decode worker VM result")?;
    ensure!(
        result["id"]
            .as_str()
            .is_some_and(|id| Uuid::parse_str(id).is_ok()),
        "worker did not return a VM UUID"
    );
    Ok(result)
}
