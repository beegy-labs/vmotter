mod guest_network;
mod instance_history;
mod load_balancer_history;
mod monitoring;
mod project_access;
mod project_gateway;
mod project_internet;
mod telemetry;
mod worker_view;
use opentelemetry::trace::TracerProvider;
use crate::{
    auth::{self, Auth},
    cloudflare, device_keys,
    dns::DnsConfig,
    edge,
    jobs::{self, Job},
    ssh, templates, worker_cluster, worker_group, worker_releases, worker_rollout,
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

const SSH_WEBSOCKET_LIMIT: usize = 65_536;
const PROJECT_NAMESPACE: &str = "vmotter-project-default";

fn project_kubectl(kubectl: &FilePath, kubeconfig: &FilePath, request_seconds: u64) -> Command {
    let mut command = worker_cluster::kubernetes_command(kubectl, kubeconfig);
    command.arg(format!("--request-timeout={request_seconds}s"));
    command
}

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
    #[serde(default)]
    internal_only_gateway: Option<std::net::Ipv4Addr>,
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
    project_gateway: Option<project_gateway::Settings>,
    project_access: Option<project_access::Settings>,
    project_internet: Option<project_internet::Settings>,
    instance_history: Option<instance_history::Settings>,
    monitoring: Option<monitoring::Settings>,
    #[serde(default)]
    ssh_config: Option<PathBuf>,
    workers: BTreeMap<String, Worker>,
    #[serde(default)]
    worker_releases: worker_releases::Catalog,
    #[serde(default)]
    worker_cluster: Option<worker_cluster::Cluster>,
    kubernetes_edge: Option<String>,
    ssh_ingress: Option<std::net::Ipv4Addr>,
    #[serde(default)]
    ssh_ports: Vec<u16>,
    #[serde(default)]
    dns: Option<DnsConfig>,
    guest_network: Option<guest_network::Settings>,
    internet_probe_host: Option<String>,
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
    gateway_publication: Arc<crate::gateway_publication::Publication>,
    project_token_slot: Arc<Semaphore>,
    worker_grants: Arc<worker_view::Grants>,
    config: Arc<Config>,
    slots: Arc<Semaphore>,
    edge_token: Option<Arc<str>>,
    managed_ssh: Option<Arc<ssh::Access>>,
    cloudflare: Option<Arc<cloudflare::Integration>>,
    auth: Arc<Auth>,
}

impl App {
    fn worker_join_enabled(&self) -> bool {
        self.managed_ssh.is_some()
            && self
                .config
                .worker_cluster
                .as_ref()
                .is_some_and(worker_cluster::Cluster::can_join)
    }

    fn require_worker_join(&self) -> Result<(), ApiError> {
        if !self.worker_join_enabled() {
            return Err((
                StatusCode::CONFLICT,
                "Configure the Kubernetes worker cluster and managed SSH.",
            ));
        }
        Ok(())
    }

    fn gateway_dns(&self) -> Option<(Uuid, &crate::gateway_publication::Publication)> {
        self.config.project_gateway.as_ref()?.tunnel_id
            .map(|tunnel| (tunnel, self.gateway_publication.as_ref()))
    }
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
    template_id: Uuid,
    template_revision: i32,
    name: String,
    #[serde(default)]
    internal_only: bool,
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
    internal_only_available: bool,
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
    if let Some(settings) = &config.monitoring {
        settings.validate(&config)?;
    }
    if let Some(history) = &config.instance_history {
        history.validate()?;
    }
    if let Some(access) = &config.project_access {
        access.validate()?;
        ensure!(config.worker_cluster.is_some() && config.kubernetes_edge.is_some(), "project access requires a cluster and edge endpoint");
    }
    if let Some(internet) = &config.project_internet {
        internet.validate()?;
    }
    if let Some(gateway) = &config.project_gateway {
        gateway.validate()?;
        ensure!(
            config.worker_cluster.is_some() && config.dns.is_some() && edge_token.is_some(),
            "project Gateway requires the cluster, guest leases, and an edge credential"
        );
    }
    ensure!(!config.workers.is_empty(), "configure at least one worker");
    ensure!(
        !config.workers.contains_key(jobs::UNASSIGNED_WORKER),
        "auto is reserved for unassigned jobs"
    );
    for worker in config.workers.values() {
        validate_cpu_allocation_percent(worker.cpu_allocation_percent)
            .context("invalid worker CPU allocation")?;
        if let Some(gateway) = worker.internal_only_gateway {
            ensure!(
                gateway.is_private() && worker.network.is_some(),
                "internal-only workers need a private IPv4 gateway and a guest network"
            );
        }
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
    if let Some(network) = &config.guest_network {
        network.validate()?;
    }
    if let Some(host) = &config.internet_probe_host {
        ensure!(
            ssh::valid_probe_hostname(host),
            "internet_probe_host must be a DNS hostname"
        );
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
    if let Some(cluster) = &config.worker_cluster {
        cluster.validate()?;
        if let Some(host) = &cluster.preferred_host {
            ensure!(
                config
                    .workers
                    .get(host)
                    .is_some_and(|worker| worker.network.is_some()),
                "the preferred Kubernetes host must have a private guest network"
            );
        }
    }
    jobs::initialize()?;
    worker_releases::register(&config.worker_releases, |image| {
        config
            .workers
            .values()
            .any(|worker| worker.network.is_some() && worker.images.contains_key(image))
    })?;
    if let Some(image) = config
        .workers
        .values()
        .filter(|worker| config.dns.is_none() || worker.network.is_some())
        .flat_map(|worker| worker.images.keys())
        .min()
    {
        templates::seed(image)?;
    }
    if let Some(release) = config.worker_releases.values().next() {
        templates::seed_worker(&release.image)?;
    }
    let cloudflare = cloudflare::Integration::from_env()?.map(Arc::new);
    ensure!(
        config.project_gateway.as_ref().is_none_or(|gateway| gateway.tunnel_id.is_none())
            || cloudflare.is_some(),
        "Gateway DNS publication requires the Cloudflare credential key"
    );
    let auth = Arc::new(Auth::from_env()?);
    let app = App {
        gateway_publication: Arc::default(),
        project_token_slot: Arc::new(Semaphore::new(1)),
        worker_grants: Arc::default(),
        config: Arc::new(config),
        slots: Arc::new(Semaphore::new(1)),
        edge_token: edge_token.map(Arc::from),
        managed_ssh,
        cloudflare,
        auth: auth.clone(),
    };
    let telemetry = telemetry::provider();
    let tracer = telemetry.as_ref().map(|provider| provider.tracer("vmotter.http"));
    runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?
        .block_on(async {
            if app.config.instance_history.is_some() {
                task::spawn(instance_history::collect(app.clone()));
            }
            if app.config.instance_history.as_ref().is_some_and(|settings| settings.load_balancers) {
                task::spawn(load_balancer_history::flush(app.clone()));
            }
            if app.config.monitoring.is_some() {
                let config = app.config.clone();
                task::spawn(async move {
                    let mut interval = tokio::time::interval(Duration::from_secs(30));
                    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                    loop {
                        interval.tick().await;
                        monitoring::reconcile(config.clone()).await;
                    }
                });
            }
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
            if let Some(cluster) = app.config.worker_cluster.clone()
                .filter(|cluster| cluster.can_join() && app.managed_ssh.is_some())
            {
                let app = app.clone();
                task::spawn(async move {
                    let mut interval = tokio::time::interval(Duration::from_secs(15));
                    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                    loop {
                        interval.tick().await;
                        if let Err(error) = reconcile_worker_cluster(&app, &cluster).await {
                            eprintln!("VMOtter worker group: {error:#}");
                        }
                    }
                });
            }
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
                let publication = app.gateway_publication.clone();
                task::spawn(async move {
                    let mut interval = tokio::time::interval(Duration::from_secs(30));
                    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                    loop {
                        interval.tick().await;
                        let cloudflare = cloudflare.clone();
                        let config = config.clone();
                        let publication = publication.clone();
                        match task::spawn_blocking(move || {
                            let gateway = config.project_gateway.as_ref().and_then(|settings| settings.tunnel_id)
                                .map(|tunnel| (tunnel, publication.as_ref()));
                            cloudflare.sync(config.dns.as_ref(), gateway)
                        }).await {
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
                .route("/instances", get(list_instances))
                .route("/network-targets", get(network_targets))
                .route("/instances/{id}/metrics", get(instance_metrics))
                .route("/instances/{id}/history", get(instance_history::history))
                .route("/worker-cluster", get(worker_cluster_status))
                .route("/kubernetes/connectivity", get(project_gateway::diagnostics))
                .route("/settings/domains", get(domain_settings));
            let management = Router::new()
                .route("/settings/guest-network", get(guest_network::status).put(guest_network::register))
                .route("/monitoring", get(monitoring::get_status).put(monitoring::set_desired))
                .route("/kubernetes/overview", get(kubernetes_overview))
                .route("/jobs", get(list_jobs))
                .route("/jobs/{id}/run", post(retry_job))
                .route("/settings/worker-releases", get(list_worker_releases))
                .route("/settings/templates", get(list_all_templates).post(create_template))
                .route("/settings/templates/{id}", axum::routing::put(update_template))
                .route("/edge", get(edge_state).put(save_edge_policy))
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
                .route("/kubernetes/worker-token",post(worker_view::issue))
                .route("/worker-templates",get(list_worker_templates))
                .route("/kubernetes/kubeconfig", post(kubeconfig))
                .route("/kubernetes/project/kubeconfig", post(project_access::download))
                .route("/kubernetes/project/internet", get(project_internet::status).put(project_internet::change))
                .route("/instances/{id}/ssh/authentication", axum::routing::put(set_guest_authentication))
                .route("/worker-groups", get(list_groups))
                .route("/worker-group", get(get_worker_group).put(set_worker_group))
                .route("/worker-group/upgrade-plan", get(worker_upgrade_plan))
                .route("/worker-group/rollout", get(get_worker_rollout).post(start_worker_rollout))
                .route("/worker-group/rollout/{id}/resume", post(resume_worker_rollout))
                .route("/load-balancers", get(list_load_balancers).post(create_load_balancer))
                .route("/load-balancers/traffic", get(load_balancer_traffic))
                .route("/load-balancers/{id}/history", get(load_balancer_history::history))
                .route(
                    "/load-balancers/{name}",
                    axum::routing::put(save_load_balancer).delete(delete_load_balancer),
                )
                .route("/jobs", post(create_job))
                .route("/templates", get(list_enabled_templates))
                .route("/account/ssh-keys", get(list_device_keys).post(register_device_key))
                .route("/account/ssh-keys/{id}", axum::routing::delete(delete_device_key))
                .route("/instances/{id}/ssh", get(instance_ssh))
                .route("/instances/{id}/internet-check", post(guest_network::check_instance))
                .route("/instances/{id}/ssh/certificate", post(ssh_certificate))
                .route("/instances/{id}/ssh/transport", get(ssh_transport))
                .route("/instances/{id}", axum::routing::delete(delete_instance))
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
                let api = shared.clone().merge(api);
                let api = match &tracer {
                    Some(tracer) => api.route_layer(from_fn_with_state(tracer.clone(), telemetry::trace_request)),
                    None => api,
                };
                dashboard_routes.clone()
                    .nest("/api", api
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
                let console = build_dashboard(workloads, "console").route("/kube-workers/{*path}",get(worker_view::read).with_state(app.clone()));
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
    let valid = app
        .edge_token
        .as_ref()
        .is_some_and(|token| auth::matches_bearer(headers, token));
    if !valid {
        return Err((StatusCode::UNAUTHORIZED, "Invalid edge credential."));
    }
    Ok(())
}

async fn edge_state(
    State(app): State<App>,
) -> Result<([(&'static str, &'static str); 1], Json<Value>), ApiError> {
    let mut value = task::spawn_blocking(edge::state)
        .await
        .map_err(internal)?
        .map_err(internal)?;
    value["ssh_ports"] = serde_json::json!(app.config.ssh_ports);
    value["ssh_ingress"] = serde_json::json!(app.config.ssh_ingress);
    value["kubernetes_edge"] = serde_json::json!(app.config.kubernetes_edge);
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

async fn load_balancer_traffic() -> Result<Json<Option<vmotter_edge::Traffic>>, ApiError> {
    task::spawn_blocking(edge::load_balancer_traffic)
        .await
        .map_err(internal)?
        .map(Json)
        .map_err(internal)
}

async fn list_load_balancers() -> Result<Json<Vec<edge::LoadBalancerView>>, ApiError> {
    task::spawn_blocking(edge::list_load_balancers)
        .await
        .map_err(internal)?
        .map(Json)
        .map_err(internal)
}

async fn save_load_balancer(
    State(app): State<App>,
    Path(name): Path<String>,
    Json(input): Json<LoadBalancerRequest>,
) -> Result<StatusCode, ApiError> {
    write_load_balancer(&app, &name, input, false).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn create_load_balancer(
    State(app): State<App>,
    Json(input): Json<LoadBalancerRequest>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (name, _) = crate::dns::new_labels();
    let hostname = write_load_balancer(&app, &name, input, true).await?;
    Ok((StatusCode::CREATED, Json(serde_json::json!({ "hostname": hostname }))))
}

async fn write_load_balancer(
    app: &App,
    name: &str,
    input: LoadBalancerRequest,
    create: bool,
) -> Result<String, ApiError> {
    let hostname = load_balancer_hostname(&app.config, name)?;
    let stored_hostname = hostname.clone();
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
            stored_hostname,
            input.targets,
            create,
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
            "Could not save the load balancer. Check its target VMs.",
        )
    })?;
    Ok(hostname)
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
    let archive = headers.get("x-vmotter-traffic-windows").is_some_and(|value| value == "1")
        && app.config.instance_history.as_ref().is_some_and(|settings| settings.load_balancers);
    let supports_gateway = headers.get("x-vmotter-gateway-validity").is_some_and(|value| value == "1");
    let observed_at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(internal)?.as_secs();
    let config = Arc::clone(&app.config);
    let (generation, desired, identities, leases) = task::spawn_blocking(move || -> Result<_> {
        let (generation, desired, identities) = if archive {
            edge::policy_with_identities()?
        } else {
            let (generation, desired) = edge::policy()?;
            (generation, desired, Default::default())
        };
        let leases = config.dns.as_ref()
            .map(DnsConfig::active_leases).transpose()?.unwrap_or_default();
        Ok((generation, desired, identities, leases))
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    let addresses = leases.iter().map(|(id, lease)| (*id, lease.address)).collect();
    let mut policy = desired.resolve(&addresses, private_balancer_suffix(&app.config));
    for pool in &mut policy.load_balancers {
        pool.resource_id = identities.get(&pool.hostname).copied();
    }
    let mut gateway_offer = None;
    if supports_gateway {
        match project_gateway::routes(&app, &leases, observed_at).await {
            Ok(routes) => {
                let manual_count = policy.load_balancers.len();
                desired.merge_gateway_routes(&mut policy, routes);
                if app.config.project_gateway.is_some() {
                    gateway_offer = Some(app.gateway_publication.offer(
                        generation, observed_at, &policy.load_balancers[manual_count..],
                    ));
                }
            }
            Err(error) => eprintln!("VMOtter project Gateway: {error:#}"),
        }
    }
    let policy = vmotter_edge::Snapshot { generation, policy, gateway_offer };
    Ok(([("cache-control", "no-store")], Json(policy)))
}

async fn edge_report(
    State(app): State<App>,
    headers: HeaderMap,
    Json(status): Json<vmotter_edge::Status>,
) -> Result<StatusCode, ApiError> {
    require_edge_token(&app, &headers)?;
    task::spawn_blocking(move || {
        let archive = app.config.instance_history.as_ref().is_some_and(|settings| settings.load_balancers);
        let (offer, generation, applied) = (status.gateway_offer, status.generation, status.applied);
        let updated = edge::report(status, archive, private_balancer_suffix(&app.config))?;
        if updated && let Some(offer) = offer {
            app.gateway_publication.acknowledge(offer, generation, applied);
        }
        Ok::<_, anyhow::Error>(())
    })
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
    let integration = app.cloudflare.clone().ok_or((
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
        if let Err(error) = reconciler.sync(app.config.dns.as_ref(), app.gateway_dns()) {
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
            internal_only_available: app.config.workers.values().any(|worker| {
                worker.network.is_some() && worker.internal_only_gateway.is_some()
            }),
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
            && let Err(error) = integration.sync(app.config.dns.as_ref(), app.gateway_dns())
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
    read_capacities(app.config, None, false, false)
        .await
        .map(Json)
        .map_err(internal)
}

async fn read_capacities(
    config: Arc<Config>,
    image: Option<&str>,
    lan: bool,
    internal_only: bool,
) -> Result<Vec<WorkerCapacity>> {
    let overrides = task::spawn_blocking(jobs::worker_cpu_allocations).await??;
    let mut probes = tokio::task::JoinSet::new();
    for (name, worker) in &config.workers {
        if image.is_some_and(|image| {
            !worker.images.contains_key(image) || (config.dns.is_some() && worker.network.is_none())
        }) || (lan && !(worker.lan_network.is_some() && worker.network.is_some()))
            || (internal_only && (worker.network.is_none() || worker.internal_only_gateway.is_none()))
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
    internal_only: bool,
    preferred_host: Option<&str>,
    previous_host: Option<&str>,
    placements: &std::collections::BTreeMap<String, i64>,
    monitoring: bool,
) -> Result<String> {
    let mut candidates = Vec::new();
    for worker in read_capacities(config.clone(), Some(image), lan, internal_only).await? {
        let Some(capacity) = worker.capacity.filter(|capacity| capacity.fits(size)) else {
            continue;
        };
        if monitoring && check_monitoring_storage(&config, &config.workers[&worker.name], size).await.is_err() {
            continue;
        }
        candidates.push((worker.name, capacity));
    }
    candidates.into_iter().max_by(|(name_a, a), (name_b, b)| {
            (
                std::cmp::Reverse(placements.get(name_a).copied().unwrap_or(0)),
                previous_host != Some(name_a.as_str()),
                preferred_host == Some(name_a.as_str()),
                a.available_memory_mib,
                a.available_vcpus,
                std::cmp::Reverse(name_a),
            )
                .cmp(&(
                    std::cmp::Reverse(placements.get(name_b).copied().unwrap_or(0)),
                    previous_host != Some(name_b.as_str()),
                    preferred_host == Some(name_b.as_str()),
                    b.available_memory_mib,
                    b.available_vcpus,
                    std::cmp::Reverse(name_b),
                ))
        })
        .map(|(name, _)| name)
        .with_context(|| if monitoring { "No reachable worker has the monitoring image and enough available vCPU, memory, and disk space." } else { "No reachable worker has the selected image and enough available vCPU and memory." })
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

#[derive(Deserialize)]
struct InstanceQuery {
    #[serde(default)]
    include_launches: bool,
}

async fn list_instances(
    State(app): State<App>,
    Query(query): Query<InstanceQuery>,
) -> Result<Json<Vec<JobView>>, ApiError> {
    let mut views = job_views(
        app,
        if query.include_launches {
            jobs::list_console_instances
        } else {
            jobs::list_instances
        },
    )
    .await?;
    views
        .0
        .retain(|view| view.job.worker_release_id.is_none() && view.job.worker_group_id.is_none());
    Ok(views)
}

async fn network_targets(State(app): State<App>) -> Result<Json<Vec<JobView>>, ApiError> {
    job_views(app, jobs::list_instances).await
}

async fn instance_metrics(
    State(app): State<App>,
    Path(id): Path<Uuid>,
) -> Result<
    (
        [(&'static str, &'static str); 1],
        Json<vmotter_worker::InstanceMetrics>,
    ),
    ApiError,
> {
    let unavailable = (StatusCode::NOT_FOUND, "Instance metrics are unavailable.");
    let job = task::spawn_blocking(move || jobs::get(id))
        .await
        .map_err(internal)?
        .map_err(internal)?
        .filter(|job| job.monitoring_slot.is_none() && job.status == "succeeded" && job.deletion_state.is_none())
        .ok_or(unavailable)?;
    let vm = instance_uuid(&job).ok_or(unavailable)?;
    if !app.config.workers.contains_key(&job.host) {
        return Err(unavailable);
    }
    let metrics = sample_instance(&app.config, &job, vm)
        .await
    .map_err(|error| {
        eprintln!("VMOtter instance metrics: {error:#}");
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "Instance metrics are temporarily unavailable.",
        )
    })?;
    Ok(([("cache-control", "no-store")], Json(metrics)))
}

fn instance_uuid(job: &Job) -> Option<Uuid> {
    job.result.as_ref()
        .and_then(|data| data["id"].as_str())
        .and_then(|id| Uuid::parse_str(id).ok())
}

async fn sample_instance(config: &Config, job: &Job, vm: Uuid) -> Result<vmotter_worker::InstanceMetrics> {
    let worker = config.workers.get(&job.host).context("instance host is not configured")?;
    let stdout = worker_command(config, worker, &["instance-metrics", &vm.to_string()], 10).await?;
    serde_json::from_slice(&stdout).context("decode instance metrics")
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
                let public_dns_name = public_zone.as_ref().filter(|_| !job.internal_only).map(|zone| {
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
        .map_err(|error| unique_conflict(error, "This DNS name is already assigned."))?;
    if changed {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err((
            StatusCode::NOT_FOUND,
            "No private NIC was found for that VM.",
        ))
    }
}

fn unique_conflict(error: anyhow::Error, message: &'static str) -> ApiError {
    if error.downcast_ref::<postgres::Error>().and_then(postgres::Error::code)
        == Some(&postgres::error::SqlState::UNIQUE_VIOLATION)
    {
        (StatusCode::CONFLICT, message)
    } else {
        internal(error)
    }
}

fn supports_image(config: &Config, image: &str) -> bool {
    config.workers.values().any(|worker| {
        worker.images.contains_key(image) && (config.dns.is_none() || worker.network.is_some())
    })
}

async fn worker_cluster_status(State(app): State<App>) -> Json<Value> {
    let Some(cluster) = &app.config.worker_cluster else {
        return Json(serde_json::json!({ "configured": false, "worker_join_enabled": false }));
    };
    let version = cluster
        .version()
        .await
        .inspect_err(|error| eprintln!("VMOtter Kubernetes worker cluster: {error:#}"))
        .ok();
    let mut status = serde_json::json!({
        "configured": true,
        "worker_join_enabled": app.worker_join_enabled(),
        "endpoint": app.config.kubernetes_edge,
        "project_access": app.config.project_access.is_some(),
        "reachable": version.is_some(),
        "node_pool": cluster.node_pool,
    });
    if let Some(version) = version {
        status["version"] = serde_json::json!(version.git_version);
    }
    Json(status)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DesiredWorkerGroup {
    release_id: String,
    template_id: Uuid,
    template_revision: i32,
    desired_count: i32,
}

async fn reconcile_worker_cluster(app: &App, cluster: &worker_cluster::Cluster) -> Result<()> {
    let version = cluster.version().await?;
    if !cluster.control_plane_finalized(&version).await? {
        task::spawn_blocking(worker_rollout::wait_for_finalized_control_plane).await??;
        return Ok(());
    }
    cluster.check_pool().await?;
    let jobs = task::spawn_blocking(worker_group::provisioned).await??;
    let runtime = runtime::Handle::current();
    for job in jobs {
        let app = app.clone();
        let cluster = cluster.clone();
        let runtime = runtime.clone();
        let version = version.git_version.clone();
        task::spawn_blocking(move || -> Result<()> {
            let mut db = jobs::connect()?;
            let locked: bool = db
                .query_one(
                    "SELECT pg_try_advisory_lock(hashtextextended($1, 91571))",
                    &[&job.id.to_string()],
                )?
                .get(0);
            if !locked {
                return Ok(());
            }
            let Some(job) = db
                .query_opt(
                    "SELECT * FROM vmotter.jobs WHERE id = $1 AND worker_release_id IS NOT NULL
                 AND status = 'succeeded' AND deletion_state IS NULL",
                    &[&job.id],
                )?
                .map(Job::from)
            else {
                return Ok(());
            };
            let member =
                runtime.block_on(reconcile_worker_membership(&app, &cluster, &job, &version));
            match member {
                Ok(Some(member)) => worker_group::record_membership(
                    &mut db,
                    job.id,
                    Some(&member.uid),
                    member.ready,
                    None,
                ),
                Ok(None) => worker_group::record_membership(&mut db, job.id, None, false, None),
                Err(error) => worker_group::record_membership(
                    &mut db,
                    job.id,
                    None,
                    false,
                    Some(&error.to_string()),
                ),
            }
        })
        .await??;
    }
    let retirement_cluster = cluster.clone();
    let retirement_app = app.clone();
    task::spawn_blocking(move || -> Result<()> {
        let mut db = jobs::connect()?;
        let locked: bool = db
            .query_one("SELECT pg_try_advisory_lock(197011, 4)", &[])?
            .get(0);
        if !locked {
            return Ok(());
        }
        if let Some((old, replacement)) = worker_rollout::pending_retirement(&mut db)? {
            let result = (|| -> Result<bool> {
                let uid = old
                    .worker_node_uid
                    .as_deref()
                    .context("missing previous worker Node UID")?;
                let vm = old
                    .result
                    .as_ref()
                    .and_then(|result| result["id"].as_str())
                    .context("missing previous worker VM UUID")?
                    .parse::<Uuid>()?;
                if old.deletion_state.as_deref() == Some("deleted") {
                    runtime.block_on(retirement_cluster.remove_node(&old.name, vm, uid))?;
                    return Ok(true);
                }
                let new_job = jobs::get(replacement)?.context("missing replacement worker")?;
                let new_vm = new_job
                    .result
                    .as_ref()
                    .and_then(|result| result["id"].as_str())
                    .context("missing replacement worker VM UUID")?
                    .parse::<Uuid>()?;
                let member = runtime.block_on(retirement_cluster.member(
                    &new_job.name,
                    new_vm,
                    new_job.worker_node_uid.as_deref(),
                ))?;
                ensure!(
                    member.is_some_and(|member| member.ready),
                    "replacement worker is not ready"
                );
                let planned = edge::planned_handoffs(vm, new_vm)?;
                if !planned.is_empty() {
                    runtime.block_on(probe_load_balancer_replacement(
                        &retirement_app,
                        replacement,
                        new_vm,
                        &planned,
                    ))?;
                }
                runtime.block_on(retirement_cluster.drain(&old.name, vm, uid))?;
                if !planned.is_empty() {
                    runtime.block_on(probe_load_balancer_replacement(
                        &retirement_app,
                        replacement,
                        new_vm,
                        &planned,
                    ))?;
                }
                worker_rollout::queue_retirement(&mut db, &old, vm, new_vm, &planned)?;
                Ok(false)
            })();
            match result {
                Ok(removed) => worker_rollout::record_retirement(&mut db, old.id, removed, None)?,
                Err(error) => worker_rollout::record_retirement(
                    &mut db,
                    old.id,
                    false,
                    Some(&error.to_string()),
                )?,
            }
        }
        Ok(())
    })
    .await??;
    let config = app.config.clone();
    task::spawn_blocking(move || {
        worker_rollout::advance(&config.worker_releases, &version.git_version)?;
        worker_group::reconcile(&config.worker_releases, |release| {
            release.supports_server(&version.git_version)
        })
    })
    .await??;
    Ok(())
}

async fn probe_load_balancer_replacement(
    app: &App,
    replacement: Uuid,
    vm: Uuid,
    handoffs: &[edge::LoadBalancerHandoff],
) -> Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let target = ssh_target(app, replacement)
        .await
        .map_err(|(_, message)| anyhow::anyhow!(message))?;
    ensure!(target.id == vm, "replacement worker VM identity changed");
    let suffix = private_balancer_suffix(&app.config);
    for handoff in handoffs {
        for (hostname, port) in handoff.probe_hosts(suffix) {
            let probe = async {
                let mut stream = tokio::net::TcpStream::connect((target.ip, port)).await?;
                stream
                    .write_all(
                        format!("GET / HTTP/1.1\r\nHost: {hostname}\r\nConnection: close\r\n\r\n")
                            .as_bytes(),
                    )
                    .await?;
                let mut status = [0; 12];
                stream.read_exact(&mut status).await?;
                ensure!(
                    (status.starts_with(b"HTTP/1.1 ") || status.starts_with(b"HTTP/1.0 "))
                        && matches!(status[9], b'2' | b'3')
                        && status[10..].iter().all(u8::is_ascii_digit),
                    "replacement backend did not return a successful HTTP response"
                );
                Ok::<_, anyhow::Error>(())
            };
            timeout(Duration::from_secs(4), probe)
                .await
                .with_context(|| format!("waiting for replacement service {hostname}:{port}"))?
                .with_context(|| format!("replacement service {hostname}:{port} is unavailable"))?;
        }
    }
    Ok(())
}

async fn reconcile_worker_membership(
    app: &App,
    cluster: &worker_cluster::Cluster,
    job: &Job,
    version: &str,
) -> Result<Option<worker_cluster::Member>> {
    let vm = job
        .result
        .as_ref()
        .and_then(|result| result["id"].as_str())
        .and_then(|id| Uuid::parse_str(id).ok())
        .context("managed worker VM has no stable identity")?;
    if job.worker_node_uid.is_none() {
        cluster.prepare_worker(&job.name, vm).await?;
    }
    if let Some(member) = cluster
        .group_member(
            &job.name,
            vm,
            job.worker_node_uid.as_deref(),
            job.worker_group_id.as_deref(),
        )
        .await?
    {
        return Ok(Some(member));
    }
    let release = job
        .worker_release_id
        .as_ref()
        .and_then(|id| app.config.worker_releases.get(id))
        .context("worker release is unavailable")?;
    ensure!(
        release.supports_server(version),
        "waiting for a compatible Kubernetes API version"
    );
    let target = ssh_target(app, job.id)
        .await
        .map_err(|(_, message)| anyhow::anyhow!(message))?;
    ensure!(target.id == vm, "managed worker VM identity changed");
    let access = app
        .managed_ssh
        .as_ref()
        .context("managed SSH is not configured")?;
    let _permit = access.slots.clone().acquire_owned().await?;
    let node_ip = if let Some(tailnet) = cluster.tailnet() {
        let ip = match access.worker_tailnet_ip(&target).await? {
            Some(ip) => ip,
            None => {
                let key = tailnet.auth_key(&job.name, vm).await?;
                access
                    .enroll_worker_tailnet(&target, &job.name, &tailnet.login_server, &key)
                    .await?;
                access
                    .worker_tailnet_ip(&target)
                    .await?
                    .context("worker tailnet address is not ready")?
            }
        };
        Some(ip)
    } else if let Some(interface) = &cluster.node_ip_interface {
        Some(access.worker_node_ip(&target, interface).await?)
    } else {
        None
    };
    let config = cluster.join_config(&job.name, vm, node_ip).await?;
    access.join_worker(&target, &config).await?;
    cluster.member(&job.name, vm, None).await
}

#[derive(Deserialize)]
struct GroupQuery {
    group: Option<String>,
    #[serde(default)]
    create: bool,
}
impl GroupQuery {
    fn name(self) -> Result<String, ApiError> {
        let name = self.group.unwrap_or_else(|| "default".into());
        if name.len() > 63 || name.contains('.') || !vmotter_edge::valid_hostname(&name) {
            return Err((StatusCode::BAD_REQUEST, "Invalid worker group name."));
        }
        Ok(name)
    }
}

async fn list_groups() -> Result<Json<Vec<Value>>, ApiError> {
    task::spawn_blocking(worker_group::list)
        .await
        .map_err(internal)?
        .map(Json)
        .map_err(internal)
}

async fn get_worker_group(
    State(app): State<App>,
    Query(query): Query<GroupQuery>,
) -> Result<Json<Value>, ApiError> {
    let name = query.name()?;
    let group = task::spawn_blocking(move || worker_group::status(&name))
        .await
        .map_err(internal)?
        .map_err(internal)?;
    let releases: &worker_releases::Catalog = &app.config.worker_releases;
    let upgrade_targets = group
        .group
        .as_ref()
        .map(|current| {
            releases
                .keys()
                .filter(|candidate| {
                    worker_releases::rollout_stages(releases, &current.release_id, candidate)
                        .is_ok_and(|stages| !stages.is_empty())
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Ok(Json(serde_json::json!({
        "state": group,
        "releases": releases,
        "upgrade_targets": upgrade_targets,
        "configured": app.worker_join_enabled(),
    })))
}

#[derive(Deserialize)]
struct WorkerUpgradeTarget {
    release_id: String,
}

async fn get_worker_rollout(
    Query(query): Query<GroupQuery>,
) -> Result<Json<Option<worker_rollout::Rollout>>, ApiError> {
    let name = query.name()?;
    task::spawn_blocking(move || worker_rollout::latest(&name))
        .await
        .map_err(internal)?
        .map(Json)
        .map_err(internal)
}

async fn resume_worker_rollout(Path(id): Path<Uuid>) -> Result<StatusCode, ApiError> {
    if task::spawn_blocking(move || worker_rollout::resume(id))
        .await
        .map_err(internal)?
        .map_err(internal)?
    {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err((StatusCode::NOT_FOUND, "Active worker update not found."))
    }
}

async fn start_worker_rollout(
    State(app): State<App>,
    Query(query): Query<GroupQuery>,
    Json(target): Json<WorkerUpgradeTarget>,
) -> Result<Json<worker_rollout::Rollout>, ApiError> {
    app.require_worker_join()?;
    let config = app.config.clone();
    let name = query.name()?;
    task::spawn_blocking(move || {
        worker_rollout::start(&config.worker_releases, &target.release_id, &name)
    })
    .await
    .map_err(internal)?
    .map(Json)
    .map_err(|error| {
        eprintln!("VMOtter worker rollout: {error:#}");
        (
            StatusCode::CONFLICT,
            "Check worker readiness and the available upgrade path.",
        )
    })
}

async fn worker_upgrade_plan(
    State(app): State<App>,
    Query(target): Query<WorkerUpgradeTarget>,
    Query(query): Query<GroupQuery>,
) -> Result<Json<Vec<String>>, ApiError> {
    let name = query.name()?;
    let state = task::spawn_blocking(move || worker_group::status(&name))
        .await
        .map_err(internal)?
        .map_err(internal)?;
    let group = state
        .group
        .ok_or((StatusCode::CONFLICT, "Configure the worker group first."))?;
    worker_releases::rollout_stages(
        &app.config.worker_releases,
        &group.release_id,
        &target.release_id,
    )
    .map(Json)
    .map_err(|error| {
        eprintln!("VMOtter worker upgrade plan: {error:#}");
        (
            StatusCode::CONFLICT,
            "Publish a compatible worker release for each version along the update path.",
        )
    })
}

async fn set_worker_group(
    State(app): State<App>,
    Query(query): Query<GroupQuery>,
    Json(input): Json<DesiredWorkerGroup>,
) -> Result<StatusCode, ApiError> {
    app.require_worker_join()?;
    let create = query.create;
    let name = query.name()?;
    if input.desired_count < 0 || (create && input.desired_count == 0) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Choose a published worker release and a valid node count.",
        ));
    }
    let image = app
        .config
        .worker_releases
        .get(&input.release_id)
        .ok_or((
            StatusCode::BAD_REQUEST,
            "Choose a published worker release.",
        ))?
        .image
        .clone();
    let applied = task::spawn_blocking(move || {
        worker_group::set_desired(
            &name,
            create,
            &input.release_id,
            &image,
            input.template_id,
            input.template_revision,
            input.desired_count,
        )
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    if !applied {
        return Err((
            StatusCode::CONFLICT,
            "Check the selected template revision. Worker removal and release changes require a rollout.",
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn list_worker_releases(State(app): State<App>) -> Json<worker_releases::Catalog> {
    Json(app.config.worker_releases.clone())
}

async fn list_all_templates() -> Result<Json<Vec<templates::Template>>, ApiError> {
    let list = task::spawn_blocking(|| templates::list(true))
        .await
        .map_err(internal)?;
    Ok(Json(list.map_err(internal)?))
}

fn monitoring_image(config: &Config, image: &str) -> bool {
    config.monitoring.as_ref().is_some_and(|settings| settings.reserves(image))
}

fn worker_image(config: &Config, image: &str) -> bool {
    config
        .worker_releases
        .values()
        .any(|release| release.image == image)
}
async fn list_worker_templates(
    State(app): State<App>,
) -> Result<Json<Vec<templates::Template>>, ApiError> {
    scoped_templates(app, true).await
}
async fn list_enabled_templates(
    State(app): State<App>,
) -> Result<Json<Vec<templates::Template>>, ApiError> {
    scoped_templates(app, false).await
}
async fn scoped_templates(
    app: App,
    workers: bool,
) -> Result<Json<Vec<templates::Template>>, ApiError> {
    let list = task::spawn_blocking(|| templates::list(false))
        .await
        .map_err(internal)?;
    Ok(Json(
        list.map_err(internal)?
            .into_iter()
            .filter(|template| {
                supports_image(&app.config, &template.image)
                    && worker_image(&app.config, &template.image) == workers
                    && !monitoring_image(&app.config, &template.image)
            })
            .collect(),
    ))
}

async fn create_template(
    State(app): State<App>,
    Json(input): Json<templates::TemplateInput>,
) -> Result<Json<templates::Template>, ApiError> {
    save_template(&app.config, None, input).await
}

async fn update_template(
    State(app): State<App>,
    Path(id): Path<Uuid>,
    Json(input): Json<templates::TemplateInput>,
) -> Result<Json<templates::Template>, ApiError> {
    save_template(&app.config, Some(id), input).await
}

async fn save_template(
    config: &Config,
    id: Option<Uuid>,
    mut input: templates::TemplateInput,
) -> Result<Json<templates::Template>, ApiError> {
    input.name = input.name.trim().to_owned();
    let size = VmSize {
        vcpus: input.vcpus,
        memory_mib: input.memory_mib,
        root_disk_gib: input.root_disk_gib,
        data_disk_gib: input.data_disk_gib,
    };
    if input.name.is_empty()
        || input.name.chars().count() > 48
        || input.name.chars().any(char::is_control)
        || size.validate().is_err()
        || !input.memory_mib.is_multiple_of(1024)
        || (input.enabled && !supports_image(config, &input.image))
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "Enter a template name, a supported image, and valid CPU, memory, and disk values.",
        ));
    }
    let template = task::spawn_blocking(move || templates::save(id, input))
        .await
        .map_err(internal)?
        .map_err(|error| unique_conflict(error, "A template with this name already exists."))?
        .ok_or((StatusCode::NOT_FOUND, "Instance template not found."))?;
    Ok(Json(template))
}

async fn create_job(
    State(app): State<App>,
    Json(input): Json<CreateRequest>,
) -> Result<Json<Job>, ApiError> {
    let request_id = input.request_id;
    let previous = task::spawn_blocking(move || jobs::get_by_request(request_id))
        .await
        .map_err(internal)?
        .map_err(internal)?;
    if let Some(job) = previous {
        if job.template_id != Some(input.template_id)
            || job.name != input.name
            || job.internal_only != input.internal_only
            || job.public_http_port.is_some() != input.publish_http
            || (input.publish_http
                && input.public_http_port.is_some()
                && job.public_http_port != input.public_http_port.map(i32::from))
        {
            return Err((
                StatusCode::CONFLICT,
                "This request already created a different instance.",
            ));
        }
        enqueue(app, &job);
        return Ok(Json(job));
    }
    if private_balancer_suffix(&app.config).is_some() && input.name.starts_with("lb-") {
        return Err((
            StatusCode::BAD_REQUEST,
            "The lb- prefix is reserved for private load balancers.",
        ));
    }
    let template_id = input.template_id;
    let template = task::spawn_blocking(move || templates::get(template_id))
        .await
        .map_err(internal)?
        .map_err(internal)?
        .filter(|template| {
            template.enabled
                && !worker_image(&app.config, &template.image)
                && !monitoring_image(&app.config, &template.image)
                && supports_image(&app.config, &template.image)
        })
        .ok_or((
            StatusCode::CONFLICT,
            "This template is no longer available. Refresh the template list.",
        ))?;
    if template.revision != input.template_revision {
        return Err((
            StatusCode::CONFLICT,
            "This template changed. Refresh the template list.",
        ));
    }
    if input.internal_only && (input.publish_http || !app.config.workers.values().any(|worker| {
        worker.network.is_some()
            && worker.internal_only_gateway.is_some()
            && worker.images.contains_key(&template.image)
    })) {
        return Err((
            StatusCode::CONFLICT,
            "Internal-only VMs require a compatible worker and cannot publish public HTTPS.",
        ));
    }
    let valid_name = input.name.starts_with(|c: char| c.is_ascii_lowercase())
        && input.name.len() <= 41
        && input
            .name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-');
    if !valid_name || input.name.ends_with('-') {
        return Err((StatusCode::BAD_REQUEST, "Enter a valid VM name."));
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
    let options = jobs::LaunchOptions {
        lan: false,
        internal_only: input.internal_only,
        template_id: Some(template.id),
        worker_release_id: None,
        worker_group_id: None,
        monitoring_slot: None,
        public_zone: if input.internal_only { None } else { public_zone },
        public_http_port: input
            .publish_http
            .then_some(input.public_http_port.unwrap_or(default_port)),
    };
    let job = task::spawn_blocking(move || {
        jobs::queue_sized(
            input.request_id,
            None,
            &input.name,
            &template.image,
            template.size,
            options,
        )
    })
    .await
    .map_err(internal)?
    .map_err(|error| unique_conflict(error, "The instance's private or public DNS name is already assigned."))?;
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
            if let Err(error) =
                jobs::dispatch_deletion(id, |job| runtime.block_on(delete_on_worker(&app, job)))
            {
                eprintln!("VMOtter could not dispatch deletion {id}: {error:#}");
            }
        });
    }
}

async fn delete_on_worker(app: &App, job: &Job) -> Result<()> {
    let config = &app.config;
    if job.worker_release_id.is_some() {
        let cluster = config
            .worker_cluster
            .as_ref()
            .context("Kubernetes worker cluster is unavailable")?;
        let uid = job
            .worker_node_uid
            .as_deref()
            .context("missing previous worker Node UID")?;
        cluster.ensure_no_local_volumes(&job.name, uid).await?;
        let id = job.id;
        let (replacement, verified) =
            task::spawn_blocking(move || worker_rollout::replacement_for_removal(id)).await??;
        let vm = replacement
            .result
            .as_ref()
            .and_then(|result| result["id"].as_str())
            .context("missing replacement worker VM UUID")?
            .parse::<Uuid>()?;
        let member = cluster
            .member(
                &replacement.name,
                vm,
                replacement.worker_node_uid.as_deref(),
            )
            .await?;
        ensure!(
            member.is_some_and(|member| member.ready),
            "Replacement worker is no longer ready"
        );
        if !verified.is_empty() {
            probe_load_balancer_replacement(app, replacement.id, vm, &verified).await?;
        }
    }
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
                    let previous_host = worker_rollout::previous_host(client, id)?;
                    let placements = if job.worker_release_id.is_some() {
                        worker_group::placement_counts(client, id)?
                    } else if job.monitoring_slot.is_some() {
                        monitoring::placement_counts(client, job.dns_region.as_deref())?
                    } else {
                        Default::default()
                    };
                    let worker = runtime.block_on(choose_worker(
                        app.config.clone(),
                        &job.image,
                        job.size,
                        job.lan,
                        job.internal_only,
                        job.worker_release_id.as_ref().and_then(|_| {
                            app.config
                                .worker_cluster
                                .as_ref()?
                                .preferred_host
                                .as_deref()
                        }),
                        previous_host.as_deref(),
                        &placements,
                        job.monitoring_slot.is_some(),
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

async fn check_monitoring_storage(config: &Config, worker: &Worker, size: VmSize) -> Result<()> {
    let storage = worker.storage.to_str().context("invalid worker storage path")?;
    let output = worker_command(config, worker, &["storage-free", "--storage", storage], 12).await?;
    let available: u64 = serde_json::from_slice(&output).context("decode worker storage capacity")?;
    let minimum = (u64::from(size.root_disk_gib) + u64::from(size.data_disk_gib) + 8) << 30;
    ensure!(available >= minimum, "worker storage has less than {minimum} bytes available");
    Ok(())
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
    let root_disk_gib = job.size.root_disk_gib.to_string();
    let data_disk_gib = job.size.data_disk_gib.to_string();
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
        "--root-disk-gib",
        &root_disk_gib,
        "--data-disk-gib",
        &data_disk_gib,
        "--cpu-allocation-percent",
        &cpu_allocation_percent,
    ];
    if let Some(id) = &job.worker_release_id {
        let release = config
            .worker_releases
            .get(id)
            .context("worker release no longer configured")?;
        ensure!(
            worker.network.is_some(),
            "Kubernetes workers require a private guest network"
        );
        args.extend(["--image-sha256", &release.image_sha256]);
    }
    let generation = device_keys.map(|keys| keys.generation.to_string());
    let internal_gateway = if job.internal_only {
        Some(worker.internal_only_gateway
            .context("worker has no configured internal-only gateway")?.to_string())
    } else {
        None
    };
    if let Some(gateway) = &internal_gateway {
        args.extend(["--internal-only-gateway", gateway]);
    }
    if let Some(network) = &worker.network {
        args.extend(["--network", network]);
        if let Some(ssh) = &app.managed_ssh {
            if job.monitoring_slot.is_some() {
                if let Some(deployment) = config.monitoring.as_ref().and_then(|settings| settings.deployment.as_ref()) {
                    args.extend(["--ssh-user-ca", &ssh.public, "--ssh-key-generation", "0",
                        "--ssh-device-key", &deployment.ssh_public_key]);
                }
            } else {
                args.extend(["--ssh-user-ca", &ssh.public]);
                if let (Some(keys), Some(generation)) = (device_keys, &generation) {
                args.extend(["--ssh-key-generation", generation]);
                    for key in &keys.public_keys {
                        args.extend(["--ssh-device-key", key]);
                    }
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
            .filter(|job| job.monitoring_slot.is_none())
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

fn reserve_ssh_slot(access: &ssh::Access) -> Result<tokio::sync::OwnedSemaphorePermit, ApiError> {
    access
        .slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| (StatusCode::TOO_MANY_REQUESTS, "Too many SSH sessions."))
}

async fn kubernetes_overview(State(app): State<App>) -> Result<Json<Value>, ApiError> {
    let cluster = app
        .config
        .worker_cluster
        .as_ref()
        .ok_or((StatusCode::CONFLICT, "Kubernetes is not configured."))?;
    cluster
        .authority_report("overview")
        .await
        .map(Json)
        .map_err(internal)
}

async fn kubeconfig(State(app): State<App>) -> Result<Json<Value>, ApiError> {
    let cluster = app
        .config
        .worker_cluster
        .as_ref()
        .ok_or((StatusCode::CONFLICT, "Kubernetes is not configured."))?;
    let edge = app.config.kubernetes_edge.as_deref().ok_or((
        StatusCode::CONFLICT,
        "Configure the Kubernetes edge endpoint.",
    ))?;
    cluster
        .reader_config(edge)
        .await
        .map(Json)
        .map_err(internal)
}

#[derive(Deserialize)]
struct GuestAuthentication {
    method: String,
    password: Option<String>,
}

async fn set_guest_authentication(
    State(app): State<App>,
    Path(id): Path<Uuid>,
    Json(input): Json<GuestAuthentication>,
) -> Result<StatusCode, ApiError> {
    let login = match (input.method.as_str(), input.password) {
        ("key", None) => None,
        ("password", Some(password))
            if (12..=128).contains(&password.chars().count())
                && !password.chars().any(char::is_control)
                && !password.contains(':') =>
        {
            Some(password)
        }
        _ => {
            return Err((
                StatusCode::BAD_REQUEST,
                "Use 12–128 characters without colons or control characters.",
            ));
        }
    };
    let access = app
        .managed_ssh
        .as_ref()
        .ok_or((StatusCode::CONFLICT, "Managed SSH is disabled."))?;
    let target = ssh_target(&app, id).await?;
    let _permit = access
        .slots
        .clone()
        .acquire_owned()
        .await
        .map_err(internal)?;
    access
        .set_login(&target, login.as_deref())
        .await
        .map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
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
        let Ok(_permit) = reserve_ssh_slot(access) else {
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
    let _permit = reserve_ssh_slot(&access)?;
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
    let permit = reserve_ssh_slot(&access)?;
    let target = ssh_target(&app, id).await?;
    Ok(upgrade
        .max_message_size(SSH_WEBSOCKET_LIMIT)
        .max_frame_size(SSH_WEBSOCKET_LIMIT)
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
    let permit = reserve_ssh_slot(&access)?;
    let target = ssh_target(&app, id).await?;
    let size = (
        size.rows.unwrap_or(24).clamp(2, 300),
        size.cols.unwrap_or(80).clamp(10, 400),
    );
    Ok(upgrade
        .max_message_size(SSH_WEBSOCKET_LIMIT)
        .max_frame_size(SSH_WEBSOCKET_LIMIT)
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
