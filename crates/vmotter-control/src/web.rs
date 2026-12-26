mod installation;
mod patch_notes;
mod startup;
mod observation_policy;
mod observation_modes;
mod observation_backup;
mod observation_audit;
mod observation_registration;
mod accounts;
use startup::{Startup, load_startup};
mod edge_routes;
use edge_routes::{
    create_load_balancer, delete_load_balancer, edge_policy, edge_report, edge_state,
    list_load_balancers, load_balancer_traffic, save_edge_policy, save_load_balancer,
};
mod domains;
use domains::{
    cloudflare_settings, cloudflare_zones, domain_settings, private_balancer_suffix, public_zone,
    save_cloudflare, save_dns_region, save_domain_settings, save_regional_ingress, set_dns_alias,
};
mod capacity;
use capacity::{
    ObservedWorkerCapacity, WorkerCapacity, choose_worker, probe_worker_capacity,
    set_cpu_allocation, worker_capacities, workers,
};
mod instances;
use instances::{
    instance_metrics, instance_uuid, list_instances, list_jobs, load_balancer_targets,
    network_targets, sample_instance,
};
mod vks;
mod vks_access;
mod vks_cleanup;
mod vks_control_plane;
mod dedicated_compute;
mod vks_observation;
mod vks_patch;
mod vks_workers;
mod vks_worker_join;
mod vks_web;
mod vks_web_dns;
mod vks_quotas;
mod vks_retirement;
mod vks_network;
mod vks_project_policy;
mod project_accounts;
use vks::{
    get_worker_group, get_worker_rollout, kubeconfig, list_groups, list_worker_releases,
    resume_worker_rollout, set_worker_group, start_worker_rollout, worker_cluster_status,
    worker_upgrade_plan,
};
mod reconcile;
use reconcile::{probe_load_balancer_replacement, reconcile_worker_cluster};
mod catalog;
use catalog::{
    create_template, list_all_templates, list_enabled_templates, list_worker_templates,
    update_template, worker_image,
};
mod create;
use create::create_job;
mod execution;
use execution::{
    check_worker_storage, delete_instance, enqueue, ensure_worker_running, retry_job, run_claim,
};
mod worker_transport;
use worker_transport::worker_command;
mod access;
use access::{
    delete_device_key, instance_ssh, issue_guest_password, list_device_keys, register_device_key,
    reserve_ssh_slot, set_guest_authentication, ssh_access, ssh_certificate, ssh_target,
    ssh_transport, sync_device_keys, worker_ssh_session,
};
mod admin_fleet;
mod fleet_registry;
mod guest_network;
mod instance_history;
mod internal_network;
mod managed_network;
mod public_ssh;
mod load_balancer_history;
mod log_storage;
mod monitoring;
mod network_evidence;
mod observation_store;
mod project_access;
mod project_gateway;
mod project_internet;
mod site;
pub use site::{register_site, register_site_with_bindings};
mod telemetry;
mod worker_view;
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
use opentelemetry::trace::TracerProvider;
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
    management_network: Option<String>,
    #[serde(default)]
    management_routes: Vec<vmotter_worker::ManagementRoute>,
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
    #[serde(default)]
    managed_subnets: BTreeMap<Uuid, managed_network::Subnet>,
    #[serde(default)]
    edge_dhcp_subnets: std::collections::BTreeSet<Uuid>,
    vks_management_leases: Option<PathBuf>,
    managed_vks_executor: Option<crate::vks::managed_execution::Settings>,
    #[serde(default)]
    reserved_networks: Vec<String>,
    project_gateway: Option<project_gateway::Settings>,
    project_access: Option<project_access::Settings>,
    project_internet: Option<project_internet::Settings>,
    instance_history: Option<instance_history::Settings>,
    log_storage: Option<instance_history::Endpoint>,
    #[serde(default)]
    shared_observations: bool,
    monitoring: Option<monitoring::Settings>,
    observation_master: Option<observation_policy::Settings>,
    #[serde(default)]
    ssh_config: Option<PathBuf>,
    workers: BTreeMap<String, Worker>,
    #[serde(default)]
    worker_releases: worker_releases::Catalog,
    worker_template_release: Option<String>,
    #[serde(default)]
    worker_cluster: Option<worker_cluster::Cluster>,
    #[serde(default)]
    admin_clusters: BTreeMap<String, worker_cluster::Cluster>,
    kubernetes_edge: Option<String>,
    ssh_ingress: Option<std::net::Ipv4Addr>,
    ssh_tls_port: Option<u16>,
    #[serde(default)]
    ssh_version_addendum: bool,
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
    log_storage: Arc<log_storage::Storage>,
    fleet: Arc<admin_fleet::Fleet>,
    instance_metrics: Arc<instances::MetricsCache>,
    project_token_slot: Arc<Semaphore>,
    worker_grants: Arc<worker_view::Grants>,
    config: Arc<Config>,
    config_path: Arc<FilePath>,
    config_loaded_at: u64,
    slots: Arc<Semaphore>,
    edge_token: Option<Arc<str>>,
    installation_bindings: Arc<installation::Bindings>,
    managed_ssh: Option<Arc<ssh::Access>>,
    cloudflare: Option<Arc<cloudflare::Integration>>,
    auth: Arc<Auth>,
    observation_master: Option<Arc<observation_policy::Master>>,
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

    fn gateway_dns(&self) -> Option<cloudflare::GatewayDns<'_>> {
        self.config.project_gateway.as_ref()?.dns_publication()
    }
}

const MONITOR_PAGE_SIZE: i64 = 25;

fn previous_offset(offset: i64) -> Option<i64> {
    (offset > 0).then_some((offset - MONITOR_PAGE_SIZE).max(0))
}

type ApiError = (StatusCode, &'static str);

fn internal(error: impl std::fmt::Display) -> ApiError {
    eprintln!("VMOtter API: {error}");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        "The operation failed. Check the management log.",
    )
}

mod doctor;
pub use doctor::doctor;

pub fn serve(bind: SocketAddr, config: &FilePath, dashboard: &FilePath) -> Result<()> {
    ensure!(
        bind.ip().is_loopback(),
        "bind the dashboard to loopback and use an SSH tunnel or an HTTPS proxy"
    );
    let Startup {
        mut config,
        config_path,
        edge_token,
        managed_ssh,
    } = load_startup(config, dashboard)?;
    let config_loaded_at = crate::clock::epoch_seconds()?;
    let template_release = worker_releases::template_release(
        &config.worker_releases,
        config.worker_template_release.as_deref(),
    )?;
    crate::storage::initialize()?;
    fleet_registry::sync_configured(&config)?;
    worker_releases::register(&config.worker_releases, |image| {
        config.workers.iter().any(|(name, worker)| {
            worker.images.contains_key(image) && (worker.network.is_some()
                || config.managed_subnets.keys().any(|subnet| managed_network::vks_worker(&config, *subnet) == Some(name.as_str())))
        })
    })?;
    if let Some(settings) = &config.managed_vks_executor {
        settings.register_worker_releases(|image| {
            settings.worker_subnets.iter().any(|subnet| {
                config.managed_subnets.get(subnet).is_some_and(|profile| {
                    profile.placements().filter_map(|p| config.workers.get(&p.worker))
                        .any(|worker| worker.management_network.is_some() && worker.images.contains_key(image))
                })
            })
        })?;
    }
    if let Some(image) = config
        .workers
        .values()
        .filter(|worker| config.dns.is_none() || worker.network.is_some())
        .flat_map(|worker| worker.images.keys())
        .min()
    {
        templates::seed(image)?;
    }
    if let Some(release) = template_release {
        templates::seed_worker(&release.image)?;
    }
    let cloudflare = cloudflare::Integration::from_env()?.map(Arc::new);
    ensure!(
        config
            .project_gateway
            .as_ref()
            .is_none_or(|gateway| gateway.tunnel_id.is_none())
            || cloudflare.is_some(),
        "Gateway DNS publication requires the Cloudflare credential key"
    );
    let auth = Arc::new(Auth::from_env(config.shared_observations)?);
    let observation_private_suffix = private_balancer_suffix(&config).map(str::to_owned);
    let observation_master = config.observation_master.take()
        .map(|settings| settings.prepare(auth.viewer_fingerprint(), observation_private_suffix)).transpose()?;
    let app = App {
        log_storage: Arc::default(),
        fleet: Arc::default(),
        instance_metrics: Arc::default(),
        project_token_slot: Arc::new(Semaphore::new(1)),
        worker_grants: Arc::default(),
        config: Arc::new(config),
        config_path: Arc::from(config_path),
        config_loaded_at,
        slots: Arc::new(Semaphore::new(1)),
        edge_token: edge_token.map(Arc::from),
        installation_bindings: Arc::new(
            std::env::var_os("VMOTTER_ROLE_BINDINGS_FILE")
                .and_then(|path| match installation::Bindings::load(FilePath::new(&path)) {
                    Ok(bindings) => Some(bindings),
                    Err(error) => {
                        eprintln!("Installation role bindings unavailable: {error:#}");
                        None
                    }
                })
                .unwrap_or_default(),
        ),
        managed_ssh,
        cloudflare,
        auth: auth.clone(),
        observation_master: observation_master.as_ref().map(|(master, _, _)| master.clone()),
    };
    let telemetry = telemetry::provider();
    let tracer = telemetry
        .as_ref()
        .map(|provider| provider.tracer("vmotter.http"));
    runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?
        .block_on(async {
            task::spawn(admin_fleet::collect(app.clone()));
            if app.config.shared_observations {
                task::spawn(admin_fleet::mirror(app.clone()));
            }
            task::spawn(admin_fleet::collect_hosts(app.clone()));
            task::spawn(log_storage::collect(app.clone()));
            task::spawn(network_evidence::collect(app.clone()));
            if !app.config.managed_subnets.is_empty() {
                task::spawn(managed_network::reconcile(app.clone()));
            }
            if app.config.instance_history.is_some() {
                task::spawn(instance_history::collect(app.clone()));
            }
            if app.config.instance_history.as_ref().is_some_and(|settings| settings.load_balancers) {
                task::spawn(load_balancer_history::flush(app.clone()));
            }
            if app.config.monitoring.is_some() {
                let config = app.config.clone();
                task::spawn(async move {
                    let mut interval = crate::clock::delayed_interval(Duration::from_secs(30));
                    loop {
                        interval.tick().await;
                        monitoring::reconcile(config.clone()).await;
                    }
                });
            }
            let queue_app = app.clone();
            task::spawn(async move {
                let mut interval = crate::clock::delayed_interval(Duration::from_secs(2));
                loop {
                    interval.tick().await;
                    let Ok(permit) = queue_app.slots.clone().try_acquire_owned() else {
                        continue;
                    };
                    let app = queue_app.clone();
                    let runtime = runtime::Handle::current();
                    match task::spawn_blocking(move || -> Result<()> {
                        let _permit = permit;
                        let allow_managed = app.config.managed_vks_executor.as_ref()
                            .is_some_and(|settings| !settings.worker_subnets.is_empty());
                        if let Some(claim) = jobs::claim_next(allow_managed)? {
                            run_claim(&app, &runtime, claim)?;
                        }
                        Ok(())
                    }).await {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => eprintln!("VMOtter queue execution failed: {error:#}"),
                        Err(error) => eprintln!("VMOtter queue task failed: {error}"),
                    }
                }
            });
            if let Some(settings) = app.config.managed_vks_executor.clone() {
                let node_settings = settings.clone();
                let journal = app.observation_master.is_some();
                task::spawn(async move { vks_observation::collect(node_settings,journal).await });
                if settings.web_suffix.is_some() {
                    let web_settings = settings.clone();
                    task::spawn(async move { vks_web::observe(web_settings).await });
                    if !settings.web_alias_edge_addresses.is_empty() {
                        let addresses = settings.web_alias_edge_addresses.clone();
                        task::spawn(async move { vks_web_dns::observe(addresses).await });
                        let alias_settings = settings.clone();
                        if let Some(leases) = app.config.vks_management_leases.clone() {
                            task::spawn(async move { vks_web_dns::observe_gateways(alias_settings, leases).await });
                        }
                    }
                }
                let patch_settings = settings.clone();
                let patch_app = app.clone();
                task::spawn(async move { vks_patch::reconcile(patch_app,patch_settings).await });
                let access_settings = settings.clone();
                task::spawn(async move { vks_access::reconcile_revocations(access_settings).await });
                let retirement_settings = settings.clone();
                let observation_settings = settings.clone();
                let recovery_config = app.config.clone();
                task::spawn(async move {
                    let mut interval = crate::clock::delayed_interval(Duration::from_secs(5));
                    loop {
                        interval.tick().await;
                        if let Err(error) = vks_retirement::cluster_preflight(retirement_settings.clone()).await {
                            eprintln!("VMOtter managed VKS retirement preflight: {error:#}");
                        }
                    }
                });
                task::spawn(async move {
                    let mut interval = crate::clock::delayed_interval(Duration::from_secs(10));
                    loop {
                        interval.tick().await;
                        if let Err(error) = vks_retirement::observe_retiring_worker(&observation_settings).await {
                            eprintln!("VMOtter managed VKS worker retirement observation: {error:#}");
                        }
                        if let Err(error) = vks_retirement::inspect_failed_worker(&recovery_config).await {
                            eprintln!("VMOtter managed VKS worker storage inspection: {error:#}");
                        }
                    }
                });
                task::spawn(async move {
                    let mut interval = crate::clock::delayed_interval(Duration::from_secs(5));
                    loop {
                        interval.tick().await;
                        let settings = settings.clone();
                        let runtime = runtime::Handle::current();
                        match task::spawn_blocking(move || {
                            vks_retirement::advance_ledger()?;
                            crate::vks::managed_execution::execution_tick(&settings, &runtime)
                        }).await {
                            Ok(Ok(())) => {}
                            Ok(Err(error)) => eprintln!("VMOtter managed VKS execution failed: {error:#}"),
                            Err(error) => eprintln!("VMOtter managed VKS task failed: {error}"),
                        }
                    }
                });
            }
            if app.config.managed_vks_executor.as_ref().is_some_and(|settings| !settings.worker_subnets.is_empty()) {
                let vks_app = app.clone();
                task::spawn(async move {
                    let mut interval = crate::clock::delayed_interval(Duration::from_secs(10));
                    loop {
                        interval.tick().await;
                        if let Err(error) = vks_workers::place_next(&vks_app).await {
                            eprintln!("VMOtter managed VKS worker placement: {error:#}");
                        }
                    }
                });
            }
            if app.config.managed_vks_executor.as_ref().is_some_and(|settings| !settings.worker_subnets.is_empty()) {
                let join_app = app.clone();
                task::spawn(async move {
                    let mut interval = crate::clock::delayed_interval(Duration::from_secs(10));
                    loop {
                        interval.tick().await;
                        let app = join_app.clone();
                        let runtime = runtime::Handle::current();
                        match task::spawn_blocking(move || vks_worker_join::tick(&app, &runtime)).await {
                            Ok(Ok(())) => {}
                            Ok(Err(error)) => eprintln!("VMOtter managed VKS worker joining: {error:#}"),
                            Err(error) => eprintln!("VMOtter managed VKS join task failed: {error}"),
                        }
                    }
                });
            }
            if let Some(cluster) = app.config.worker_cluster.clone()
                .filter(|cluster| cluster.can_join() && app.managed_ssh.is_some())
            {
                let app = app.clone();
                task::spawn(async move {
                    let mut interval = tokio::time::interval(Duration::from_secs(15));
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
                    let mut interval = crate::clock::delayed_interval(Duration::from_secs(10));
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
                    let mut interval = crate::clock::delayed_interval(Duration::from_secs(30));
                    loop {
                        interval.tick().await;
                        let cloudflare = cloudflare.clone();
                        let config = config.clone();
                        match task::spawn_blocking(move || {
                            let gateway = config.project_gateway.as_ref().and_then(project_gateway::Settings::dns_publication);
                            cloudflare.sync(config.dns.as_ref(), gateway, true)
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
                    let mut interval = crate::clock::delayed_interval(Duration::from_secs(10));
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
                .route("/kubernetes/connectivity", get(project_gateway::diagnostics))
                .route("/settings/domains", get(domain_settings));
            let project_inventory = Router::new()
                .route("/instances", get(list_instances))
                .route("/instance-launches/{id}", get(create::launch_status))
                .route("/instances/{id}/metrics", get(instance_metrics))
                .route("/instances/{id}/history", get(instance_history::history));
            let project_compute = Router::new()
                .route("/vks/options", get(vks_control_plane::cluster_options))
                .route("/vks/clusters/{id}/control-plane-patches/{operation}", axum::routing::delete(vks_patch::cancel))
                .route("/vks/clusters/{id}/control-plane-patches", get(vks_patch::list).post(vks_patch::schedule))
                .route("/vks/clusters/{id}/operations", get(vks_control_plane::list_operations))
                .route("/vks/clusters/{id}/operations/{operation}/retry", post(vks_control_plane::retry_preflight))
                .route("/vks/clusters/{id}/nodes", get(vks_workers::list_nodes).post(vks_workers::add_nodes))
                .route("/vks/clusters/{id}/nodes/{node}", axum::routing::delete(vks_retirement::remove_node))
                .route("/vks/clusters/{id}/node-options", get(vks_workers::node_options))
                .route("/vks/clusters/{id}/node-updates", post(vks_workers::start_rollout))
                .route("/vks/clusters/{id}/node-updates/{operation}", axum::routing::delete(vks_workers::cancel_rollout))
                .route("/vks/clusters/{id}/worker-options", get(vks_workers::node_options))
                .route("/vks/clusters", get(vks_control_plane::list_clusters).post(vks_control_plane::create_cluster))
                .route("/vks/clusters/{id}/worker-groups", get(vks_control_plane::list_worker_groups))
                .route("/vks/clusters/{id}/kubeconfig", post(vks_access::issue))
                .route("/vks/clusters/{id}/credentials", get(vks_access::credentials))
                .route("/vks/clusters/{id}/credentials/{credential}", axum::routing::delete(vks_access::revoke))
                .route("/vks/clusters/{id}/worker-groups/{name}", axum::routing::put(vks_workers::reserve_group))
                .route("/vks/clusters/{id}/worker-groups/{name}/rollouts/{operation}", axum::routing::delete(vks_workers::cancel_rollout))
                .route("/vks/clusters/{id}/worker-groups/{name}/rollouts", post(vks_workers::start_rollout))
                .route("/vks/clusters/{id}/worker-groups/{name}/scale-in", post(vks_retirement::scale_in))
                .route("/vks/clusters/{id}/retirement", post(vks_retirement::delete_cluster))
                .route("/worker-cluster", get(worker_cluster_status).delete(vks::delete_project_workers))
                .route("/worker-templates",get(list_worker_templates))
                .route("/worker-groups", get(list_groups))
                .route("/worker-group", get(get_worker_group).put(set_worker_group).delete(vks::delete_worker_group))
                .route("/worker-group/upgrade-plan", get(worker_upgrade_plan))
                .route("/worker-group/rollout", get(get_worker_rollout).post(start_worker_rollout))
                .route("/worker-group/rollout/{id}/resume", post(resume_worker_rollout))
                .route("/instance-subnets", get(managed_network::available))
                .route("/kubernetes/project/vpcs", get(project_access::list_vpcs))
                .route("/kubernetes/project/vpcs/{vpc}/kubeconfig", post(project_access::download_vpc))
                .route("/kubernetes/project/vpcs/{vpc}/internet", get(project_internet::vpc_status).put(project_internet::vpc_change))
                .route("/account/ssh-keys", get(list_device_keys).post(register_device_key))
                .route("/account/ssh-keys/{id}", axum::routing::delete(delete_device_key))
                .route("/instances/{id}/ssh/device-certificate", post(access::ssh_device_certificate))
                .route("/instances/{id}/ssh-over-tls", axum::routing::put(public_ssh::change))
                .route("/load-balancers", get(list_load_balancers).post(create_load_balancer))
                .route("/load-balancers/targets", get(load_balancer_targets))
                .route("/load-balancers/options", get(edge_routes::load_balancer_options))
                .route("/load-balancers/traffic", get(load_balancer_traffic))
                .route("/load-balancers/{id}/history", get(load_balancer_history::history))
                .route(
                    "/load-balancers/{name}",
                    axum::routing::put(save_load_balancer).delete(delete_load_balancer),
                )
                .route("/jobs", post(create_job))
                .route("/templates", get(list_enabled_templates))
                .route("/instances/{id}", axum::routing::delete(delete_instance));
            let observation = Router::new()
                .route("/session", get(auth::session))
                .route("/monitor/installation", get(installation::overview))
                .route("/monitor/installation/flows", get(installation::flows))
                .route("/monitor/summary", get(admin_fleet::summary))
                .route("/monitor/services", get(observation_policy::services))
                .route("/monitor/clusters", get(admin_fleet::clusters))
                .route("/monitor/log-storage", get(log_storage::status))
                .route("/monitor/networks", get(network_evidence::list))
                .route("/monitor/networks/{level}", get(network_evidence::browse))
                .route("/monitor/networks/{vpc}/policy", get(network_evidence::policy))
                .route("/monitor/hosts", get(fleet_registry::hosts))
                .route("/monitor/hosts/{id}", get(fleet_registry::host))
                .route("/monitor/hosts/{id}/instances", get(fleet_registry::host_instances))
                .route("/monitor/events", get(fleet_registry::events))
                .route("/monitor/nodes/{cluster}/{name}", get(admin_fleet::node))
                .route("/monitor/{resource}", get(admin_fleet::resources))
                .route("/kubernetes/overview", get(admin_fleet::legacy_overview));
            let management = Router::new()
                .route("/monitor/backup-status", get(observation_backup::status))
                .route("/users", get(accounts::list).post(accounts::create))
                .route("/settings/resource-owners", get(accounts::owners))
                .route(concat!("/users", "/{id}"), axum::routing::patch(accounts::update))
                .route("/projects/{project}/members/{id}", axum::routing::put(accounts::set_member).delete(accounts::remove_member))
                .route("/settings/patch-notes", get(patch_notes::admin_list).post(patch_notes::create))
                .route("/settings/patch-notes/{id}", axum::routing::put(patch_notes::update))
                .route("/settings/fleet-sites", get(fleet_registry::locations).post(fleet_registry::register_site))
                .route("/settings/fleet-hosts/{id}", axum::routing::put(fleet_registry::update_host))
                .route("/settings/internal-network", get(internal_network::list).post(internal_network::register))
                .route("/settings/observation/registrations", post(observation_registration::register))
                .route("/settings/observation/registrations/{id}", axum::routing::delete(observation_registration::revoke))
                .route("/settings/observation/load-balancers/{id}", axum::routing::put(observation_modes::update_balancer))
                .route("/settings/observation/instances/{id}", axum::routing::put(observation_modes::update))
                .route("/settings/project-accounts/{project}", axum::routing::put(project_accounts::save).delete(project_accounts::remove))
                .route("/settings/project-quota/{project}", get(managed_network::project_quota).put(managed_network::update_project_quota))
                .route("/settings/compute/dedicated-hosts", get(dedicated_compute::list).post(dedicated_compute::register))
                .route("/settings/compute/dedicated-hosts/{id}/preflight", post(dedicated_compute::preflight))
                .route("/settings/compute/dedicated-hosts/{id}/reservation", post(dedicated_compute::reserve))
                .route("/settings/compute/dedicated-hosts/{id}/reservation/{cluster}", axum::routing::delete(dedicated_compute::release))
                .route("/settings/vks/clusters", get(vks_control_plane::admin_inventory))
                .route("/settings/vks/control-plane-hosts", get(vks_control_plane::list_hosts).post(vks_control_plane::register_host))
                .route("/settings/vks/control-plane-hosts/{id}", axum::routing::put(vks_control_plane::review_host))
                .route("/settings/vks/control-plane-hosts/{id}/return", post(vks_control_plane::return_host))
                .route("/settings/vks/quotas", get(vks_quotas::get_quotas).put(vks_quotas::put_quota))
                .route("/settings/vks/cleanup-report", get(vks_cleanup::get_report))
                .route("/settings/vks-network/{subnet}", get(vks_network::manifest))
                .route("/settings/vks-network/{subnet}/bundle", get(vks_network::bundle))
                .route("/settings/vks-vpcs/{vpc}/bundle", get(vks_project_policy::bundle))
                .route("/settings/internal-network/bridge-policy", post(internal_network::bridge_policy))
                .route("/settings/internal-network/security-group-rules", axum::routing::put(internal_network::change_rule))
                .route("/settings/internal-network/ports", get(internal_network::list_ports).post(internal_network::reserve_port))
                .route("/settings/internal-network/ports/{id}/binding", axum::routing::put(network_evidence::bind))
                .route("/settings/internal-network/ports/{id}", axum::routing::delete(internal_network::release_port))
                .route("/settings/internal-network/ports/{id}/security-group", axum::routing::put(internal_network::set_port_group))
                .route("/settings/guest-network", get(guest_network::status).put(guest_network::register))
                .route("/monitoring/logs", axum::routing::put(monitoring::set_logs))
                .route("/monitoring", get(monitoring::get_status).put(monitoring::set_desired))
                .route("/jobs", get(list_jobs))
                .route("/jobs/{id}/run", post(retry_job))
                .route("/settings/worker-releases", get(list_worker_releases))
                .route("/settings/templates", get(list_all_templates).post(create_template))
                .route("/settings/templates/{id}", axum::routing::put(update_template))
                .route("/edge", get(edge_state).put(save_edge_policy))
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
                .route("/kubernetes/kubeconfig", post(kubeconfig))
                .route("/kubernetes/project/kubeconfig", post(project_access::download))
                .route("/kubernetes/project/internet", get(project_internet::status).put(project_internet::change))
                .route("/instances/{id}/ssh/authentication", axum::routing::put(set_guest_authentication))
                .route("/instances/{id}/ssh/one-time-password", post(issue_guest_password))
                .route("/instances/{id}/ssh", get(instance_ssh))
                .route("/instances/{id}/internet-check", post(guest_network::check_instance))
                .route("/instances/{id}/ssh/certificate", post(ssh_certificate))
                .route("/instances/{id}/ssh/transport", get(ssh_transport))
                .route("/jobs/{id}/dns", axum::routing::put(set_dns_alias));
            let edge_routes = Router::new()
                .route("/edge/policy", get(edge_policy).with_state(app.clone()))
                .route("/edge/status", post(edge_report).with_state(app.clone()));
            let dashboard_routes = Router::new()
                .route("/api/logout", post(auth::logout).with_state(auth.clone()))
                .fallback_service(ServeDir::new(dashboard));
            let hosts = app.config.dashboard_hosts.clone();
            let build_dashboard = |api: Router<App>, surface: &'static str| {
                let settings = serde_json::json!({
                    "surface": surface,
                    "monitor_capabilities": true,
                    "monitor_enabled": app.observation_master.is_some(),
                    "managed_accounts": true,
                    "password_min_characters": auth::PASSWORD_MIN_CHARACTERS,
                    "password_max_bytes": auth::PASSWORD_MAX_BYTES,
                    "vm_name_max_length": vmotter_worker::MAX_VM_NAME_LENGTH,
                    "min_cpu_allocation_percent": vmotter_worker::MIN_CPU_ALLOCATION_PERCENT,
                    "max_cpu_allocation_percent": vmotter_worker::MAX_CPU_ALLOCATION_PERCENT,
                    "max_balancer_targets": vmotter_edge::MAX_BALANCER_TARGETS,
                    "history_windows_hours": instance_history::HISTORY_WINDOWS_HOURS,
                    "max_desired_workers": i32::MAX,
                    "vm_size_limits": {
                        "max_vcpus": VmSize::MAX_VCPUS,
                        "min_memory_gib": VmSize::MIN_MEMORY_MIB / 1024,
                        "max_memory_gib": VmSize::MAX_MEMORY_MIB / 1024,
                        "min_root_disk_gib": VmSize::MIN_ROOT_DISK_GIB,
                        "min_data_disk_gib": VmSize::MIN_DATA_DISK_GIB,
                        "max_disk_gib": VmSize::MAX_DISK_GIB,
                    },
                    "console_url": hosts.as_ref().map(|hosts| format!("https://{}/", hosts.console)),
                    "admin_url": hosts.as_ref().map(|hosts| format!("https://{}/", hosts.admin)),
                });
                let console = surface == "console";
                let api = if console {
                    shared.clone().merge(api)
                        .route_layer(axum::middleware::from_fn(auth::require_admin))
                        .merge(project_inventory.clone())
                        .route("/network-targets", get(instances::project_network_targets))
                        .route("/session", get(auth::session))
                } else {
                    shared.clone().merge(api).merge(project_inventory.clone())
                        .route("/network-targets", get(network_targets))
                        .route_layer(axum::middleware::from_fn(auth::require_admin))
                        .merge(observation.clone())
                };
                let api = if surface == "admin" { api } else { api.merge(project_compute.clone()) };
                let api = api.route("/monitor-token", post(observation_policy::issue_token))
                    .route("/monitor-capabilities", get(observation_modes::capabilities))
                    .route("/account/password", axum::routing::put(auth::change_password).with_state(auth.clone()));
                let api = if console || surface == "combined" {
                    api.route("/account", get(accounts::current))
                        .route("/account/project", post(accounts::change_project))
                } else { api };
                let api = match &tracer {
                    Some(tracer) => api.route_layer(from_fn_with_state(tracer.clone(), telemetry::trace_request)),
                    None => api,
                };
                let login = if surface == "console" {
                    post(auth::console_login)
                } else {
                    post(auth::login)
                };
                dashboard_routes.clone()
                    .route("/api/login", login.with_state(auth.clone()))
                    .nest("/api", api
                        .layer(from_fn_with_state((auth.clone(), console), auth::authenticate))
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
            let router = router.route("/patch-notes", get(patch_notes::public_page));
            let listener = TcpListener::bind(bind).await?;
            eprintln!("VMOtter listening on {bind}");
            task::spawn(installation::master_loop(app));
            if let Some((master, address, tls)) = observation_master {
                let management = TcpListener::bind(address).await?;
                tokio::select! {
                    result = observation_policy::serve(master, management, tls) => result?,
                    result = axum::serve(listener, router) => result?,
                }
            } else {
                axum::serve(listener, router).await?;
            }
            Ok(())
        })
}

fn unique_conflict(error: anyhow::Error, message: &'static str) -> ApiError {
    if error
        .downcast_ref::<postgres::Error>()
        .and_then(postgres::Error::code)
        == Some(&postgres::error::SqlState::UNIQUE_VIOLATION)
    {
        (StatusCode::CONFLICT, message)
    } else {
        internal(error)
    }
}
