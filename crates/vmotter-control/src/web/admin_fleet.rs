use super::MONITOR_PAGE_SIZE;
use crate::clock::epoch_seconds_or_zero;
use super::{
    ApiError, App, internal,
    observation_store::{self, Collection},
};
use anyhow::{Context, Result, ensure};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    hash::{DefaultHasher, Hash, Hasher},
    sync::{Arc, RwLock},
    time::Duration,
};

const COLLECTION_SECONDS: u64 = 30;
const HOST_COLLECTION_SECONDS: u64 = 60;
const HOST_PROBES: usize = 8;

#[derive(Default)]
pub(super) struct Fleet {
    clusters: RwLock<Reports>,
    hosts: RwLock<BTreeMap<String, HostStatus>>,
}

#[derive(Default)]
struct HostStatus {
    capacity: Option<super::Capacity>,
    observed_at: Option<u64>,
    failed_at: Option<u64>,
}

impl HostStatus {
    fn state(&self) -> &'static str {
        if self.failed_at.is_some() {
            return "failed";
        }
        match self.observed_at {
            None => "collecting",
            Some(at) if epoch_seconds_or_zero().saturating_sub(at) >= HOST_COLLECTION_SECONDS * 2 => "stale",
            Some(_) => "current",
        }
    }

    fn json(&self, detail: bool) -> Value {
        json!({
            "state": self.state(), "observed_at": self.observed_at, "failed_at": self.failed_at,
            "capacity": if detail { self.capacity.as_ref() } else { None },
        })
    }
}

impl Fleet {
    pub(super) fn host_observation(&self, name: &str, detail: bool) -> Value {
        let hosts = self.hosts.read().expect("read host snapshot");
        hosts.get(name).map_or_else(
            || HostStatus::default().json(detail),
            |status| status.json(detail),
        )
    }

    pub(super) fn capacity_snapshot(
        &self,
        workers: &BTreeMap<String, super::Worker>,
        overrides: &BTreeMap<String, u16>,
    ) -> Result<Vec<super::ObservedWorkerCapacity>> {
        let hosts = self.hosts.read().expect("read host snapshot");
        workers
            .iter()
            .map(|(name, configured)| {
                let percent = overrides
                    .get(name)
                    .copied()
                    .unwrap_or(configured.cpu_allocation_percent);
                Self::worker_capacity(hosts.get(name), name, percent)
            })
            .collect()
    }

    pub(super) fn capacity_after_update(
        &self,
        name: &str,
        percent: u16,
    ) -> Result<super::ObservedWorkerCapacity> {
        let hosts = self.hosts.read().expect("read host snapshot");
        Self::worker_capacity(hosts.get(name), name, percent)
    }

    fn worker_capacity(
        status: Option<&HostStatus>,
        name: &str,
        percent: u16,
    ) -> Result<super::ObservedWorkerCapacity> {
        let empty = HostStatus::default();
        let status = status.unwrap_or(&empty);
        let capacity = status
            .capacity
            .as_ref()
            .map(|capacity| capacity.with_cpu_allocation_percent(percent))
            .transpose()?;
        Ok(super::ObservedWorkerCapacity {
            worker: super::WorkerCapacity {
                name: name.to_owned(),
                cpu_allocation_percent: percent,
                capacity,
            },
            state: status.state(),
            observed_at: status.observed_at,
            failed_at: status.failed_at,
        })
    }

    fn due_hosts(&self, mut names: Vec<String>, at: u64) -> Vec<String> {
        let hosts = self.hosts.read().expect("read host snapshot");
        let last_attempt = |name: &String| {
            hosts
                .get(name)
                .and_then(|status| status.failed_at.or(status.observed_at))
        };
        names.retain(|name| {
            last_attempt(name).is_none_or(|last| at.saturating_sub(last) >= HOST_COLLECTION_SECONDS)
        });
        names.sort_by_cached_key(last_attempt);
        names
    }

    pub(super) fn host_states(&self) -> BTreeMap<String, (&'static str, Option<u64>)> {
        self.hosts
            .read()
            .expect("read host snapshot")
            .iter()
            .map(|(name, status)| (name.clone(), (status.state(), status.observed_at)))
            .collect()
    }
}

pub(super) async fn collect_hosts(app: App) {
    let refresh = Duration::from_secs(HOST_COLLECTION_SECONDS);
    let mut interval = tokio::time::interval(Duration::from_secs(5));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        let names: Vec<_> = app.config.workers.keys().cloned().collect();
        let names = if app.config.shared_observations {
            match observation_store::due("host", names, refresh).await {
                Ok(names) => names,
                Err(error) => {
                    eprintln!("VMOtter host observation schedule: {error:#}");
                    continue;
                }
            }
        } else {
            app.fleet.due_hosts(names, epoch_seconds_or_zero())
        };
        if names.is_empty() {
            continue;
        }
        let overrides = match tokio::task::spawn_blocking(crate::compute::allocation::worker_cpu_allocations).await {
            Ok(Ok(overrides)) => overrides,
            error => {
                eprintln!("VMOtter host collection could not read CPU policy: {error:?}");
                continue;
            }
        };
        let mut workers = names.into_iter();
        let mut probes = tokio::task::JoinSet::new();
        loop {
            while probes.len() < HOST_PROBES {
                let Some(name) = workers.next() else {
                    break;
                };
                let config = app.config.clone();
                let percent = overrides
                    .get(&name)
                    .copied()
                    .unwrap_or(config.workers[&name].cpu_allocation_percent);
                let app = app.clone();
                probes.spawn(async move {
                    match Collection::begin(config.shared_observations, "host", &name, refresh)
                        .await
                    {
                        Ok(Collection::Local) => {
                            let probe = super::probe_worker_capacity(&config, name, percent).await;
                            super::installation::record_compute(&app, &probe.name, probe.capacity.is_some()).await;
                            Some(probe)
                        }
                        Ok(Collection::Shared(lease)) => {
                            let probe = super::probe_worker_capacity(&config, name, percent).await;
                            super::installation::record_compute(&app, &probe.name, probe.capacity.is_some()).await;
                            if let Err(error) = lease
                                .publish(probe.capacity.map(|capacity| json!(capacity)))
                                .await
                            {
                                eprintln!("VMOtter shared host observation: {error:#}");
                            }
                            None
                        }
                        Ok(Collection::Skip) => None,
                        Err(error) => {
                            eprintln!("VMOtter host observation lock: {error:#}");
                            None
                        }
                    }
                });
            }
            let Some(result) = probes.join_next().await else {
                break;
            };
            if let Ok(Some(probe)) = result {
                let mut hosts = app.fleet.hosts.write().expect("write host snapshot");
                let status = hosts.entry(probe.name).or_default();
                if let Some(capacity) = probe.capacity {
                    *status = HostStatus {
                        capacity: Some(capacity),
                        observed_at: Some(epoch_seconds_or_zero()),
                        failed_at: None,
                    };
                } else {
                    status.failed_at = Some(epoch_seconds_or_zero());
                }
            }
        }
    }
}

#[derive(Default)]
struct Reports {
    entries: BTreeMap<String, ClusterStatus>,
    revision: u64,
}

#[derive(Default, Deserialize)]
pub(super) struct Scope {
    cluster: Option<String>,
    region: Option<String>,
}

fn configured(app: &App) -> Vec<&str> {
    app.config
        .worker_cluster
        .iter()
        .map(|_| "default")
        .chain(app.config.admin_clusters.keys().map(String::as_str))
        .collect()
}

fn selected<'a>(app: &'a App, cluster: Option<&str>) -> Result<Vec<&'a str>, ApiError> {
    let ids = configured(app);
    if let Some(id) = cluster {
        let id = ids
            .into_iter()
            .find(|entry| *entry == id)
            .ok_or((StatusCode::NOT_FOUND, "Cluster not found."))?;
        return Ok(vec![id]);
    }
    Ok(ids)
}

#[derive(Clone, Default)]
struct ClusterStatus {
    report: Option<Arc<Value>>,
    observed_at: Option<u64>,
    failed_at: Option<u64>,
}

impl Fleet {
    fn status(&self, ids: &[&str]) -> (u64, Vec<ClusterStatus>) {
        let reports = self.clusters.read().expect("read fleet snapshot");
        (
            reports.revision,
            ids.iter()
                .map(|id| reports.entries.get(*id).cloned().unwrap_or_default())
                .collect(),
        )
    }
}

fn validate_report(mut report: Value) -> Result<Value> {
    for resource in ["nodes", "pods"] {
        let items = report[resource]
            .as_array_mut()
            .context("invalid Kubernetes report")?;
        ensure!(
            items.iter().all(|row| row["name"].as_str().is_some()
                && row["ready"].is_boolean()
                && if resource == "nodes" {
                    row["master"].is_boolean()
                        && (row["worker"].is_null() || row["worker"].is_boolean())
                } else {
                    row["namespace"].is_string() && row["phase"].is_string()
                }),
            "incomplete Kubernetes report"
        );
        items.sort_unstable_by(|a, b| {
            a["namespace"]
                .as_str()
                .cmp(&b["namespace"].as_str())
                .then_with(|| a["name"].as_str().cmp(&b["name"].as_str()))
        });
        ensure!(
            items
                .windows(2)
                .all(|pair| pair[0]["name"] != pair[1]["name"]
                    || pair[0]["namespace"] != pair[1]["namespace"]),
            "duplicate Kubernetes object"
        );
        if resource == "nodes" {
            let mut node_uids = BTreeSet::new();
            ensure!(
                items
                    .iter()
                    .filter_map(|row| row["uid"].as_str())
                    .all(|uid| node_uids.insert(uid)),
                "duplicate Kubernetes Node UID"
            );
        }
    }
    let mut running_by_node = BTreeMap::<String, usize>::new();
    for pod in report["pods"].as_array().expect("validated pods") {
        if pod["phase"] == "Running"
            && let Some(name) = pod["node"].as_str()
        {
            *running_by_node.entry(name.to_owned()).or_default() += 1;
        }
    }
    for node in report["nodes"].as_array_mut().expect("validated nodes") {
        let name = node["name"].as_str().expect("validated node name");
        node["running_pods"] = json!(running_by_node.get(name).copied().unwrap_or_default());
    }
    Ok(report)
}

pub(super) async fn collect(app: App) {
    for (id, cluster) in app
        .config
        .worker_cluster
        .iter()
        .map(|cluster| ("default", cluster))
        .chain(
            app.config
                .admin_clusters
                .iter()
                .map(|(id, cluster)| (id.as_str(), cluster)),
        )
    {
        let (app, id, cluster) = (app.clone(), id.to_owned(), cluster.clone());
        tokio::spawn(async move { collect_cluster(app, id, cluster).await });
    }
}

async fn collect_cluster(app: App, id: String, cluster: super::worker_cluster::Cluster) {
    let refresh = Duration::from_secs(COLLECTION_SECONDS);
    let mut interval = observation_store::poll_interval(app.config.shared_observations, refresh);
    loop {
        interval.tick().await;
        let lease = match Collection::begin(app.config.shared_observations, "cluster", &id, refresh)
            .await
        {
            Ok(Collection::Skip) => continue,
            Ok(lease) => lease,
            Err(error) => {
                eprintln!("VMOtter cluster observation lock: {error:#}");
                continue;
            }
        };
        let result = cluster
            .authority_report("overview")
            .await
            .and_then(validate_report);
        if app.observation_master.is_some() && let Ok(report) = &result {
            let samples: Vec<_> = report["nodes"].as_array().into_iter().flatten().filter_map(|row| {
                let name = row["name"].as_str()?;
                let uid = row["uid"].as_str()?;
                let sampled = time::OffsetDateTime::parse(
                    row["sampled"].as_str()?, &time::format_description::well_known::Rfc3339,
                ).ok()?;
                let sampled_ms = i64::try_from(sampled.unix_timestamp_nanos() / 1_000_000).ok()?;
                let role = if row["master"].as_bool()? { "master" } else { "worker" };
                Some(json!({
                    "cluster": id, "host": name, "uid": uid, "sampled_ms": sampled_ms, "role": role,
                    "cpu": row["cpu"], "used_cpu": row["usedCpu"], "memory": row["memory"],
                    "used_memory": row["usedMemory"], "rx": row["rx"], "tx": row["tx"]
                }))
            }).collect();
            if !samples.is_empty() {
                let published = tokio::task::spawn_blocking(move || -> Result<()> {
                    let mut db = crate::storage::connect()?;
                    db.execute(
                        "SELECT vmotter.append_observation_journal('installation_metric',NULL,i.id,
                             'vks_node',(sample->>'sampled_ms')::bigint,sample - 'sampled_ms')
                         FROM vmotter.fleet_installation i CROSS JOIN jsonb_array_elements($1) sample
                         WHERE i.singleton AND (sample->>'sampled_ms')::bigint BETWEEN
                             extract(epoch FROM now())*1000-180000 AND extract(epoch FROM now())*1000+5000",
                        &[&json!(samples)],
                    )?;
                    Ok(())
                }).await;
                if !matches!(published, Ok(Ok(()))) {
                    eprintln!("VMOtter could not save Kubernetes node observations");
                }
            }
        }
        if let Collection::Shared(lease) = lease {
            if let Err(error) = lease
                .publish(
                    result
                        .inspect_err(|error| {
                            eprintln!("VMOtter fleet collection for {id}: {error:#}")
                        })
                        .ok(),
                )
                .await
            {
                eprintln!("VMOtter shared cluster observation: {error:#}");
            }
            continue;
        }
        let mut reports = app.fleet.clusters.write().expect("write fleet snapshot");
        let current = reports.entries.entry(id.clone()).or_default();
        match result {
            Ok(report) => {
                *current = ClusterStatus {
                    report: Some(Arc::new(report)),
                    observed_at: Some(epoch_seconds_or_zero()),
                    failed_at: None,
                }
            }
            Err(error) => {
                eprintln!("VMOtter fleet collection for {id}: {error:#}");
                current.failed_at = Some(epoch_seconds_or_zero());
            }
        }
        reports.revision = reports.revision.wrapping_add(1);
    }
}

pub(super) async fn mirror(app: App) {
    let mut keys: Vec<_> = configured(&app)
        .into_iter()
        .map(|id| ("cluster", id.to_owned()))
        .chain(
            app.config
                .workers
                .keys()
                .cloned()
                .map(|name| ("host", name)),
        )
        .collect();
    if app.config.log_storage.is_some() {
        keys.push(("storage", "logs".into()));
    }
    let mut versions = BTreeMap::new();
    let mut interval = crate::clock::delayed_interval(Duration::from_secs(2));
    loop {
        interval.tick().await;
        let requested: Vec<_> = keys.iter().map(|(kind,source)| {
            json!({"kind":kind,"source":source,"revision":versions.get(&(*kind,source.clone())).copied().unwrap_or(0u64)})
        }).collect();
        let updates = match observation_store::updates(json!(requested)).await {
            Ok(updates) => updates,
            Err(error) => {
                eprintln!("VMOtter shared observation refresh: {error:#}");
                continue;
            }
        };
        let mut changed_clusters = Vec::new();
        for update in updates {
            match update.kind.as_str() {
                "cluster" => {
                    versions.insert(("cluster", update.source.clone()), update.revision);
                    let state = ClusterStatus {
                        report: update.sample.map(Arc::new),
                        observed_at: update.observed_at,
                        failed_at: update.failed_at,
                    };
                    changed_clusters.push((update.source, state));
                }
                "host" => {
                    versions.insert(("host", update.source.clone()), update.revision);
                    let capacity = update
                        .sample
                        .and_then(|data| serde_json::from_value(data).ok());
                    app.fleet
                        .hosts
                        .write()
                        .expect("write host snapshot")
                        .insert(
                            update.source,
                            HostStatus {
                                capacity,
                                observed_at: update.observed_at,
                                failed_at: update.failed_at,
                            },
                        );
                }
                "storage" => {
                    versions.insert(("storage", update.source), update.revision);
                    super::log_storage::hydrate(&app, update.sample);
                }
                _ => {}
            }
        }
        if !changed_clusters.is_empty() {
            let mut reports = app.fleet.clusters.write().expect("write fleet snapshot");
            reports.entries.extend(changed_clusters);
            // Deterministic across readers behind a load balancer. Keep it
            // within JavaScript's exact integer range for the paging token.
            reports.revision = versions
                .iter()
                .filter(|((kind, _), _)| *kind == "cluster")
                .fold(0u64, |sum, (_, version)| sum.wrapping_add(*version))
                & ((1u64 << 53) - 1);
        }
    }
}

fn state(snapshots: &[ClusterStatus]) -> &'static str {
    if snapshots.is_empty() {
        return "disabled";
    }
    if snapshots
        .iter()
        .any(|snapshot| snapshot.failed_at.is_some())
    {
        return "failed";
    }
    if snapshots
        .iter()
        .any(|snapshot| snapshot.observed_at.is_none())
    {
        return "collecting";
    }
    if snapshots
        .iter()
        .filter_map(|snapshot| snapshot.observed_at)
        .any(|at| epoch_seconds_or_zero().saturating_sub(at) >= COLLECTION_SECONDS * 2)
    {
        return "stale";
    }
    "current"
}

pub(super) fn cluster_vm_links(app: &App, cluster: Option<&str>) -> Result<Value, ApiError> {
    let ids = selected(app, cluster)?;
    let (_, snapshots) = app.fleet.status(&ids);
    Ok(confirmed_vm_links(&ids, &snapshots))
}

fn confirmed_vm_links(ids: &[&str], snapshots: &[ClusterStatus]) -> Value {
    let mut links = Vec::new();
    for (id, snapshot) in ids.iter().zip(snapshots) {
        if state(std::slice::from_ref(snapshot)) != "current" {
            continue;
        }
        if let Some(report) = &snapshot.report {
            for node in report["nodes"].as_array().expect("validated nodes") {
                if let (Some(Ok(uid)), Some(Ok(vm))) = (
                    node["uid"].as_str().map(uuid::Uuid::parse_str),
                    node["vm_id"].as_str().map(uuid::Uuid::parse_str),
                ) {
                    links.push(json!({"cluster":id,"uid":uid,"vm":vm,"name":node["name"],
                                      "running_pods":node["running_pods"]}));
                }
            }
        }
    }
    json!(links)
}

pub(super) async fn legacy_overview(
    State(app): State<App>,
    Query(scope): Query<Scope>,
) -> Result<Json<Value>, ApiError> {
    let id = scope
        .cluster
        .as_deref()
        .or_else(|| configured(&app).first().copied())
        .ok_or((StatusCode::CONFLICT, "Kubernetes is not configured."))?;
    let ids = selected(&app, Some(id))?;
    let (_, snapshots) = app.fleet.status(&ids);
    let snapshot = &snapshots[0];
    let mut report = snapshot.report.as_deref().cloned().ok_or((
        StatusCode::SERVICE_UNAVAILABLE,
        "Waiting for the first Kubernetes report.",
    ))?;
    if let Some(region) = scope.region.as_deref() {
        let registry = region_registry(Some(region)).await?;
        let node_regions: BTreeMap<String, &str> = registry
            .node_locations(&report)
            .into_iter()
            .map(|(name, location)| (name.to_owned(), location))
            .collect();
        let in_region = |name: &Value| {
            name.as_str()
                .and_then(|name| node_regions.get(name).copied())
                .unwrap_or(UNASSIGNED)
                == region
        };
        report["nodes"]
            .as_array_mut()
            .expect("validated nodes")
            .retain(|row| in_region(&row["name"]));
        report["pods"]
            .as_array_mut()
            .expect("validated pods")
            .retain(|row| in_region(&row["node"]));
        report["region_name"] = json!(registry.regions[region].name);
        report["scope_revision"] =
            json!(registry.scoped_revision(snapshot.observed_at.unwrap_or_default(), region));
    }
    report["observed_at"] = json!(snapshot.observed_at);
    report["cluster"] = json!(id);
    report["collection_state"] = json!(state(&snapshots));
    Ok(Json(report))
}

const WORKLOAD_KINDS: &[&str] = &[
    "Deployment",
    "StatefulSet",
    "DaemonSet",
    "Job",
    "CronJob",
    "ReplicaSet",
    "ReplicationController",
    "Pod",
    "External",
    "Unknown",
];

fn workload_kind(row: &Value) -> &str {
    row["workload"]["kind"]
        .as_str()
        .filter(|kind| WORKLOAD_KINDS.contains(kind))
        .unwrap_or("Unknown")
}

const UNASSIGNED: &str = "unassigned";

#[derive(Default)]
struct Registry {
    regions: BTreeMap<String, RegionCounts>,
    hosts: BTreeMap<String, RegisteredHost>,
    placements: BTreeMap<String, BTreeMap<String, Option<String>>>,
}

#[derive(Deserialize)]
struct RegisteredHost {
    id: uuid::Uuid,
    region: Option<String>,
}

#[derive(Serialize)]
struct HostIssue<'a> {
    host_id: Option<uuid::Uuid>,
    name: &'a str,
    state: &'static str,
    linked_nodes: usize,
    not_ready_nodes: usize,
}

#[derive(Default, Serialize)]
struct RegionCounts {
    name: Option<String>,
    configured_hosts: usize,
    reachable_hosts: usize,
    host_health: BTreeMap<&'static str, usize>,
    latest_host_observation: Option<u64>,
    nodes: usize,
    ready_nodes: usize,
    current_not_ready_nodes: usize,
    running_pods: usize,
    pending_pods: usize,
    clusters: BTreeSet<String>,
}

impl Registry {
    fn load() -> Result<Self> {
        let mut db = crate::storage::connect()?;
        let mut registry = Self::default();
        let row = db.query_one(
            "WITH located_hosts AS (
                SELECT h.id,h.worker_name,z.region_id FROM vmotter.fleet_hosts h
                LEFT JOIN vmotter.fleet_sites s ON s.id=h.site_id
                LEFT JOIN vmotter.network_zones z ON z.id=s.zone_id
            )
            SELECT (SELECT coalesce(jsonb_object_agg(id::text,name),'{}') FROM vmotter.network_regions),
                   (SELECT coalesce(jsonb_object_agg(worker_name,jsonb_build_object('id',id,'region',region_id)),'{}') FROM located_hosts),
                   (SELECT coalesce(jsonb_agg(jsonb_build_array(j.worker_node_uid,j.result->>'id',h.worker_name)),'[]')
                    FROM vmotter.jobs j JOIN located_hosts h ON h.worker_name=j.host
                    WHERE j.status='succeeded' AND j.deletion_state IS NULL AND j.worker_node_uid IS NOT NULL
                      AND j.result->>'id' IS NOT NULL)",
            &[],
        )?;
        let regions: BTreeMap<String, String> = serde_json::from_value(row.get(0))?;
        registry
            .regions
            .extend(regions.into_iter().map(|(id, name)| {
                (
                    id,
                    RegionCounts {
                        name: Some(name),
                        ..Default::default()
                    },
                )
            }));
        registry
            .regions
            .insert(UNASSIGNED.into(), RegionCounts::default());
        registry.hosts = serde_json::from_value(row.get(1))?;
        let placements: Vec<(String, String, String)> = serde_json::from_value(row.get(2))?;
        for (uid, vm, worker) in placements {
            registry
                .placements
                .entry(uid)
                .or_default()
                .entry(vm)
                .and_modify(|value| *value = None)
                .or_insert(Some(worker));
        }
        Ok(registry)
    }

    fn scoped_revision(&self, revision: u64, region: &str) -> u64 {
        let mut hash = DefaultHasher::new();
        (revision, region, &self.placements).hash(&mut hash);
        for (host, registered) in &self.hosts {
            (host, &registered.region).hash(&mut hash);
        }
        hash.finish() & ((1 << 53) - 1)
    }

    fn node_host(&self, node: &Value) -> Option<&str> {
        self.placements
            .get(node["uid"].as_str()?)?
            .get(node["vm_id"].as_str()?)?
            .as_deref()
    }

    fn host_region(&self, worker: &str) -> &str {
        self.hosts
            .get(worker)
            .and_then(|entry| entry.region.as_deref())
            .unwrap_or(UNASSIGNED)
    }

    fn node_region(&self, node: &Value) -> &str {
        self.node_host(node)
            .map(|host| self.host_region(host))
            .unwrap_or(UNASSIGNED)
    }

    fn node_locations<'registry, 'report>(
        &'registry self,
        report: &'report Value,
    ) -> BTreeMap<&'report str, &'registry str> {
        report["nodes"]
            .as_array()
            .expect("validated nodes")
            .iter()
            .map(|row| {
                (
                    row["name"].as_str().expect("validated node name"),
                    self.node_region(row),
                )
            })
            .collect()
    }
}

#[derive(Default, Serialize)]
struct ClusterCounts {
    nodes: usize,
    ready_nodes: usize,
    control_plane_nodes: usize,
    ready_masters: usize,
    worker_nodes: usize,
    pods: usize,
    running_pods: usize,
    ready_pods: usize,
    pending_pods: usize,
    workloads: BTreeMap<String, usize>,
}

impl ClusterCounts {
    fn include_node(&mut self, row: &Value) {
        self.nodes += 1;
        self.ready_nodes += usize::from(row["ready"] == true);
        self.control_plane_nodes += usize::from(row["master"] == true);
        self.ready_masters += usize::from(row["master"] == true && row["ready"] == true);
        self.worker_nodes += usize::from(row["worker"].as_bool().unwrap_or(row["master"] == false));
    }

    fn include_pod(&mut self, row: &Value) {
        self.pods += 1;
        self.ready_pods += usize::from(row["ready"] == true);
        self.pending_pods += usize::from(row["phase"] == "Pending");
        if row["phase"] == "Running" {
            self.running_pods += 1;
            *self.workloads.entry(workload_kind(row).into()).or_default() += 1;
        }
    }

    fn merge(&mut self, counts: Self) {
        self.nodes += counts.nodes;
        self.ready_nodes += counts.ready_nodes;
        self.control_plane_nodes += counts.control_plane_nodes;
        self.ready_masters += counts.ready_masters;
        self.worker_nodes += counts.worker_nodes;
        self.pods += counts.pods;
        self.running_pods += counts.running_pods;
        self.ready_pods += counts.ready_pods;
        self.pending_pods += counts.pending_pods;
        for (kind, value) in counts.workloads {
            *self.workloads.entry(kind).or_default() += value;
        }
    }
}

#[derive(Serialize)]
struct ClusterRow<'a> {
    id: &'a str,
    cluster_state: &'static str,
    observed_at: Option<u64>,
    failed_at: Option<u64>,
    counts: Option<ClusterCounts>,
}

fn scoped_cluster<'a>(
    id: &'a str,
    snapshot: &ClusterStatus,
    registry: Option<&Registry>,
    filter: Option<&str>,
    regions: &mut BTreeMap<String, RegionCounts>,
) -> Option<ClusterRow<'a>> {
    let collection_state = state(std::slice::from_ref(snapshot));
    let counts = snapshot.report.as_deref().map(|report| {
        let locations = registry.map(|registry| registry.node_locations(report));
        let location = |name: Option<&str>| {
            name.and_then(|name| locations.as_ref()?.get(name).copied())
                .unwrap_or(UNASSIGNED)
        };
        let mut counts = ClusterCounts::default();
        for node in report["nodes"].as_array().expect("validated nodes") {
            let region = location(node["name"].as_str());
            if let Some(row) = regions.get_mut(region) {
                row.nodes += 1;
                row.ready_nodes += usize::from(node["ready"] == true);
                row.current_not_ready_nodes +=
                    usize::from(collection_state == "current" && node["ready"] == false);
                row.clusters.insert(id.into());
            }
            if filter.is_none_or(|value| value == region) {
                counts.include_node(node);
            }
        }
        for pod in report["pods"].as_array().expect("validated pods") {
            let region = location(pod["node"].as_str());
            if let Some(row) = regions.get_mut(region) {
                row.running_pods += usize::from(pod["phase"] == "Running");
                row.pending_pods += usize::from(pod["phase"] == "Pending");
            }
            if filter.is_none_or(|value| value == region) {
                counts.include_pod(pod);
            }
        }
        counts
    });
    if filter.is_some()
        && counts
            .as_ref()
            .is_none_or(|counts| counts.nodes == 0 && counts.pods == 0)
    {
        return None;
    }
    Some(ClusterRow {
        id,
        counts,
        cluster_state: collection_state,
        observed_at: snapshot.observed_at,
        failed_at: snapshot.failed_at,
    })
}

pub(super) fn validate_region(region: Option<&str>) -> Result<(), ApiError> {
    if region.is_some_and(|value| value != UNASSIGNED && uuid::Uuid::parse_str(value).is_err()) {
        return Err((StatusCode::BAD_REQUEST, "Invalid fleet region."));
    }
    Ok(())
}

async fn region_registry(region: Option<&str>) -> Result<Registry, ApiError> {
    validate_region(region)?;
    let registry = tokio::task::spawn_blocking(Registry::load)
        .await
        .map_err(internal)?
        .map_err(internal)?;
    if region.is_some_and(|id| !registry.regions.contains_key(id)) {
        return Err((StatusCode::NOT_FOUND, "Fleet region not found."));
    }
    Ok(registry)
}

fn shared_supply(report: Option<&Value>) -> Result<Value> {
    let nodes = report.map(|report| &report["nodes"]);
    let rows = crate::storage::connect()?.query(include_str!(concat!(env!("OUT_DIR"), "/vks_supply.sql")), &[&nodes])?;
    let groups: Vec<_> = rows
        .iter()
        .map(|row| {
            json!({
                "id": row.get::<_,String>("id"),
                "name": row.get::<_,String>("name"),
                "project": row.get::<_,String>("project_id"),
                "desired": row.get::<_,i32>("desired_count"),
                "provisioned": row.get::<_,i64>("provisioned"),
                "ready": row.get::<_,Option<i64>>("confirmed_ready"),
                "vcpus": row.get::<_,i64>("cpu"),
                "memory_mib": row.get::<_,i64>("memory"),
                "disk_gib": row.get::<_,i64>("disk"),
            })
        })
        .collect();
    let masters = nodes.and_then(Value::as_array).map(|items| {
        let mut counts = ClusterCounts::default();
        for node in items {
            counts.include_node(node);
        }
        json!({"total": counts.control_plane_nodes, "ready": counts.ready_masters})
    });
    let active = groups.iter().filter(|group| group["desired"].as_i64().unwrap_or(0) > 0);
    let desired_workers: i64 = active.clone().filter_map(|group| group["desired"].as_i64()).sum();
    let ready_workers = masters.as_ref().map(|_| active.clone().filter_map(|group| group["ready"].as_i64()).sum::<i64>());
    let running_pods = report.and_then(|report| report["pods"].as_array()).map(|pods| {
        let mut total = 0;
        let mut project = 0;
        for pod in pods.iter().filter(|pod| pod["phase"] == "Running") {
            total += 1;
            if pod["namespace"].as_str().is_some_and(|namespace| {
                namespace == super::PROJECT_NAMESPACE || namespace.strip_prefix("vmotter-project-")
                    .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok())
            }) {
                project += 1;
            }
        }
        json!({"project":project, "total":total})
    });
    Ok(json!({"masters":masters,"groups":groups,"active_groups":active.count(),
        "managed_workers":{"ready":ready_workers,"desired":desired_workers}, "running_pods":running_pods}))
}

pub(super) async fn summary(
    State(app): State<App>,
    Query(scope): Query<Scope>,
) -> Result<Json<Value>, ApiError> {
    let ids = selected(&app, scope.cluster.as_deref())?;
    let (_, snapshots) = app.fleet.status(&ids);
    let links = confirmed_vm_links(&ids, &snapshots);
    let managed = app.config.worker_cluster.is_some() && ids.contains(&"default");
    let supply = if managed {
        let report = ids
            .iter()
            .zip(&snapshots)
            .find(|(id, snapshot)| {
                **id == "default" && state(std::slice::from_ref(*snapshot)) == "current"
            })
            .and_then(|(_, snapshot)| snapshot.report.clone());
        tokio::task::spawn_blocking(move || shared_supply(report.as_deref()))
            .await
            .map_err(internal)?
            .ok()
    } else {
        None
    };
    let all_clusters = scope.cluster.is_none();
    let region = scope.region.clone();
    let (edge_bytes, managed_clusters) = tokio::task::spawn_blocking(move || -> Result<_> {
        let mut db = crate::storage::connect()?;
        let edge_bytes = super::edge::observed_edge_bytes(&mut db).ok().flatten();
        let clusters = if all_clusters {
            db.query_one(
                include_str!(concat!(env!("OUT_DIR"), "/vks_monitor_clusters.sql")),
                &[&region],
            )
            .ok()
            .map(|row| row.get::<_, Value>(0))
        } else {
            None
        };
        Ok((edge_bytes, clusters))
    })
    .await
    .map_err(internal)?
    .unwrap_or_default();
    let network_scope = scope.cluster.clone();
    let network_region = scope.region.clone();
    let workers: Vec<_> = app.config.workers.keys().cloned().collect();
    let mut registry = region_registry(scope.region.as_deref()).await?;
    let network_workers = workers.clone();
    let networks = tokio::task::spawn_blocking(move || {
        super::network_evidence::totals(network_workers, network_scope, network_region, links)
    })
    .await
    .map_err(internal)?
    .ok();
    let site_config = app.config.clone();
    let site_region = scope.region.clone();
    let site_inventory =
        tokio::task::spawn_blocking(move || super::site::inventory(&site_config, site_region))
            .await
            .map_err(internal)?;
    let mut inventory = match site_inventory {
        Ok(value) => value,
        Err(error) => {
            eprintln!("Site inventory unavailable: {error}");
            Value::Null
        }
    };
    if let Some(machines) = inventory["servers"].as_array_mut() {
        for machine in machines {
            if let Some(worker) = machine["worker_name"]
                .as_str()
                .filter(|name| app.config.workers.contains_key(*name))
            {
                let observation = app.fleet.host_observation(worker, true);
                machine["observation"] = observation;
            }
        }
    }
    let host_states = app.fleet.host_states();
    let mut regions = std::mem::take(&mut registry.regions);
    let filter = scope.region.as_deref();
    let mut issues = BTreeMap::new();
    for worker in &workers {
        let region = registry.host_region(worker);
        let counts = regions.get_mut(region).expect("registered region");
        let (health, observed) = host_states
            .get(worker)
            .copied()
            .unwrap_or(("collecting", None));
        counts.configured_hosts += 1;
        *counts.host_health.entry(health).or_default() += 1;
        counts.reachable_hosts += usize::from(health == "current");
        counts.latest_host_observation = counts.latest_host_observation.max(observed);
        if matches!(health, "failed" | "stale") && filter.is_none_or(|id| id == region) {
            issues.insert(
                worker.as_str(),
                HostIssue {
                    host_id: registry.hosts.get(worker).map(|host| host.id),
                    name: worker,
                    state: health,
                    linked_nodes: 0,
                    not_ready_nodes: 0,
                },
            );
        }
    }
    for snapshot in &snapshots {
        if state(std::slice::from_ref(snapshot)) != "current" {
            continue;
        }
        if let Some(report) = &snapshot.report {
            for node in report["nodes"].as_array().expect("validated nodes") {
                if let Some(issue) = registry
                    .node_host(node)
                    .and_then(|host| issues.get_mut(host))
                {
                    issue.linked_nodes += 1;
                    issue.not_ready_nodes += usize::from(node["ready"] == false);
                }
            }
        }
    }
    let mut issues: Vec<_> = issues.into_values().collect();
    issues.sort_by_key(|row| {
        (
            row.state != "failed",
            std::cmp::Reverse(row.not_ready_nodes),
            row.name,
        )
    });
    issues.truncate(8);
    let mut aggregate = ClusterCounts::default();
    let mut configured_clusters = 0;
    let mut current_not_ready_nodes = 0;
    let mut cluster_health = BTreeMap::new();
    for (id, snapshot) in ids.iter().zip(&snapshots) {
        if let Some(row) = scoped_cluster(id, snapshot, Some(&registry), filter, &mut regions) {
            configured_clusters += 1;
            *cluster_health.entry(row.cluster_state).or_insert(0usize) += 1;
            if let Some(counts) = row.counts {
                if row.cluster_state == "current" {
                    current_not_ready_nodes += counts.nodes - counts.ready_nodes;
                }
                aggregate.merge(counts);
            }
        }
    }
    let visible_regions = || {
        regions
            .iter()
            .filter(|(id, _)| filter.is_none_or(|value| value == *id))
    };
    let registered_regions = visible_regions()
        .filter(|(id, _)| id.as_str() != UNASSIGNED)
        .count();
    let reachable_hosts: usize = visible_regions().map(|(_, row)| row.reachable_hosts).sum();
    let configured_hosts: usize = visible_regions().map(|(_, row)| row.configured_hosts).sum();
    let mut host_health = BTreeMap::new();
    for (_, region) in visible_regions() {
        for (key, value) in &region.host_health {
            *host_health.entry(key).or_insert(0usize) += value;
        }
    }
    let active_regions = (registered_regions > 0).then(|| {
        visible_regions()
            .filter(|(id, row)| id.as_str() != UNASSIGNED && row.reachable_hosts > 0)
            .count()
    });
    let counts = snapshots.iter().any(|item| item.report.is_some()).then(|| {
        json!({
            "nodes": aggregate.nodes, "ready_nodes": aggregate.ready_nodes,
            "running_pods": aggregate.running_pods, "ready_pods": aggregate.ready_pods,
            "pending_pods": aggregate.pending_pods, "workloads": aggregate.workloads,
        })
    });
    let mut rows: Vec<_> = regions
        .iter()
        .filter(|(id, row)| {
            id.as_str() != UNASSIGNED
                || row.configured_hosts + row.nodes + row.running_pods + row.pending_pods > 0
                || filter == Some(UNASSIGNED)
        })
        .collect();
    rows.sort_by_key(|(_, row)| {
        (
            std::cmp::Reverse(
                row.current_not_ready_nodes + row.host_health.get("failed").copied().unwrap_or(0),
            ),
            row.name.as_deref(),
        )
    });
    let regional_rows: Vec<_> = rows
        .into_iter()
        .map(|(id, row)| {
            let mut value = json!(row);
            value["id"] = json!(id);
            value
        })
        .collect();
    Ok(Json(json!({
        "site_inventory": inventory,
        "edge_bytes_global":edge_bytes,
        "managed_clusters": managed_clusters, "managed_vks": managed, "vks_global": supply,
        "configured_hosts": configured_hosts,
        "host_health": host_health,
        "host_issues": issues,
        "current_not_ready_nodes": current_not_ready_nodes,
        "configured_clusters": configured_clusters,
        "cluster_health": cluster_health,
        "clusters": configured(&app),
        "regions": regional_rows,
        "registration": {"regions": registered_regions, "zones": networks.as_ref().map(|row| &row["registered_zones"]), "vpcs": networks.as_ref().map(|row| &row["registered_vpcs"])},
        "active_regions": active_regions,
        "reachable_hosts": reachable_hosts,
        "connected_vpcs": networks.as_ref().filter(|value| value["bound_ports"].as_u64().unwrap_or(0) > 0).map(|value| &value["connected_vpcs"]),
        "network_observation": networks,
        "cluster_state": state(&snapshots),
        "observed_at": snapshots.iter().filter_map(|snapshot| snapshot.observed_at).min(),
        "failed_at": snapshots.iter().filter_map(|snapshot| snapshot.failed_at).max(),
        "counts": counts,
    })))
}

pub(super) async fn node(
    State(app): State<App>,
    Path((cluster, name)): Path<(String, String)>,
    Query(scope): Query<Scope>,
) -> Result<Json<Value>, ApiError> {
    let ids = selected(&app, Some(&cluster))?;
    let (_, snapshots) = app.fleet.status(&ids);
    let snapshot = &snapshots[0];
    let collection_state = state(&snapshots);
    let report = snapshot.report.as_ref().ok_or((
        StatusCode::SERVICE_UNAVAILABLE,
        "Waiting for the first Kubernetes report.",
    ))?;
    let record = report["nodes"]
        .as_array()
        .expect("validated nodes")
        .iter()
        .find(|row| row["name"] == name)
        .cloned()
        .ok_or((StatusCode::NOT_FOUND, "Kubernetes node not found."))?;
    if let Some(region) = scope.region.as_deref()
        && region_registry(Some(region)).await?.node_region(&record) != region
    {
        return Err((StatusCode::NOT_FOUND, "Kubernetes node not found."));
    }
    let placement = match (
        record["uid"].as_str().map(str::to_owned),
        record["vm_id"]
            .as_str()
            .and_then(|id| uuid::Uuid::parse_str(id).ok()),
    ) {
        (Some(uid), Some(vm)) if collection_state == "current" => {
            let vm = vm.to_string();
            tokio::task::spawn_blocking(move || -> Result<Option<Value>> {
                Ok(crate::storage::connect()?
                    .query_opt(
                        "SELECT jsonb_build_object(
                         'vm_id', j.result->>'id', 'vm_name', j.name, 'host', j.host,
                         'host_id', h.id, 'site', s.name, 'zone', z.name, 'region', r.name)
                     FROM vmotter.jobs j
                     LEFT JOIN vmotter.fleet_hosts h ON h.worker_name=j.host
                     LEFT JOIN vmotter.fleet_sites s ON s.id=h.site_id
                     LEFT JOIN vmotter.network_zones z ON z.id=s.zone_id
                     LEFT JOIN vmotter.network_regions r ON r.id=z.region_id
                     WHERE j.worker_node_uid=$1 AND j.result->>'id'=$2
                         AND j.status='succeeded' AND j.deletion_state IS NULL",
                        &[&uid, &vm],
                    )?
                    .map(|row| row.get(0)))
            })
            .await
            .map_err(internal)?
            .map_err(internal)?
        }
        _ => None,
    };
    let pods = report["pods"]
        .as_array()
        .expect("validated pods")
        .iter()
        .filter(|pod| pod["node"] == name)
        .count();
    Ok(Json(json!({
        "node": record, "cluster": cluster, "cluster_state": collection_state,
        "observed_at": snapshot.observed_at, "pod_count": pods, "placement": placement,
    })))
}

#[derive(Deserialize)]
pub(super) struct ListQuery {
    worker: Option<String>,
    region: Option<String>,
    node: Option<String>,
    workload: Option<String>,
    cluster: Option<String>,
    revision: Option<u64>,
    q: Option<String>,
    status: Option<String>,
    offset: Option<usize>,
    limit: Option<usize>,
    observed_at: Option<u64>,
}

impl ListQuery {
    fn page_size(&self) -> Result<usize, ApiError> {
        match self.limit.unwrap_or(MONITOR_PAGE_SIZE as usize) {
            size @ (25 | 50 | 100) => Ok(size),
            _ => Err((StatusCode::BAD_REQUEST, "Unsupported fleet page size.")),
        }
    }
}

pub(super) async fn clusters(
    State(app): State<App>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Value>, ApiError> {
    let page_size = query.page_size()?;
    let ids = selected(&app, query.cluster.as_deref())?;
    let (mut revision, snapshots) = app.fleet.status(&ids);
    let registry = match query.region.as_deref() {
        Some(region) => {
            let registry = region_registry(Some(region)).await?;
            revision = registry.scoped_revision(revision, region);
            Some(registry)
        }
        None => None,
    };
    let filter = query.status.as_deref().unwrap_or("all");
    let term = query.q.as_deref().unwrap_or("").trim();
    if !matches!(
        filter,
        "all" | "current" | "collecting" | "stale" | "failed"
    ) || term.len() > 253
    {
        return Err((StatusCode::BAD_REQUEST, "Invalid cluster search or state."));
    }
    let term = term.to_ascii_lowercase();
    let mut empty_regions = BTreeMap::new();
    let mut rows: Vec<_> = ids
        .iter()
        .zip(&snapshots)
        .filter(|(id, _)| id.contains(&term))
        .filter_map(|(id, snapshot)| {
            scoped_cluster(
                id,
                snapshot,
                registry.as_ref(),
                query.region.as_deref(),
                &mut empty_regions,
            )
        })
        .collect();
    let mut hash = DefaultHasher::new();
    (revision, filter, &term).hash(&mut hash);
    for row in &rows {
        (row.id, row.cluster_state).hash(&mut hash);
    }
    revision = hash.finish() & ((1 << 53) - 1);
    if query.revision.is_some_and(|seen| seen != revision) {
        return Err((
            StatusCode::CONFLICT,
            "The fleet report changed. Reload the first page.",
        ));
    }
    rows.retain(|row| filter == "all" || row.cluster_state == filter);
    rows.sort_by_key(|row| {
        let priority = match row.cluster_state {
            "failed" => 0,
            "stale" => 1,
            "collecting" => 2,
            _ => 3,
        };
        (priority, row.id)
    });
    let total = rows.len();
    let offset = query.offset.unwrap_or(0);
    let next = offset.saturating_add(page_size);
    let rows: Vec<_> = rows.into_iter().skip(offset).take(page_size).collect();
    Ok(Json(json!({
        "rows": rows, "total": total, "revision": revision,
        "next_offset": (next < total).then_some(next), "previous_offset": (offset > 0).then_some(offset.saturating_sub(page_size)),
    })))
}

pub(super) async fn resources(
    State(app): State<App>,
    Path(resource): Path<String>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Value>, ApiError> {
    if !matches!(resource.as_str(), "nodes" | "pods") {
        return Err((StatusCode::NOT_FOUND, "Unknown fleet resource."));
    }
    let status = query.status.as_deref().unwrap_or("all");
    if !matches!(
        (resource.as_str(), status),
        (_, "all" | "ready" | "not-ready")
            | ("pods", "running" | "pending")
            | ("nodes", "current-not-ready")
    ) {
        return Err((StatusCode::BAD_REQUEST, "Unsupported status filter."));
    }
    if query
        .workload
        .as_deref()
        .is_some_and(|kind| resource != "pods" || !WORKLOAD_KINDS.contains(&kind))
    {
        return Err((StatusCode::BAD_REQUEST, "Unsupported workload filter."));
    }
    if query.node.as_deref().is_some_and(|name| {
        resource != "pods" || query.cluster.is_none() || name.is_empty() || name.len() > 253
    }) {
        return Err((StatusCode::BAD_REQUEST, "A node filter requires a cluster."));
    }
    if query
        .worker
        .as_deref()
        .is_some_and(|worker| resource != "nodes" || !app.config.workers.contains_key(worker))
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "Select a registered host for the node filter.",
        ));
    }
    let query_text = query.q.as_deref().unwrap_or("").trim();
    if query_text.len() > 253 {
        return Err((StatusCode::BAD_REQUEST, "Search is too long."));
    }
    let page_size = query.page_size()?;
    let ids = selected(&app, query.cluster.as_deref())?;
    let (mut revision, snapshots) = app.fleet.status(&ids);
    let registry = if query.region.is_some() || query.worker.is_some() {
        let registry = region_registry(query.region.as_deref()).await?;
        revision = registry.scoped_revision(revision, query.region.as_deref().unwrap_or(""));
        Some(registry)
    } else {
        None
    };
    let require_current = status == "current-not-ready" || query.worker.is_some();
    if require_current {
        let mut hash = DefaultHasher::new();
        (revision, &query.worker).hash(&mut hash);
        for (id, snapshot) in ids.iter().zip(&snapshots) {
            (id, state(std::slice::from_ref(snapshot))).hash(&mut hash);
        }
        revision = hash.finish() & ((1 << 53) - 1);
    }
    let observed = snapshots
        .iter()
        .filter_map(|snapshot| snapshot.observed_at)
        .min();
    if query.revision.is_some_and(|seen| seen != revision)
        || (query.observed_at.is_some() && query.observed_at != observed)
    {
        return Err((
            StatusCode::CONFLICT,
            "The fleet report changed. Reload the first page.",
        ));
    }
    let offset = query.offset.unwrap_or(0);
    let search = query_text.to_ascii_lowercase();
    let mut total = 0usize;
    let mut rows = Vec::new();
    for (id, snapshot) in ids.iter().zip(&snapshots) {
        if require_current && state(std::slice::from_ref(snapshot)) != "current" {
            continue;
        }
        let Some(report) = &snapshot.report else {
            continue;
        };
        let locations = registry.as_ref().map(|data| data.node_locations(report));
        for row in report[&resource].as_array().expect("validated fleet rows") {
            let matches = match status {
                "ready" => row["ready"] == true,
                "not-ready" | "current-not-ready" => row["ready"] == false,
                "running" => row["phase"] == "Running",
                "pending" => row["phase"] == "Pending",
                _ => true,
            };
            let searchable = ["name", "namespace", "node"].iter().any(|key| {
                row[*key]
                    .as_str()
                    .is_some_and(|value| value.to_ascii_lowercase().contains(&search))
            });
            let in_region = query.region.as_deref().is_none_or(|scope| {
                let key = if resource == "nodes" { "name" } else { "node" };
                row[key]
                    .as_str()
                    .and_then(|name| locations.as_ref()?.get(name).copied())
                    .unwrap_or(UNASSIGNED)
                    == scope
            });
            let on_worker = query.worker.as_deref().is_none_or(|worker| {
                registry.as_ref().and_then(|data| data.node_host(row)) == Some(worker)
            });
            if matches
                && in_region
                && on_worker
                && searchable
                && query.node.as_deref().is_none_or(|name| row["node"] == name)
                && query
                    .workload
                    .as_deref()
                    .is_none_or(|kind| workload_kind(row) == kind)
            {
                if total >= offset && rows.len() < page_size {
                    let mut record = row.clone();
                    record["cluster"] = json!(id);
                    if resource == "pods" && !record["workload"].is_object() {
                        record["workload"] = json!({"kind":"Unknown"});
                    }
                    rows.push(record);
                }
                total += 1;
            }
        }
    }
    let next = offset.saturating_add(rows.len());
    Ok(Json(json!({
        "rows": rows, "total": snapshots.iter().any(|snapshot| snapshot.report.is_some()).then_some(total),
        "next_offset": (next < total).then_some(next), "previous_offset": (offset > 0).then_some(offset.saturating_sub(page_size)),
        "observed_at": observed, "revision": revision, "cluster_state": state(&snapshots),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fleet_page_size_preserves_default_and_limits_allowed_options() {
        let default: ListQuery = serde_json::from_value(json!({})).unwrap();
        assert_eq!(default.page_size().unwrap(), 25);
        for size in [25, 50, 100] {
            let query: ListQuery = serde_json::from_value(json!({"limit": size})).unwrap();
            assert_eq!(query.page_size().unwrap(), size);
        }
        let unsupported: ListQuery = serde_json::from_value(json!({"limit": 1000})).unwrap();
        assert_eq!(unsupported.page_size().unwrap_err().0, StatusCode::BAD_REQUEST);
    }

    #[test]
    fn counts_overlapping_roles_once_per_node_and_accepts_legacy_reports() {
        let report = validate_report(json!({"nodes": [
            {"name":"dual","uid":"dual-uid","ready":true,"master":true,"worker":true},
            {"name":"legacy-master","uid":"master-uid","ready":true,"master":true},
            {"name":"legacy-worker","uid":"worker-uid","ready":true,"master":false}
        ], "pods": []}))
        .unwrap();
        let mut counts = ClusterCounts::default();
        for node in report["nodes"].as_array().unwrap() {
            counts.include_node(node);
        }
        assert_eq!(counts.nodes, 3);
        assert_eq!(counts.control_plane_nodes, 2);
        assert_eq!(counts.ready_masters, 2);
        assert_eq!(counts.worker_nodes, 2);

        let mut duplicate = report;
        duplicate["nodes"][1]["uid"] = duplicate["nodes"][0]["uid"].clone();
        assert!(validate_report(duplicate).is_err());
    }

    #[test]
    fn polls_unobserved_and_old_hosts_before_recent_attempts() {
        let fleet = Fleet::default();
        for (name, observed_at, failed_at) in [
            ("a-due", Some(138), None),
            ("b-recent", Some(142), None),
            ("d-older", Some(130), None),
            ("e-boundary", Some(140), None),
            ("f-recent-failure", Some(90), Some(193)),
        ] {
            fleet.hosts.write().unwrap().insert(
                name.into(),
                HostStatus {
                    observed_at,
                    failed_at,
                    capacity: None,
                },
            );
        }
        let names = [
            "a-due",
            "b-recent",
            "c-new",
            "d-older",
            "e-boundary",
            "f-recent-failure",
        ]
        .map(String::from);
        assert_eq!(
            fleet.due_hosts(names.to_vec(), 200),
            ["c-new", "d-older", "a-due", "e-boundary"]
        );
    }
}
