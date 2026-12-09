use crate::{
    auth::{self, Auth},
    cloudflare, device_keys,
    dns::DnsConfig,
    edge,
    jobs::{self, Job},
    ssh,
};
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{
        Path, Query, Request, State, WebSocketUpgrade,
        ws::{CloseFrame, Message},
    },
    http::{HeaderMap, StatusCode, header, uri::Authority},
    middleware::from_fn_with_state,
    response::IntoResponse,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    env, fs,
    net::{IpAddr, SocketAddr},
    path::{Path as FilePath, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{net::TcpListener, process::Command, runtime, sync::Semaphore, task, time::timeout};
use tower::ServiceExt;
use tower_http::services::ServeDir;
use uuid::Uuid;
use vmotter_worker::{
    Capacity, DEFAULT_CPU_ALLOCATION_PERCENT, VmSize, validate_cpu_allocation_percent,
};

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
    #[serde(default)]
    lan_network: Option<String>,
    #[serde(default = "default_cpu_allocation_percent")]
    cpu_allocation_percent: u16,
    images: BTreeMap<String, PathBuf>,
}

fn default_cpu_allocation_percent() -> u16 {
    DEFAULT_CPU_ALLOCATION_PERCENT
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    #[serde(default)]
    ssh_config: Option<PathBuf>,
    workers: BTreeMap<String, Worker>,
    #[serde(default)]
    dns: Option<DnsConfig>,
    #[serde(default)]
    cloudflare_zone: Option<String>,
    #[serde(default)]
    public_vm_https: bool,
    #[serde(default)]
    dashboard_hosts: Option<DashboardHosts>,
    #[serde(default)]
    ssh_user_ca: Option<PathBuf>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct DashboardHosts {
    console: String,
    admin: String,
}

impl DashboardHosts {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.console != self.admin
                && [&self.console, &self.admin].into_iter().all(|host| {
                    host.contains('.') && vmotter_edge::valid_hostname(host) && host != "127.0.0.1"
                }),
            "configure different DNS names for the console and admin dashboard"
        );
        Ok(())
    }
}

#[derive(Clone)]
struct App {
    config: Arc<Config>,
    slots: Arc<Semaphore>,
    edge_token: Option<Arc<str>>,
    managed_ssh: Option<Arc<ssh::Access>>,
    cloudflare: Option<Arc<cloudflare::Integration>>,
    auth: Arc<Auth>,
}

#[derive(Serialize)]
struct WorkerSummary {
    name: String,
    images: Vec<String>,
    lan_available: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateRequest {
    request_id: Uuid,
    #[serde(default)]
    host: Option<String>,
    name: String,
    image: String,
    #[serde(default)]
    vcpus: Option<u32>,
    #[serde(default)]
    memory_mib: Option<u32>,
    #[serde(default)]
    lan: bool,
    #[serde(default)]
    publish_http: bool,
    #[serde(default)]
    public_http_port: Option<u16>,
}

#[derive(Serialize)]
struct DomainSettings {
    private_suffix: Option<String>,
    cloudflare_zone: Option<String>,
    public_zone: Option<String>,
    default_dns_region: Option<String>,
    cloudflare_enabled: bool,
    public_vm_https: bool,
    http_port: u16,
    private_load_balancers: bool,
}

fn private_balancer_suffix(config: &Config) -> Option<&str> {
    config
        .dns
        .as_ref()
        .filter(|dns| dns.load_balancer_address.is_some())
        .map(|dns| dns.suffix.as_str())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DomainDefaults {
    cloudflare_enabled: bool,
    #[serde(default)]
    http_port: Option<u16>,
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
    let edge_token = env::var("VMOTTER_EDGE_TOKEN").ok();
    if let Some(token) = &edge_token {
        ensure!(
            token.len() >= 32
                && token
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
            "invalid edge credential"
        );
    }
    let config: Config =
        serde_json::from_slice(&fs::read(config)?).context("read the worker configuration")?;
    ensure!(!config.workers.is_empty(), "configure at least one worker");
    ensure!(
        !config.workers.contains_key(jobs::UNASSIGNED_WORKER),
        "auto is reserved for unassigned jobs"
    );
    for worker in config.workers.values() {
        validate_cpu_allocation_percent(worker.cpu_allocation_percent)
            .context("invalid worker CPU allocation")?;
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
    if let Some(hosts) = &config.dashboard_hosts {
        hosts.validate()?;
    }
    if let Some(zone) = &config.cloudflare_zone {
        ensure!(
            config.dns.is_some()
                && edge_token.is_some()
                && zone.len() <= 182
                && zone.contains('.')
                && vmotter_edge::valid_hostname(zone),
            "Cloudflare publishing requires a valid zone, private DNS, and an edge agent"
        );
    }
    ensure!(
        !config.public_vm_https || config.cloudflare_zone.is_some(),
        "VM HTTPS requires an ingress zone"
    );
    let managed_ssh = config
        .ssh_user_ca
        .clone()
        .map(ssh::Access::load)
        .transpose()?
        .map(Arc::new);
    ensure!(
        managed_ssh.is_none() || config.dns.is_some(),
        "managed SSH requires private DHCP"
    );
    jobs::initialize()?;
    let auth = Arc::new(Auth::from_env()?);
    let app = App {
        config: Arc::new(config),
        slots: Arc::new(Semaphore::new(1)),
        edge_token: edge_token.map(Arc::from),
        managed_ssh,
        cloudflare: cloudflare::Integration::from_env()?.map(Arc::new),
        auth: auth.clone(),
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
                    match task::spawn_blocking(jobs::next_deletion).await {
                        Ok(Ok(Some(id))) => {
                            enqueue_deletion(queue_app.clone(), id);
                            continue;
                        }
                        Ok(Ok(None)) => {}
                        Ok(Err(error)) => {
                            eprintln!("VMOtter could not read the deletion queue: {error:#}")
                        }
                        Err(error) => eprintln!("VMOtter deletion queue task failed: {error}"),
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
            if let Some(cloudflare) = app.cloudflare.clone() {
                let config = app.config.clone();
                task::spawn(async move {
                    let mut interval = tokio::time::interval(Duration::from_secs(30));
                    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                    loop {
                        interval.tick().await;
                        let cloudflare = cloudflare.clone();
                        let config = config.clone();
                        match task::spawn_blocking(move || cloudflare.sync(config.dns.as_ref())).await {
                            Ok(Ok(())) => {}
                            Ok(Err(error)) => eprintln!("VMOtter could not sync Cloudflare DNS: {error:#}"),
                            Err(error) => eprintln!("VMOtter Cloudflare task failed: {error}"),
                        }
                    }
                });
            }
            if app.managed_ssh.is_some() {
                let ssh_app = app.clone();
                task::spawn(async move {
                    let mut interval = tokio::time::interval(Duration::from_secs(10));
                    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                    loop {
                        interval.tick().await;
                        if let Err(error) = sync_device_keys(&ssh_app).await {
                            eprintln!("VMOtter could not sync device SSH keys: {error:#}");
                        }
                    }
                });
            }
            let shared = Router::new()
                .route("/workers", get(workers))
                .route("/workers/capacity", get(worker_capacities))
                .route("/settings/domains", get(domain_settings));
            let management = Router::new()
                .route(
                    "/account/password",
                    axum::routing::put(auth::change_password).with_state(auth.clone()),
                )
                .route(
                    "/workers/{name}/cpu-allocation",
                    axum::routing::put(set_cpu_allocation),
                )
                .route("/settings/domains", axum::routing::put(save_domain_settings))
                .route("/settings/cloudflare", get(cloudflare_settings).put(save_cloudflare))
                .route("/settings/cloudflare/zones", post(cloudflare_zones))
                .route("/settings/domains/region", axum::routing::put(save_dns_region))
                .route("/settings/domains/regions/{region}", axum::routing::put(save_regional_ingress));
            let workloads = Router::new()
                .route("/jobs", get(list_jobs).post(create_job))
                .route("/instances", get(list_instances))
                .route("/account/ssh-keys", get(list_device_keys).post(register_device_key))
                .route("/account/ssh-keys/{id}", axum::routing::delete(delete_device_key))
                .route("/instances/{id}/ssh", get(instance_ssh))
                .route("/instances/{id}/ssh/certificate", post(ssh_certificate))
                .route("/instances/{id}/ssh/transport", get(ssh_transport))
                .route("/instances/{id}", axum::routing::delete(delete_instance))
                .route("/edge", get(edge_state).put(save_edge_policy))
                .route(
                    "/load-balancers/{name}",
                    axum::routing::put(save_load_balancer).delete(delete_load_balancer),
                )
                .route("/jobs/{id}/run", post(retry_job))
                .route("/jobs/{id}/dns", axum::routing::put(set_dns_alias));
            let edge_routes = Router::new()
                .route("/edge/policy", get(edge_policy).with_state(app.clone()))
                .route("/edge/status", post(edge_report).with_state(app.clone()));
            let dashboard_routes = Router::new()
                .route("/api/login", post(auth::login).with_state(auth.clone()))
                .route("/api/logout", post(auth::logout).with_state(auth.clone()))
                .fallback_service(ServeDir::new(dashboard));
            let hosts = app.config.dashboard_hosts.clone();
            let build_dashboard = |api: Router<App>, surface: &'static str| {
                let settings = serde_json::json!({
                    "surface": surface,
                    "console_url": hosts.as_ref().map(|hosts| format!("https://{}/", hosts.console)),
                    "admin_url": hosts.as_ref().map(|hosts| format!("https://{}/", hosts.admin)),
                });
                dashboard_routes.clone()
                    .nest("/api", shared.clone().merge(api)
                        .layer(from_fn_with_state(auth.clone(), auth::authenticate))
                        .fallback(|| async { StatusCode::NOT_FOUND })
                        .with_state(app.clone()))
                    .route("/ui/config", get(move || async move {
                        ([(header::CACHE_CONTROL, "no-store")], Json(settings))
                    }))
            };
            let combined = build_dashboard(management.clone().merge(workloads.clone()), "combined").merge(edge_routes.clone());
            let router = if let Some(hosts) = hosts.clone() {
                let admin = build_dashboard(management, "admin").merge(edge_routes);
                let console = build_dashboard(workloads, "console");
                Router::new().fallback(move |request: Request| {
                    let route = request.headers().get(header::HOST)
                        .and_then(|host| host.to_str().ok())
                        .and_then(|host| host.parse::<Authority>().ok())
                        .and_then(|host| match host.host() {
                            hostname if hostname == hosts.admin => Some(admin.clone()),
                            hostname if hostname == hosts.console => Some(console.clone()),
                            "localhost" | "127.0.0.1" | "[::1]" => Some(combined.clone()),
                            _ => None,
                        });
                    async move {
                        match route {
                            Some(router) => router.oneshot(request).await.expect("router service is infallible"),
                            None => StatusCode::NOT_FOUND.into_response(),
                        }
                    }
                })
            } else {
                combined
            };
            eprintln!("VMOtter listening on {bind}");
            axum::serve(TcpListener::bind(bind).await?, router).await?;
            Ok(())
        })
}

fn require_edge_token(app: &App, headers: &HeaderMap) -> Result<(), ApiError> {
    use subtle::ConstantTimeEq;
    let valid = app.edge_token.as_ref().is_some_and(|token| {
        headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .is_some_and(|value| bool::from(value.as_bytes().ct_eq(token.as_bytes())))
    });
    if !valid {
        return Err((StatusCode::UNAUTHORIZED, "Invalid edge credential."));
    }
    Ok(())
}

async fn edge_state() -> Result<([(&'static str, &'static str); 1], Json<Value>), ApiError> {
    let value = task::spawn_blocking(edge::state)
        .await
        .map_err(internal)?
        .map_err(internal)?;
    Ok(([("cache-control", "no-store")], Json(value)))
}

async fn save_edge_policy(Json(policy): Json<edge::Desired>) -> Result<StatusCode, ApiError> {
    policy
        .validate()
        .map_err(|_| (StatusCode::BAD_REQUEST, "Invalid or duplicate edge route."))?;
    task::spawn_blocking(move || edge::save(policy))
        .await
        .map_err(internal)?
        .map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LoadBalancerRequest {
    targets: Vec<edge::BalancerTarget>,
    #[serde(default)]
    create_only: bool,
    #[serde(default = "edge::enabled")]
    public: bool,
}

fn load_balancer_hostname(config: &Config, name: &str) -> Result<String, ApiError> {
    let zone = config
        .cloudflare_zone
        .as_deref()
        .or_else(|| private_balancer_suffix(config))
        .ok_or((
            StatusCode::CONFLICT,
            "Configure a load balancer domain in the infrastructure dashboard.",
        ))?;
    let hostname = format!("lb-{name}.{zone}");
    if name.len() > 41 || name.contains('.') || !vmotter_edge::valid_hostname(name) {
        return Err((StatusCode::BAD_REQUEST, "Enter a valid load balancer name."));
    }
    Ok(hostname)
}

async fn save_load_balancer(
    State(app): State<App>,
    Path(name): Path<String>,
    Json(input): Json<LoadBalancerRequest>,
) -> Result<StatusCode, ApiError> {
    let hostname = load_balancer_hostname(&app.config, &name)?;
    let private_enabled = private_balancer_suffix(&app.config).is_some();
    if (input.public && app.config.cloudflare_zone.is_none()) || (!input.public && !private_enabled)
    {
        return Err((
            StatusCode::CONFLICT,
            "The selected load balancer network is unavailable.",
        ));
    }
    if input.targets.is_empty() || !edge::valid_balancer_targets(&input.targets) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Choose 1 to 16 different VMs and enter a valid port for each.",
        ));
    }
    task::spawn_blocking(move || {
        edge::save_load_balancer(
            hostname,
            input.targets,
            input.create_only,
            input.public,
            private_enabled,
        )
    })
    .await
    .map_err(internal)?
    .map_err(|error| {
        eprintln!("VMOtter load balancer: {error:#}");
        (
            StatusCode::CONFLICT,
            "Could not save the load balancer. Check its name and targets.",
        )
    })?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_load_balancer(
    State(app): State<App>,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    let hostname = load_balancer_hostname(&app.config, &name)?;
    task::spawn_blocking(move || edge::delete_load_balancer(&hostname))
        .await
        .map_err(internal)?
        .map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn edge_policy(
    State(app): State<App>,
    headers: HeaderMap,
) -> Result<
    (
        [(&'static str, &'static str); 1],
        Json<vmotter_edge::Snapshot>,
    ),
    ApiError,
> {
    require_edge_token(&app, &headers)?;
    let policy = task::spawn_blocking(move || -> Result<_> {
        let (generation, desired) = edge::policy()?;
        let addresses = app
            .config
            .dns
            .as_ref()
            .map(DnsConfig::active_addresses)
            .transpose()?
            .unwrap_or_default();
        Ok(vmotter_edge::Snapshot {
            generation,
            policy: desired.resolve(&addresses, private_balancer_suffix(&app.config)),
        })
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    Ok(([("cache-control", "no-store")], Json(policy)))
}

async fn edge_report(
    State(app): State<App>,
    headers: HeaderMap,
    Json(status): Json<vmotter_edge::Status>,
) -> Result<StatusCode, ApiError> {
    require_edge_token(&app, &headers)?;
    task::spawn_blocking(move || edge::report(status))
        .await
        .map_err(internal)?
        .map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn workers(State(app): State<App>) -> Json<Vec<WorkerSummary>> {
    Json(
        app.config
            .workers
            .iter()
            .map(|(name, worker)| WorkerSummary {
                name: name.clone(),
                images: worker.images.keys().cloned().collect(),
                lan_available: worker.lan_network.is_some() && worker.network.is_some(),
            })
            .collect(),
    )
}

fn public_zone(config: &Config) -> Result<Option<String>> {
    Ok(cloudflare::selected_zone()?.or_else(|| config.cloudflare_zone.clone()))
}

async fn cloudflare_settings(
    State(app): State<App>,
) -> Result<Json<cloudflare::Settings>, ApiError> {
    task::spawn_blocking(move || cloudflare::Integration::view(app.cloudflare.as_deref()))
        .await
        .map_err(internal)?
        .map(Json)
        .map_err(internal)
}

async fn cloudflare_zones(
    State(app): State<App>,
    Json(input): Json<cloudflare::VerifyRequest>,
) -> Result<Json<Vec<cloudflare::Zone>>, ApiError> {
    let integration = app.cloudflare.ok_or((
        StatusCode::SERVICE_UNAVAILABLE,
        "Cloudflare DNS is disabled.",
    ))?;
    task::spawn_blocking(move || integration.verify(input))
        .await
        .map_err(internal)?
        .map(Json)
        .map_err(|error| {
            eprintln!("VMOtter could not list Cloudflare zones: {error:#}");
            (
                StatusCode::BAD_REQUEST,
                "Check the Cloudflare token and Zone Read permission.",
            )
        })
}

async fn save_cloudflare(
    State(app): State<App>,
    Json(input): Json<cloudflare::SaveRequest>,
) -> Result<StatusCode, ApiError> {
    let integration = app.cloudflare.ok_or((
        StatusCode::SERVICE_UNAVAILABLE,
        "Cloudflare DNS is disabled.",
    ))?;
    let reconciler = integration.clone();
    task::spawn_blocking(move || integration.save(input))
        .await
        .map_err(internal)?
        .map_err(|error| {
            eprintln!("VMOtter could not save Cloudflare DNS settings: {error:#}");
            (
                StatusCode::BAD_REQUEST,
                "Could not save Cloudflare DNS settings. Check the zone and token permissions.",
            )
        })?;
    task::spawn_blocking(move || {
        if let Err(error) = reconciler.sync(app.config.dns.as_ref()) {
            eprintln!("VMOtter could not sync Cloudflare DNS: {error:#}");
        }
    });
    Ok(StatusCode::NO_CONTENT)
}

async fn domain_settings(State(app): State<App>) -> Result<Json<DomainSettings>, ApiError> {
    task::spawn_blocking(move || -> Result<DomainSettings> {
        let (enabled, http_port) = jobs::domain_settings()?;
        let public_zone = public_zone(&app.config)?;
        Ok(DomainSettings {
            private_suffix: app.config.dns.as_ref().map(|dns| dns.suffix.clone()),
            cloudflare_zone: app.config.cloudflare_zone.clone(),
            cloudflare_enabled: enabled && app.config.cloudflare_zone.is_some(),
            public_vm_https: app.config.public_vm_https
                && public_zone == app.config.cloudflare_zone,
            public_zone,
            default_dns_region: jobs::default_dns_region()?,
            http_port,
            private_load_balancers: private_balancer_suffix(&app.config).is_some(),
        })
    })
    .await
    .map_err(internal)?
    .map(Json)
    .map_err(internal)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegionSettings {
    region: String,
}

async fn save_dns_region(Json(input): Json<RegionSettings>) -> Result<StatusCode, ApiError> {
    let region = input.region.trim().to_owned();
    if !crate::dns::valid_region(&region) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Use a lowercase DNS label for the region.",
        ));
    }
    task::spawn_blocking(move || jobs::save_dns_region(&region))
        .await
        .map_err(internal)?
        .map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegionIngress {
    address: Option<IpAddr>,
}

async fn save_regional_ingress(
    State(app): State<App>,
    Path(region): Path<String>,
    Json(input): Json<RegionIngress>,
) -> Result<StatusCode, ApiError> {
    if !crate::dns::valid_region(&region)
        || input
            .address
            .is_some_and(|ip| !cloudflare::valid_ingress(ip))
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "Enter a valid region and a public IP address.",
        ));
    }
    task::spawn_blocking(move || -> Result<()> {
        jobs::save_regional_ingress(&region, input.address)?;
        if let Some(integration) = &app.cloudflare
            && let Err(error) = integration.sync(app.config.dns.as_ref())
        {
            eprintln!("VMOtter could not sync Cloudflare DNS: {error:#}");
        }
        Ok(())
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn save_domain_settings(
    State(app): State<App>,
    Json(input): Json<DomainDefaults>,
) -> Result<StatusCode, ApiError> {
    if input.cloudflare_enabled && app.config.cloudflare_zone.is_none() {
        return Err((
            StatusCode::CONFLICT,
            "Set up a Cloudflare tunnel and zone first.",
        ));
    }
    if input.http_port == Some(0) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Enter an HTTP port between 1 and 65535.",
        ));
    }
    task::spawn_blocking(move || {
        jobs::save_domain_settings(input.cloudflare_enabled, input.http_port)
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
struct WorkerCapacity {
    name: String,
    cpu_allocation_percent: u16,
    capacity: Option<Capacity>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CpuAllocation {
    percent: u16,
}

async fn set_cpu_allocation(
    State(app): State<App>,
    Path(name): Path<String>,
    Json(input): Json<CpuAllocation>,
) -> Result<Json<CpuAllocation>, ApiError> {
    if !app.config.workers.contains_key(&name) {
        return Err((StatusCode::NOT_FOUND, "Node not found."));
    }
    validate_cpu_allocation_percent(input.percent).map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            "Enter a CPU allocation between 100% and 200%.",
        )
    })?;
    let permit = app.slots.try_acquire_owned().map_err(|_| {
        (
            StatusCode::CONFLICT,
            "A VM operation is running. Try again when it finishes.",
        )
    })?;
    task::spawn_blocking(move || {
        let _permit = permit;
        jobs::set_worker_cpu_allocation(&name, input.percent)
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    Ok(Json(input))
}

async fn worker_capacities(State(app): State<App>) -> Result<Json<Vec<WorkerCapacity>>, ApiError> {
    read_capacities(app.config, None, false)
        .await
        .map(Json)
        .map_err(internal)
}

async fn read_capacities(
    config: Arc<Config>,
    image: Option<&str>,
    lan: bool,
) -> Result<Vec<WorkerCapacity>> {
    let overrides = task::spawn_blocking(jobs::worker_cpu_allocations).await??;
    let mut probes = tokio::task::JoinSet::new();
    for (name, worker) in &config.workers {
        if image.is_some_and(|image| {
            !worker.images.contains_key(image) || (config.dns.is_some() && worker.network.is_none())
        }) || (lan && !(worker.lan_network.is_some() && worker.network.is_some()))
        {
            continue;
        }
        let name = name.clone();
        let config = config.clone();
        let cpu_allocation_percent = overrides
            .get(&name)
            .copied()
            .unwrap_or(worker.cpu_allocation_percent);
        probes.spawn(async move {
            let worker = &config.workers[&name];
            let percent = cpu_allocation_percent.to_string();
            let capacity = match worker_command(
                &config,
                worker,
                &["capacity", "--cpu-allocation-percent", &percent],
                12,
            )
            .await
            .and_then(|output| serde_json::from_slice(&output).context("decode worker capacity"))
            {
                Ok(capacity) => Some(capacity),
                Err(error) => {
                    eprintln!("VMOtter capacity for {name}: {error:#}");
                    None
                }
            };
            WorkerCapacity {
                name,
                cpu_allocation_percent,
                capacity,
            }
        });
    }
    let mut capacities = Vec::new();
    while let Some(Ok(capacity)) = probes.join_next().await {
        capacities.push(capacity);
    }
    capacities.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    Ok(capacities)
}

async fn choose_worker(
    config: Arc<Config>,
    image: &str,
    size: VmSize,
    lan: bool,
) -> Result<String> {
    read_capacities(config, Some(image), lan)
        .await?
        .into_iter()
        .filter_map(|worker| worker.capacity.map(|capacity| (worker.name, capacity)))
        .filter(|(_, capacity)| capacity.fits(size))
        .max_by(|(name_a, a), (name_b, b)| {
            (
                a.available_memory_mib,
                a.available_vcpus,
                std::cmp::Reverse(name_a),
            )
                .cmp(&(
                    b.available_memory_mib,
                    b.available_vcpus,
                    std::cmp::Reverse(name_b),
                ))
        })
        .map(|(name, _)| name)
        .context("No reachable worker has the selected image and enough available vCPU and memory.")
}

#[derive(Serialize)]
struct JobView {
    #[serde(flatten)]
    job: Job,
    dns_name: Option<String>,
    dns_alias_name: Option<String>,
    public_dns_name: Option<String>,
    public_dns_linked: bool,
    public_dns_wildcard: bool,
    can_edit_dns: bool,
    private_ip: Option<std::net::Ipv4Addr>,
    managed_ssh: bool,
}

async fn list_jobs(State(app): State<App>) -> Result<Json<Vec<JobView>>, ApiError> {
    job_views(app, jobs::list).await
}

async fn list_instances(State(app): State<App>) -> Result<Json<Vec<JobView>>, ApiError> {
    job_views(app, jobs::list_instances).await
}

async fn job_views(
    app: App,
    load: fn() -> Result<Vec<Job>>,
) -> Result<Json<Vec<JobView>>, ApiError> {
    let views = task::spawn_blocking(move || -> Result<Vec<JobView>> {
        let dns = app.config.dns.as_ref();
        let published = dns.and_then(|dns| dns.published().ok()).unwrap_or_default();
        let public_zone = public_zone(&app.config)?;
        let linked = app
            .cloudflare
            .as_ref()
            .map(|integration| integration.linked())
            .unwrap_or_default();
        let wildcards = app
            .cloudflare
            .as_ref()
            .map(|integration| integration.wildcards())
            .unwrap_or_default();
        Ok(load()?
            .into_iter()
            .map(|job| {
                let dns_name = dns.map(|dns| {
                    crate::dns::private_name(
                        &job.private_dns_label,
                        job.dns_region.as_deref(),
                        &dns.suffix,
                    )
                });
                let public_dns_name = public_zone.as_ref().map(|zone| {
                    crate::dns::public_name(&job.public_dns_label, job.dns_region.as_deref(), zone)
                });
                let private_ip = dns_name
                    .as_ref()
                    .and_then(|name| published.get(name))
                    .copied();
                let can_edit_dns = dns.is_some()
                    && job.deletion_state.is_none()
                    && job
                        .result
                        .as_ref()
                        .is_some_and(|result| result["private_mac"].is_string());
                let dns_alias_name = dns.and_then(|dns| {
                    job.dns_alias
                        .as_ref()
                        .map(|alias| format!("{alias}.private.{}", dns.suffix))
                });
                let managed_ssh = app.managed_ssh.is_some()
                    && job
                        .result
                        .as_ref()
                        .is_some_and(|result| result["ssh_host_key"].is_string());
                JobView {
                    managed_ssh,
                    can_edit_dns,
                    dns_alias_name,
                    dns_name,
                    public_dns_linked: public_dns_name
                        .as_ref()
                        .is_some_and(|name| linked.contains(name)),
                    public_dns_wildcard: public_zone.as_ref().is_some_and(|zone| {
                        job.dns_region.as_deref().is_some_and(|region| {
                            wildcards.contains(&crate::dns::public_name("*", Some(region), zone))
                        })
                    }),
                    public_dns_name,
                    private_ip,
                    job,
                }
            })
            .collect())
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    Ok(Json(views))
}

#[derive(Deserialize)]
struct DnsAlias {
    alias: Option<String>,
}

async fn set_dns_alias(
    State(app): State<App>,
    Path(id): Path<Uuid>,
    Json(input): Json<DnsAlias>,
) -> Result<StatusCode, ApiError> {
    if app.config.dns.is_none() {
        return Err((StatusCode::CONFLICT, "Private DNS is not configured."));
    }
    let alias = input
        .alias
        .map(|alias| alias.trim().to_owned())
        .filter(|alias| !alias.is_empty());
    if alias
        .as_ref()
        .is_some_and(|label| label.contains('.') || !vmotter_edge::valid_hostname(label))
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "Enter a single lowercase DNS label.",
        ));
    }
    if private_balancer_suffix(&app.config).is_some()
        && alias.as_deref().is_some_and(|name| name.starts_with("lb-"))
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "The lb- prefix is reserved for private load balancers.",
        ));
    }
    let changed = task::spawn_blocking(move || jobs::set_dns_alias(id, alias))
        .await
        .map_err(internal)?
        .map_err(|error| {
            if error
                .downcast_ref::<postgres::Error>()
                .and_then(postgres::Error::code)
                == Some(&postgres::error::SqlState::UNIQUE_VIOLATION)
            {
                (StatusCode::CONFLICT, "This DNS name is already assigned.")
            } else {
                internal(error)
            }
        })?;
    if changed {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err((
            StatusCode::NOT_FOUND,
            "No private NIC was found for that VM.",
        ))
    }
}

async fn create_job(
    State(app): State<App>,
    Json(input): Json<CreateRequest>,
) -> Result<Json<Job>, ApiError> {
    let private_dns = app.config.dns.is_some();
    if private_balancer_suffix(&app.config).is_some() && input.name.starts_with("lb-") {
        return Err((
            StatusCode::BAD_REQUEST,
            "The lb- prefix is reserved for private load balancers.",
        ));
    }
    let supports = |worker: &Worker| {
        worker.images.contains_key(&input.image)
            && (!private_dns || worker.network.is_some())
            && (!input.lan || (worker.network.is_some() && worker.lan_network.is_some()))
    };
    let known = match &input.host {
        Some(host) => app.config.workers.get(host).is_some_and(supports),
        None => app.config.workers.values().any(supports),
    };
    let defaults = VmSize::default();
    let size = VmSize {
        vcpus: input.vcpus.unwrap_or(defaults.vcpus),
        memory_mib: input.memory_mib.unwrap_or(defaults.memory_mib),
    };
    size.validate().map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            "Request at least 1 vCPU and 1 GiB of memory.",
        )
    })?;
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
    if input.public_http_port == Some(0) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Enter an HTTP port between 1 and 65535.",
        ));
    }
    let config = app.config.clone();
    let (enabled, default_port, public_zone) = task::spawn_blocking(move || -> Result<_> {
        let (enabled, default_port) = jobs::domain_settings()?;
        Ok((enabled, default_port, public_zone(&config)?))
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    if input.publish_http
        && (!enabled
            || public_zone.is_none()
            || public_zone != app.config.cloudflare_zone
            || !app.config.public_vm_https)
    {
        return Err((
            StatusCode::CONFLICT,
            "Configure HTTPS for the public VM namespace before publishing.",
        ));
    }
    let domains = jobs::LaunchDomains {
        public_zone,
        public_http_port: input
            .publish_http
            .then_some(input.public_http_port.unwrap_or(default_port)),
    };
    let job = task::spawn_blocking(move || {
        jobs::queue_sized(
            input.request_id,
            input.host.as_deref(),
            &input.name,
            &input.image,
            size,
            input.lan,
            domains,
        )
    })
    .await
    .map_err(internal)?
    .map_err(|error| {
        if error
            .downcast_ref::<postgres::Error>()
            .and_then(postgres::Error::code)
            == Some(&postgres::error::SqlState::UNIQUE_VIOLATION)
        {
            (
                StatusCode::CONFLICT,
                "The instance's private or public DNS name is already assigned.",
            )
        } else {
            internal(error)
        }
    })?;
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

async fn delete_instance(Path(id): Path<Uuid>) -> Result<StatusCode, ApiError> {
    if task::spawn_blocking(move || jobs::request_deletion(id))
        .await
        .map_err(internal)?
        .map_err(internal)?
    {
        Ok(StatusCode::ACCEPTED)
    } else {
        Err((StatusCode::NOT_FOUND, "Managed instance not found."))
    }
}

fn enqueue_deletion(app: App, id: Uuid) {
    if let Ok(permit) = app.slots.clone().try_acquire_owned() {
        let runtime = runtime::Handle::current();
        task::spawn_blocking(move || {
            let _permit = permit;
            if let Err(error) = jobs::dispatch_deletion(id, |job| {
                runtime.block_on(delete_on_worker(&app.config, job))
            }) {
                eprintln!("VMOtter could not dispatch deletion {id}: {error:#}");
            }
        });
    }
}

async fn delete_on_worker(config: &Config, job: &Job) -> Result<()> {
    let worker = config
        .workers
        .get(&job.host)
        .context("worker no longer configured")?;
    let id = job
        .result
        .as_ref()
        .and_then(|result| result["id"].as_str())
        .context("missing VM UUID")?;
    worker_command(
        config,
        worker,
        &[
            "delete",
            &job.name,
            "--uuid",
            id,
            "--storage",
            worker
                .storage
                .to_str()
                .context("invalid worker storage path")?,
        ],
        90,
    )
    .await?;
    Ok(())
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
            if let Err(error) = jobs::dispatch(id, |client, job| {
                if job.automatic && job.host == jobs::UNASSIGNED_WORKER {
                    let worker = runtime.block_on(choose_worker(
                        app.config.clone(),
                        &job.image,
                        job.size,
                        job.lan,
                    ))?;
                    jobs::assign_worker(client, job, worker)?;
                }
                let percent = jobs::worker_cpu_allocation(client, &job.host)?;
                let keys = app
                    .managed_ssh
                    .is_some()
                    .then(device_keys::snapshot)
                    .transpose()?;
                runtime.block_on(execute(&app, job, percent, keys.as_ref()))
            }) {
                eprintln!("VMOtter could not dispatch job {id}: {error:#}");
            }
        });
    }
}

async fn execute(
    app: &App,
    job: &Job,
    cpu_allocation_override: Option<u16>,
    device_keys: Option<&device_keys::Snapshot>,
) -> Result<Value> {
    let config = &app.config;
    let worker = config
        .workers
        .get(&job.host)
        .context("worker no longer configured")?;
    let image = worker
        .images
        .get(&job.image)
        .context("image no longer configured")?;
    let vcpus = job.size.vcpus.to_string();
    let memory_mib = job.size.memory_mib.to_string();
    let cpu_allocation_percent = cpu_allocation_override
        .unwrap_or(worker.cpu_allocation_percent)
        .to_string();
    let mut args = vec![
        "create",
        &job.name,
        "--image",
        image.to_str().context("invalid worker image path")?,
        "--storage",
        worker
            .storage
            .to_str()
            .context("invalid worker storage path")?,
        "--vcpus",
        &vcpus,
        "--memory-mib",
        &memory_mib,
        "--cpu-allocation-percent",
        &cpu_allocation_percent,
    ];
    let generation = device_keys.map(|keys| keys.generation.to_string());
    if let Some(network) = &worker.network {
        args.extend(["--network", network]);
        if let Some(ssh) = &app.managed_ssh {
            args.extend(["--ssh-user-ca", &ssh.public]);
            if let (Some(keys), Some(generation)) = (device_keys, &generation) {
                args.extend(["--ssh-key-generation", generation]);
                for key in &keys.public_keys {
                    args.extend(["--ssh-device-key", key]);
                }
            }
        }
    }
    if job.lan {
        let lan = worker
            .lan_network
            .as_deref()
            .context("worker has no configured LAN network")?;
        args.extend(["--lan-network", lan]);
    }
    let output = worker_command(config, worker, &args, 180).await?;
    let result: Value = serde_json::from_slice(&output).context("decode worker VM result")?;
    ensure!(
        result["id"]
            .as_str()
            .is_some_and(|id| Uuid::parse_str(id).is_ok()),
        "worker did not return a VM UUID"
    );
    Ok(result)
}

async fn worker_command(
    config: &Config,
    worker: &Worker,
    args: &[&str],
    seconds: u64,
) -> Result<Vec<u8>> {
    let binary = worker
        .binary
        .to_str()
        .context("invalid worker binary path")?;
    let mut argv = if worker.sudo {
        vec!["sudo", "-n", "--", binary]
    } else {
        vec![binary]
    };
    argv.extend_from_slice(args);
    let command = argv
        .into_iter()
        .map(|value| format!("'{}'", value.replace('\'', "'\"'\"'")))
        .collect::<Vec<_>>()
        .join(" ");
    let mut ssh = Command::new("ssh");
    if let Some(path) = &config.ssh_config {
        ssh.arg("-F").arg(path);
    }
    let output = timeout(
        Duration::from_secs(seconds),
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
    Ok(output.stdout)
}

#[derive(Deserialize)]
struct TerminalSize {
    rows: Option<u16>,
    cols: Option<u16>,
}

async fn ssh_target(app: &App, id: Uuid) -> Result<ssh::Target, ApiError> {
    let config = app.config.clone();
    task::spawn_blocking(move || {
        let not_ready = (
            StatusCode::CONFLICT,
            "Managed SSH is not ready for this instance.",
        );
        let job = jobs::get(id)
            .map_err(internal)?
            .ok_or((StatusCode::NOT_FOUND, "Instance not found."))?;
        let result = job
            .result
            .as_ref()
            .filter(|_| job.status == "succeeded" && job.deletion_state.is_none())
            .ok_or(not_ready)?;
        let id = result["id"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
            .ok_or(not_ready)?;
        let host_key = result["ssh_host_key"]
            .as_str()
            .and_then(|key| vmotter_worker::ed25519_key(key).ok())
            .ok_or(not_ready)?;
        let dns = config.dns.as_ref().ok_or(not_ready)?;
        let ip = dns
            .active_addresses()
            .map_err(internal)?
            .remove(&id)
            .ok_or(not_ready)?;
        Ok(ssh::Target { id, ip, host_key })
    })
    .await
    .map_err(internal)?
}

fn ssh_access(app: &App, headers: &HeaderMap) -> Result<Arc<ssh::Access>, ApiError> {
    if !auth::same_origin(headers) || !app.auth.accepts_session(headers) {
        return Err((StatusCode::FORBIDDEN, "A console session is required."));
    }
    app.managed_ssh
        .clone()
        .ok_or((StatusCode::SERVICE_UNAVAILABLE, "Managed SSH is disabled."))
}

async fn list_device_keys(State(app): State<App>) -> Result<Json<device_keys::Settings>, ApiError> {
    task::spawn_blocking(move || device_keys::settings(app.managed_ssh.is_some()))
        .await
        .map_err(internal)?
        .map(Json)
        .map_err(internal)
}

async fn register_device_key(
    State(app): State<App>,
    Json(input): Json<device_keys::RegisterRequest>,
) -> Result<StatusCode, ApiError> {
    if app.managed_ssh.is_none() {
        return Err((StatusCode::SERVICE_UNAVAILABLE, "Managed SSH is disabled."));
    }
    let name = input.name.trim().to_owned();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Use a device name of 1 to 64 characters.",
        ));
    }
    let public_key = vmotter_worker::device_public_key(&input.public_key).map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            "Use an Ed25519 or RSA public key (2048 to 8192 bits).",
        )
    })?;
    match task::spawn_blocking(move || device_keys::register(&name, &public_key))
        .await
        .map_err(internal)?
        .map_err(internal)?
    {
        device_keys::RegisterOutcome::Saved => Ok(StatusCode::NO_CONTENT),
        device_keys::RegisterOutcome::Duplicate => {
            Err((StatusCode::CONFLICT, "This SSH key is already registered."))
        }
        device_keys::RegisterOutcome::Full => Err((
            StatusCode::CONFLICT,
            "The device key limit has been reached.",
        )),
    }
}

async fn delete_device_key(Path(id): Path<Uuid>) -> Result<StatusCode, ApiError> {
    let removed = task::spawn_blocking(move || device_keys::remove(id))
        .await
        .map_err(internal)?
        .map_err(internal)?;
    if removed {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err((StatusCode::NOT_FOUND, "SSH key not found."))
    }
}

async fn sync_device_keys(app: &App) -> Result<()> {
    let access = app
        .managed_ssh
        .as_ref()
        .context("managed SSH is disabled")?;
    let config = app.config.clone();
    let work = task::spawn_blocking(move || {
        let snapshot = device_keys::snapshot()?;
        let pending = device_keys::pending(snapshot.generation)?;
        if pending.is_empty() {
            return Ok::<_, anyhow::Error>(None);
        }
        let addresses = config
            .dns
            .as_ref()
            .context("managed SSH requires private DHCP")?
            .active_addresses()?;
        Ok(Some((snapshot, pending, addresses)))
    })
    .await??;
    let Some((snapshot, pending, addresses)) = work else {
        return Ok(());
    };
    for entry in pending {
        let Ok(_permit) = access.slots.clone().try_acquire_owned() else {
            break;
        };
        let mut applied = None;
        if let Some(ip) = addresses.get(&entry.vm) {
            let target = ssh::Target {
                id: entry.vm,
                ip: *ip,
                host_key: entry.host_key,
            };
            match access
                .apply_device_keys(target, snapshot.generation, &snapshot.public_keys)
                .await
            {
                Ok(()) => applied = Some(snapshot.generation),
                Err(error) => eprintln!(
                    "VMOtter could not sync device keys to {}: {error:#}",
                    entry.job
                ),
            }
        }
        task::spawn_blocking(move || device_keys::record_attempt(entry.job, applied)).await??;
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SshCertificateRequest {
    public_key: String,
}

async fn ssh_certificate(
    State(app): State<App>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(request): Json<SshCertificateRequest>,
) -> Result<Json<Value>, ApiError> {
    let access = ssh_access(&app, &headers)?;
    let key = vmotter_worker::ed25519_key(&request.public_key).map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            "An Ed25519 public key is required.",
        )
    })?;
    let _permit = access
        .slots
        .try_acquire()
        .map_err(|_| (StatusCode::TOO_MANY_REQUESTS, "Too many SSH sessions."))?;
    let target = ssh_target(&app, id).await?;
    let certificate = access
        .certificate(&key, target.id)
        .await
        .map_err(internal)?;
    Ok(Json(serde_json::json!({
        "certificate": certificate,
        "host_key": target.host_key,
        "vm_id": target.id,
    })))
}

async fn ssh_transport(
    State(app): State<App>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Result<impl IntoResponse, ApiError> {
    let access = ssh_access(&app, &headers)?;
    let permit = access
        .slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| (StatusCode::TOO_MANY_REQUESTS, "Too many SSH sessions."))?;
    let target = ssh_target(&app, id).await?;
    Ok(upgrade
        .max_message_size(65536)
        .max_frame_size(65536)
        .on_upgrade(move |mut socket| async move {
            let _permit = permit;
            if let Err(error) = ssh::Access::transport(target, app.auth, headers, &mut socket).await
            {
                eprintln!("VMOtter SSH transport for {id}: {error:#}");
            }
        }))
}

async fn instance_ssh(
    State(app): State<App>,
    Path(id): Path<Uuid>,
    Query(size): Query<TerminalSize>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Result<impl IntoResponse, ApiError> {
    let access = ssh_access(&app, &headers)?;
    let permit = access
        .slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| (StatusCode::TOO_MANY_REQUESTS, "Too many SSH sessions."))?;
    let target = ssh_target(&app, id).await?;
    let size = (
        size.rows.unwrap_or(24).clamp(2, 300),
        size.cols.unwrap_or(80).clamp(10, 400),
    );
    Ok(upgrade
        .max_message_size(65536)
        .max_frame_size(65536)
        .on_upgrade(move |mut socket| async move {
            let _permit = permit;
            if let Err(error) = access
                .terminal(target, app.auth, headers, &mut socket, size)
                .await
            {
                eprintln!("VMOtter SSH session for {id}: {error:#}");
                let _ = timeout(
                    Duration::from_secs(2),
                    socket.send(Message::Close(Some(CloseFrame {
                        code: 1011,
                        reason: "SSH connection failed".into(),
                    }))),
                )
                .await;
            }
        }))
}
