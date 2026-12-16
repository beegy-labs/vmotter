use super::*;

#[derive(Serialize)]
pub(super) struct WorkerSummary {
    name: String,
    images: Vec<String>,
    lan_available: bool,
}

pub(super) async fn workers(State(app): State<App>) -> Json<Vec<WorkerSummary>> {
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

#[derive(Serialize)]
pub(super) struct WorkerCapacity {
    pub(super) name: String,
    pub(super) cpu_allocation_percent: u16,
    pub(super) capacity: Option<Capacity>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CpuAllocation {
    percent: u16,
}

#[derive(Serialize)]
pub(super) struct CpuAllocationUpdate {
    percent: u16,
    observation: Option<ObservedWorkerCapacity>,
}

pub(super) async fn set_cpu_allocation(
    State(app): State<App>,
    Path(name): Path<String>,
    Json(input): Json<CpuAllocation>,
) -> Result<Json<CpuAllocationUpdate>, ApiError> {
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
    let worker_name = name.clone();
    let percent = input.percent;
    task::spawn_blocking(move || {
        let _permit = permit;
        crate::compute::allocation::set_worker_cpu_allocation(&worker_name, percent)
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    // The setting was persisted even when its cached observation cannot be recalculated.
    let observation = app
        .fleet
        .capacity_after_update(&name, percent)
        .map_err(|error| {
            eprintln!("VMOtter capacity after update for {name}: {error:#}");
        })
        .ok();
    Ok(Json(CpuAllocationUpdate {
        percent,
        observation,
    }))
}

#[derive(Serialize)]
pub(super) struct ObservedWorkerCapacity {
    #[serde(flatten)]
    pub(super) worker: WorkerCapacity,
    pub(super) state: &'static str,
    pub(super) observed_at: Option<u64>,
    pub(super) failed_at: Option<u64>,
}

pub(super) async fn worker_capacities(
    State(app): State<App>,
) -> Result<Json<Vec<ObservedWorkerCapacity>>, ApiError> {
    let overrides = task::spawn_blocking(crate::compute::allocation::worker_cpu_allocations)
        .await
        .map_err(internal)?
        .map_err(internal)?;
    app.fleet
        .capacity_snapshot(&app.config.workers, &overrides)
        .map(Json)
        .map_err(internal)
}

async fn read_capacities(
    config: Arc<Config>,
    image: Option<&str>,
    lan: bool,
    internal_only: bool,
) -> Result<Vec<WorkerCapacity>> {
    let overrides = task::spawn_blocking(crate::compute::allocation::worker_cpu_allocations).await??;
    let mut probes = tokio::task::JoinSet::new();
    for (name, worker) in &config.workers {
        if image.is_some_and(|image| {
            !worker.images.contains_key(image) || (config.dns.is_some() && worker.network.is_none())
        }) || (lan && !(worker.lan_network.is_some() && worker.network.is_some()))
            || (internal_only
                && (worker.network.is_none() || worker.internal_only_gateway.is_none()))
        {
            continue;
        }
        let name = name.clone();
        let config = config.clone();
        let cpu_allocation_percent = overrides
            .get(&name)
            .copied()
            .unwrap_or(worker.cpu_allocation_percent);
        probes.spawn(
            async move { probe_worker_capacity(&config, name, cpu_allocation_percent).await },
        );
    }
    let mut capacities = Vec::new();
    while let Some(Ok(capacity)) = probes.join_next().await {
        capacities.push(capacity);
    }
    capacities.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    Ok(capacities)
}

pub(super) async fn probe_worker_capacity(
    config: &Config,
    name: String,
    cpu_allocation_percent: u16,
) -> WorkerCapacity {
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
}

pub(super) async fn choose_worker(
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
        if monitoring
            && check_monitoring_storage(&config, &config.workers[&worker.name], size)
                .await
                .is_err()
        {
            continue;
        }
        candidates.push((worker.name, capacity));
    }
    crate::compute::placement::select(candidates, placements, preferred_host, previous_host)
        .with_context(|| if monitoring { "No reachable worker has the monitoring image and enough available vCPU, memory, and disk space." } else { "No reachable worker has the selected image and enough available vCPU and memory." })
}
