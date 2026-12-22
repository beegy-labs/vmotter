use super::*;
use std::{collections::HashMap, time::Instant};
use vmotter_worker::InstanceMetrics;

const METRIC_CACHE_LIMIT: usize = 512;
const METRIC_CACHE_FRESHNESS: Duration = Duration::from_millis(750);
const METRIC_PAIR_WINDOW: Duration = Duration::from_secs(75);

#[derive(Default)]
pub(super) struct MetricsCache {
    entries: std::sync::Mutex<HashMap<(Uuid, Uuid, String), Arc<MetricEntry>>>,
}

#[derive(Default)]
struct MetricEntry {
    samples: tokio::sync::Mutex<Option<(Instant, MetricsResponse)>>,
}

#[derive(Clone, Serialize)]
pub(super) struct MetricsResponse {
    #[serde(flatten)]
    current: InstanceMetrics,
    #[serde(skip_serializing_if = "Option::is_none")]
    previous_sample: Option<InstanceMetrics>,
}

impl MetricsCache {
    fn entry(&self, job: Uuid, vm: Uuid, host: &str) -> Arc<MetricEntry> {
        let mut entries = self.entries.lock().expect("instance metrics cache lock");
        let key = (job, vm, host.to_owned());
        if let Some(entry) = entries.get(&key) {
            return Arc::clone(entry);
        }
        if entries.len() >= METRIC_CACHE_LIMIT {
            let oldest = entries.iter()
                .filter(|(_, entry)| Arc::strong_count(entry) == 1)
                .filter_map(|(key, entry)| {
                    let samples = entry.samples.try_lock().ok()?;
                    Some((key, samples.as_ref().map(|(at, _)| *at)))
                })
                .min_by_key(|(_, at)| *at)
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                entries.remove(&oldest);
            } else {
                return Arc::default();
            }
        }
        Arc::clone(entries.entry(key).or_default())
    }
}

impl MetricEntry {
    async fn sample(
        &self,
        read: impl AsyncFnOnce() -> Result<InstanceMetrics>,
    ) -> Result<MetricsResponse> {
        let mut samples = self.samples.lock().await;
        if let Some((at, response)) = samples.as_ref() {
            if at.elapsed() < METRIC_CACHE_FRESHNESS {
                return Ok(response.clone());
            }
        }
        let current = read().await?;
        let previous_sample = samples.as_ref()
            .filter(|(at, response)| at.elapsed() <= METRIC_PAIR_WINDOW
                && response.current.sampled_at_ms.zip(current.sampled_at_ms)
                    .is_some_and(|(previous, now)| previous < now))
            .map(|(_, response)| response.current.clone());
        let response = MetricsResponse { current, previous_sample };
        *samples = Some((Instant::now(), response.clone()));
        Ok(response)
    }
}


#[derive(Serialize)]
pub(super) struct JobView {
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
    #[serde(skip_serializing_if = "Option::is_none")]
    initial_ssh: Option<&'static str>,
    device_certificate_ssh: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    direct_ssh: Option<Vec<DirectSshPath>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ssh_tls_port: Option<u16>,
    ssh_version_addendum: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    ssh_tls_hostname: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ssh_tls_state: Option<&'static str>,
}

#[derive(Serialize)]
struct DirectSshPath {
    port: u16,
    state: &'static str,
}

pub(super) async fn list_jobs(State(app): State<App>) -> Result<Json<Vec<JobView>>, ApiError> {
    job_views(app, jobs::list).await
}

#[derive(Deserialize)]
pub(super) struct InstanceQuery {
    #[serde(default)]
    include_launches: bool,
}

pub(super) async fn list_instances(
    State(app): State<App>,
    axum::Extension(auth::ProjectScope(project)): axum::Extension<auth::ProjectScope>,
    Query(query): Query<InstanceQuery>,
) -> Result<Json<Vec<JobView>>, ApiError> {
    let dns = Arc::clone(&app.config);
    let mut views = job_views(app, move || {
        jobs::list_project_instances(&project, query.include_launches)
    }).await?;
    if let Ok(Ok(mut paths)) =
        task::spawn_blocking(move || direct_ssh_paths(dns.dns.as_ref())).await
    {
        for view in &mut views.0 {
            view.direct_ssh = Some(
                instance_uuid(&view.job)
                    .and_then(|vm| paths.remove(&vm))
                    .unwrap_or_default(),
            );
        }
    }
    Ok(views)
}

fn direct_ssh_paths(
    dns: Option<&DnsConfig>,
) -> Result<std::collections::HashMap<Uuid, Vec<DirectSshPath>>> {
    let mut db = crate::storage::connect()?;
    let (generation, desired) = edge::read_policy(&mut db)?;
    let addresses = crate::route_evidence::active_addresses(dns);
    let report = crate::route_evidence::latest(&mut db).ok().flatten();
    let mut paths = std::collections::HashMap::<Uuid, Vec<DirectSshPath>>::new();
    for route in desired
        .public_targets()
        .filter(|route| route.kind == "tcp" && route.port == 22)
    {
        let listener: std::net::SocketAddrV4 = route.listener.parse()?;
        if edge::public_address(*listener.ip()) {
            paths.entry(route.vm).or_default().push(DirectSshPath {
                port: listener.port(),
                state: crate::route_evidence::state(
                    &route,
                    addresses.as_ref(),
                    generation,
                    report.as_ref(),
                ),
            });
        }
    }
    Ok(paths)
}

pub(super) async fn network_targets(
    State(app): State<App>,
) -> Result<Json<Vec<JobView>>, ApiError> {
    job_views(app, jobs::list_instances).await
}

pub(super) async fn project_network_targets(
    State(app): State<App>,
    axum::Extension(auth::ProjectScope(project)): axum::Extension<auth::ProjectScope>,
) -> Result<Json<Vec<JobView>>, ApiError> {
    job_views(app, move || jobs::list_project_instances(&project, false)).await
}

pub(super) async fn load_balancer_targets(
    State(app): State<App>,
    axum::Extension(auth::ProjectScope(project)): axum::Extension<auth::ProjectScope>,
) -> Result<Json<Vec<JobView>>, ApiError> {
    let subnets = super::edge_routes::balancer_subnets(&app.config);
    job_views(app, move || {
        let mut targets = crate::networking::managed_balancers::candidates(&project, &subnets)?;
        if project == jobs::DEFAULT_PROJECT {
            targets.extend(edge::list_balancer_targets()?);
        }
        Ok(targets)
    }).await
}

pub(super) async fn instance_metrics(
    State(app): State<App>,
    Path(id): Path<Uuid>,
    axum::Extension(auth::ProjectScope(project)): axum::Extension<auth::ProjectScope>,
) -> Result<
    (
        [(&'static str, &'static str); 1],
        Json<MetricsResponse>,
    ),
    ApiError,
> {
    let unavailable = (StatusCode::NOT_FOUND, "Instance metrics are unavailable.");
    let job = task::spawn_blocking(move || jobs::get_legacy_observation(id, &project, false))
        .await
        .map_err(internal)?
        .map_err(internal)?
        .filter(|job| {
            job.monitoring_slot.is_none()
                && job.status == "succeeded"
                && job.deletion_state.is_none()
        })
        .ok_or(unavailable)?;
    let vm = instance_uuid(&job).ok_or(unavailable)?;
    if !app.config.workers.contains_key(&job.host) {
        return Err(unavailable);
    }
    let entry = app.instance_metrics.entry(id, vm, &job.host);
    let metrics = entry.sample(async || sample_instance(&app.config, &job, vm).await)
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

pub(super) fn instance_uuid(job: &Job) -> Option<Uuid> {
    job.result
        .as_ref()
        .and_then(|data| data["id"].as_str())
        .and_then(|id| Uuid::parse_str(id).ok())
}

pub(super) async fn sample_instance(
    config: &Config,
    job: &Job,
    vm: Uuid,
) -> Result<vmotter_worker::InstanceMetrics> {
    let worker = config
        .workers
        .get(&job.host)
        .context("instance host is not configured")?;
    let stdout = worker_command(config, worker, &["instance-metrics", &vm.to_string()], 10).await?;
    serde_json::from_slice(&stdout).context("decode instance metrics")
}

async fn job_views(
    app: App,
    load: impl FnOnce() -> Result<Vec<Job>> + Send + 'static,
) -> Result<Json<Vec<JobView>>, ApiError> {
    let views = task::spawn_blocking(move || -> Result<Vec<JobView>> {
        let dns = app.config.dns.as_ref();
        let published = dns.and_then(|dns| dns.published().ok()).unwrap_or_default();
        let public_zone = public_zone(&app.config)?;
        let cloudflare = app
            .cloudflare
            .as_ref()
            .map(|integration| integration.status())
            .transpose()?
            .unwrap_or_default();
        let linked = cloudflare.linked;
        let wildcards = cloudflare.wildcards;
        let jobs = load()?;
        let managed_regions = super::public_ssh::managed_regions(&app.config, &jobs)?;
        let ssh_confirmation = if app.config.public_ssh_port().is_some()
            && jobs.iter().any(|job| job.ssh_tls_enabled)
        {
            let mut db = crate::storage::connect()?;
            let generation: i64 = db.query_one("SELECT generation FROM vmotter.edge_policy WHERE id", &[])?.get(0);
            let now = crate::clock::epoch_seconds()?;
            let report = crate::route_evidence::latest(&mut db).ok().flatten()
                .filter(|report| now.saturating_sub(report.observed_at) < 60);
            Some((generation, report))
        } else {
            None
        };
        Ok(jobs
            .into_iter()
            .map(|job| {
                let dns_name = if let Some(port) = job.network_port_id {
                    Some(format!("p-{}.home.arpa", port.simple()))
                } else {
                    dns.map(|dns| {
                        crate::dns::private_name(
                            &job.private_dns_label,
                            job.dns_region.as_deref(),
                            &dns.suffix,
                        )
                    })
                };
                let public_dns_name =
                    public_zone
                        .as_ref()
                        .filter(|_| !job.internal_only)
                        .map(|zone| {
                            crate::dns::public_name(
                                &job.public_dns_label,
                                job.dns_region.as_deref(),
                                zone,
                            )
                        });
                let private_ip = job
                    .network_port_id
                    .and_then(|_| {
                        job.result
                            .as_ref()?
                            .get("managed_address")?
                            .as_str()?
                            .parse()
                            .ok()
                    })
                    .or_else(|| {
                        dns_name
                            .as_ref()
                            .and_then(|name| published.get(name))
                            .copied()
                    });
                let can_edit_dns = dns.is_some()
                    && job.network_port_id.is_none()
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
                let has_ssh_host_key = app.managed_ssh.is_some()
                    && job
                        .result
                        .as_ref()
                        .is_some_and(|result| result["ssh_host_key"].is_string());
                let device_certificate_ssh = has_ssh_host_key && job.network_port_id.is_some()
                    && job.worker_group_id.is_none() && job.worker_release_id.is_none()
                    && job.monitoring_slot.is_none() && job.status == "succeeded" && job.deletion_state.is_none();
                let ssh_tls_hostname = job.network_port_id.filter(|_| device_certificate_ssh)
                    .and_then(|port| managed_regions.get(&port))
                    .and_then(|region| super::public_ssh::hostname(&job.public_dns_label, Some(region), app.config.cloudflare_zone.as_deref()));
                let public_port = app.config.public_ssh_port().filter(|_| {
                        ssh_tls_hostname.is_some() || (job.worker_group_id.is_none()
                            && job.worker_release_id.is_none()
                            && job.monitoring_slot.is_none()
                            && job.network_port_id.is_none()
                            && !job.internal_only
                            && job.public_hostname.is_some()
                            && job.dns_region.is_some()
                            && job.status == "succeeded"
                            && job.deletion_state.is_none())
                    });
                let ssh_tls_state = job.ssh_tls_enabled.then(|| {
                    let endpoint = ssh_tls_hostname.as_deref().or(job.public_hostname.as_deref());
                    let (Some(_), Some(endpoint), Some((generation, report))) =
                        (public_port, endpoint, ssh_confirmation.as_ref())
                    else {
                        return "not_configured";
                    };
                    let Some(vm) = instance_uuid(&job) else {
                        return "waiting_for_address";
                    };
                    crate::route_evidence::state_for_address(
                        &super::public_ssh::route_target(vm, endpoint, app.config.ssh_version_addendum),
                        private_ip,
                        *generation,
                        report.as_ref(),
                    )
                });
                JobView {
                    initial_ssh: job.initial_guest_login.as_ref().map(|login| match login.seed {
                        vmotter_worker::InitialSsh::Key { .. } => "key",
                        vmotter_worker::InitialSsh::Password { .. } => "password",
                    }),
                    managed_ssh: has_ssh_host_key && (job.network_port_id.is_none() || job.worker_release_id.is_some()),
                    device_certificate_ssh,
                    direct_ssh: None,
                    ssh_tls_port: public_port.filter(|port| *port != 22),
                    ssh_version_addendum: public_port == Some(22),
                    ssh_tls_state,
                    ssh_tls_hostname,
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

#[cfg(test)]
mod metrics_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn shares_overlapping_reads_and_reuses_the_previous_sample() {
        let entry = MetricEntry::default();
        let calls = AtomicUsize::new(0);
        let read = async || {
            let count = calls.fetch_add(1, Ordering::Relaxed);
            tokio::task::yield_now().await;
            Ok(InstanceMetrics {
                sampled_at_ms: Some(10_000 + count as u64 * 1_000),
                ..InstanceMetrics::default()
            })
        };
        let (first, concurrent) = tokio::join!(entry.sample(read), entry.sample(read));
        let first = first.unwrap();
        assert_eq!(first.current, concurrent.unwrap().current);
        assert!(first.previous_sample.is_none());
        assert_eq!(calls.load(Ordering::Relaxed), 1);

        entry.samples.lock().await.as_mut().unwrap().0 =
            Instant::now() - METRIC_CACHE_FRESHNESS;
        let next = entry.sample(read).await.unwrap();
        assert_eq!(next.previous_sample, Some(first.current));
        assert_eq!(calls.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn discards_old_baselines_and_keeps_instances_separate() {
        let cache = MetricsCache::default();
        let job = Uuid::new_v4();
        let vm = Uuid::new_v4();
        let entry = cache.entry(job, vm, "one");
        assert!(Arc::ptr_eq(&entry, &cache.entry(job, vm, "one")));
        assert!(!Arc::ptr_eq(&entry, &cache.entry(job, vm, "two")));
        assert!(!Arc::ptr_eq(&entry, &cache.entry(job, Uuid::new_v4(), "one")));
        entry.sample(async || Ok(InstanceMetrics {
            sampled_at_ms: Some(10_000),
            ..InstanceMetrics::default()
        })).await.unwrap();
        entry.samples.lock().await.as_mut().unwrap().0 =
            Instant::now() - METRIC_PAIR_WINDOW - METRIC_CACHE_FRESHNESS;
        let next = entry.sample(async || Ok(InstanceMetrics {
            sampled_at_ms: Some(100_000),
            ..InstanceMetrics::default()
        })).await.unwrap();
        assert!(next.previous_sample.is_none());
    }
}
