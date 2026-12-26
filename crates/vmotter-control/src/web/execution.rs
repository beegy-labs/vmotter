use super::*;

pub(super) async fn retry_job(
    State(app): State<App>,
    Path(id): Path<Uuid>,
) -> Result<Json<Job>, ApiError> {
    let job = task::spawn_blocking(move || jobs::retry(id))
        .await
        .map_err(internal)?
        .map_err(internal)?
        .ok_or((StatusCode::NOT_FOUND, "Job not found."))?;
    if job.managed_vks_worker_id.is_some() {
        return Err((StatusCode::CONFLICT, "Manage this VM through its VKS worker group."));
    }
    enqueue(app, &job);
    Ok(Json(job))
}

pub(super) async fn delete_instance(
    Path(id): Path<Uuid>,
    axum::Extension(auth::ProjectScope(project)): axum::Extension<auth::ProjectScope>,
) -> Result<StatusCode, ApiError> {
    if task::spawn_blocking(move || jobs::request_deletion(id, &project))
        .await
        .map_err(internal)?
        .map_err(internal)?
    {
        Ok(StatusCode::ACCEPTED)
    } else {
        Err((StatusCode::NOT_FOUND, "Managed instance not found."))
    }
}

async fn delete_on_worker(app: &App, job: &Job) -> Result<()> {
    let config = &app.config;
    let cleanup = if job.worker_release_id.is_some() {
        let project = job.project_id.clone();
        let group = job.worker_group_id.clone();
        task::spawn_blocking(move || worker_group::cleanup_requested(&project, group.as_deref())).await??
    } else {
        false
    };
    let mut remove_node = None;
    if cleanup {
        let cluster = config.worker_cluster.as_ref().context("Kubernetes worker cluster is unavailable")?;
        let vm = instance_uuid(job).context("missing worker VM UUID")?;
        let group = job.worker_group_id.as_deref().context("missing worker group")?;
        if let Some(uid) = cluster.retirement_node_uid(&job.name, vm, job.worker_node_uid.as_deref(), group).await? {
            if job.network_port_id.is_some() {
                let id = job.id;
                task::spawn_blocking(move || jobs::verify_ready_deletion(id)).await??;
            }
            cluster.drain(&job.name, vm, &uid).await?;
            ensure!(cluster.retirement_node_uid(&job.name, vm, Some(&uid), group).await?.as_deref() == Some(&uid),
                "Kubernetes Node changed during worker cleanup");
            remove_node = Some((cluster, vm, uid, group));
        } else {
            cluster.ensure_missing_worker_unused(&job.name).await?;
        }
    } else if job.worker_release_id.is_some() {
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
        super::reconcile::check_replacement(app, cluster, &replacement).await?;
        let old_vm = instance_uuid(job).context("missing previous worker VM UUID")?;
        if job.network_port_id.is_some() {
            let id = job.id;
            task::spawn_blocking(move || jobs::verify_ready_deletion(id)).await??;
        }
        cluster.drain(&job.name, old_vm, uid).await?;
        let vm = super::reconcile::check_replacement(app, cluster, &replacement).await?;
        if !verified.is_empty() {
            probe_load_balancer_replacement(app, replacement.id, vm, &verified).await?;
        }
    }
    if job.worker_release_id.is_some() && job.network_port_id.is_some() {
        let id = job.id;
        task::spawn_blocking(move || jobs::verify_ready_deletion(id)).await??;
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
            &job.worker_vm_name(),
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
    if let Some((cluster, vm, uid, group)) = remove_node {
        cluster.remove_node(&job.name, vm, &uid).await?;
        ensure!(cluster.retirement_node_uid(&job.name, vm, Some(&uid), group).await?.is_none(),
            "Waiting for Kubernetes Node removal before completing cleanup");
    }
    Ok(())
}

pub(super) fn enqueue(app: App, job: &Job) {
    if job.status == "succeeded" || job.managed_vks_worker_id.is_some() {
        return;
    }
    let id = job.id;
    if let Ok(permit) = app.slots.clone().try_acquire_owned() {
        let runtime = runtime::Handle::current();
        task::spawn_blocking(move || {
            let _permit = permit;
            match jobs::claim_creation(id) {
                Ok(Some(claim)) => {
                    if let Err(error) = run_claim(&app, &runtime, claim) {
                        eprintln!("VMOtter could not dispatch job {id}: {error:#}");
                    }
                }
                Ok(None) => {}
                Err(error) => eprintln!("VMOtter could not claim job {id}: {error:#}"),
            }
        });
    }
}

pub(super) fn run_claim(app: &App, runtime: &runtime::Handle, claim: jobs::JobClaim) -> Result<()> {
    if claim.deletion {
        return jobs::dispatch_deletion(claim, |job| {
            if job.network_port_id.is_none() {
                return runtime.block_on(delete_on_worker(app, job));
            }
            let mut db = crate::storage::connect()?;
            if db
                .query_opt(
                    "SELECT id FROM vmotter.network_ports WHERE id=$1 AND withdrawn_at IS NOT NULL",
                    &[&job.network_port_id],
                )?
                .is_some()
            {
                return Ok(());
            }
            let attachment = managed_network::attachment(&mut db, &app.config, job)?
                .context("missing managed port for deletion")?;
            if job.managed_vks_worker_id.is_some() {
                if !vks_retirement::vm_removed(&mut db,job)? {
                    vks_retirement::worker_phase(app,&mut db,runtime,job,"drain")?;
                    jobs::verify_ready_deletion(job.id)?;
                    runtime.block_on(delete_on_worker(app,job))?;
                    vks_retirement::record_vm_removed(&mut db,job)?;
                }
                vks_retirement::worker_phase(app,&mut db,runtime,job,"remove_node")?;
            } else {
                jobs::verify_ready_deletion(job.id)?;
                runtime.block_on(delete_on_worker(app,job))?;
            }
            let node_port = runtime.block_on(managed_network::gateway_port(app, attachment.subnet_id));
            let policy = managed_network::policy(&mut db, &attachment, true, node_port)?;
            let worker = app
                .config
                .workers
                .get(&job.host)
                .context("worker no longer configured")?;
            runtime.block_on(managed_network::sync(
                &app.config,
                worker,
                &attachment,
                &policy,
            ))?;
            managed_network::retire(&mut db, &attachment)
        });
    }
    let id = claim.id;
    jobs::dispatch(claim, |client, job| {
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
        let percent = crate::compute::allocation::worker_cpu_allocation(client, &job.host)?;
        let sync_legacy_keys = job.managed_vks_worker_id.is_none() && job.initial_guest_login.is_none()
            && (job.network_port_id.is_none() || job.worker_release_id.is_some());
        let keys = (app.managed_ssh.is_some() && job.project_id == jobs::DEFAULT_PROJECT && sync_legacy_keys)
            .then(device_keys::snapshot)
            .transpose()?;
        let attachment = managed_network::attachment(client, &app.config, job)?;
        let managed_digest = job.managed_vks_worker_id.map(|worker| client.query_one(
            "SELECT l.image_sha256 FROM vmotter.vks_worker_reservations r
             JOIN vmotter.vks_worker_groups g ON g.id=r.group_id AND g.project_id=r.project_id
             JOIN vmotter.vks_worker_releases l ON l.id=coalesce(r.rollout_release_id,g.release_id)
             JOIN vmotter.vks_clusters c ON c.id=g.cluster_id AND c.project_id=g.project_id
             JOIN vmotter.fleet_hosts host ON host.id=r.fleet_host_id
             WHERE r.id=$1 AND r.state='provisioning' AND c.desired_state='present'
               AND l.enabled AND host.worker_name=$2 AND l.image=$3",
            &[&worker,&job.host,&job.image],
        ).map(|row| row.get::<_,String>(0))).transpose()?;
        if managed_digest.is_some() {
            ensure!(attachment.as_ref().is_some_and(|a| app.config.managed_vks_executor.as_ref()
                .is_some_and(|settings| settings.worker_subnets.contains(&a.subnet_id))),
                "managed VKS worker subnet is no longer approved");
        }
        if let Some(attachment) = &attachment {
            let worker = app
                .config
                .workers
                .get(&job.host)
                .context("worker no longer configured")?;
            let node_port = runtime.block_on(managed_network::gateway_port(app, attachment.subnet_id));
            let policy = managed_network::policy(client, attachment, false, node_port)?;
            runtime.block_on(managed_network::sync(
                &app.config,
                worker,
                attachment,
                &policy,
            ))?;
        }
        let mut result = runtime.block_on(execute(
            app,
            job,
            percent,
            keys.as_ref(),
            attachment.as_ref(),
            managed_digest.as_deref(),
        ))?;
        if let Some(attachment) = &attachment {
            managed_network::bind(client, attachment, &result)?;
            // Managed join checks both leases before issuing a bootstrap token.
            // Save the VM identity and release the subnet lock while Edge catches up.
            if managed_digest.is_some() {
                return Ok(result);
            }
            let worker = app
                .config
                .workers
                .get(&job.host)
                .context("worker no longer configured")?;
            runtime.block_on(managed_network::wait_for_lease(
                &app.config,
                worker,
                attachment,
            ))?;
            result["managed_address"] = serde_json::json!(attachment.address);
        }
        Ok(result)
    })
}

pub(super) async fn check_worker_storage(
    config: &Config,
    worker: &Worker,
    size: VmSize,
) -> Result<()> {
    let storage = worker
        .storage
        .to_str()
        .context("invalid worker storage path")?;
    let output =
        worker_command(config, worker, &["storage-free", "--storage", storage], 12).await?;
    let available: u64 =
        serde_json::from_slice(&output).context("decode worker storage capacity")?;
    let minimum = (u64::from(size.root_disk_gib) + u64::from(size.data_disk_gib) + 8) << 30;
    ensure!(
        available >= minimum,
        "worker storage has less than {minimum} bytes available"
    );
    Ok(())
}

async fn execute(
    app: &App,
    job: &Job,
    cpu_allocation_override: Option<u16>,
    device_keys: Option<&device_keys::Snapshot>,
    attachment: Option<&managed_network::Attachment<'_>>,
    managed_digest: Option<&str>,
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
    let worker_name = job.worker_vm_name();
    let mut args = vec![
        "create",
        &worker_name,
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
            worker.network.is_some() || (attachment.is_some() && worker.management_network.is_some()),
            "Kubernetes workers require a private guest network"
        );
        args.extend(["--image-sha256", &release.image_sha256]);
    }
    if let Some(digest) = managed_digest {
        ensure!(attachment.is_some() && worker.management_network.is_some(), "managed VKS worker network is missing");
        args.extend(["--image-sha256", digest]);
    }
    let generation = device_keys.map(|keys| keys.generation.to_string());
    let internal_gateway = if job.internal_only && attachment.is_none() {
        Some(
            worker
                .internal_only_gateway
                .context("worker has no configured internal-only gateway")?
                .to_string(),
        )
    } else {
        None
    };
    if let Some(gateway) = &internal_gateway {
        args.extend(["--internal-only-gateway", gateway]);
    }
    let management_routes: Vec<_> = worker.management_routes.iter().map(ToString::to_string).collect();
    let policy_path = attachment.map(managed_network::Attachment::policy_path);
    if let (Some(attachment), Some(path)) = (attachment, &policy_path) {
        args.extend(["--bridge-policy", path, "--bridge-port", &attachment.tap]);
        if job.worker_release_id.is_some() || managed_digest.is_some() {
            let management = worker.management_network.as_deref().context("the VKS host has no dedicated management network")?;
            args.extend(["--management-network", management]);
            for route in &management_routes {
                args.extend(["--management-route", route]);
            }
        }
    } else if let Some(network) = &worker.network {
        args.extend(["--network", network]);
    }
    let uses_managed_ssh = attachment.is_some() || worker.network.is_some();
    if uses_managed_ssh {
        if let Some(ssh) = &app.managed_ssh {
            if job.monitoring_slot.is_some() {
                if let Some(deployment) = config
                    .monitoring
                    .as_ref()
                    .and_then(|settings| settings.deployment.as_ref())
                {
                    args.extend([
                        "--ssh-user-ca",
                        &ssh.public,
                        "--ssh-key-generation",
                        "0",
                        "--ssh-device-key",
                        &deployment.ssh_public_key,
                    ]);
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
    let output = if let Some(login) = &job.initial_guest_login {
        args.push("--initial-ssh-stdin");
        let input = serde_json::to_vec(&login.seed)?;
        worker_transport::worker_command_with_input(config, worker, &args, 180, Some(&input)).await?
    } else {
        worker_command(config, worker, &args, 180).await?
    };
    let result: Value = serde_json::from_slice(&output).context("decode worker VM result")?;
    let vm = result["id"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
        .context("worker did not return a VM UUID")?;
    if job.worker_release_id.is_some() || managed_digest.is_some() {
        ensure_worker_running(config, worker, &job.name, vm).await?;
    }
    Ok(result)
}

pub(super) async fn ensure_worker_running(
    config: &Config,
    worker: &Worker,
    name: &str,
    vm: Uuid,
) -> Result<()> {
    let storage = worker
        .storage
        .to_str()
        .context("invalid worker storage path")?;
    worker_command(
        config,
        worker,
        &[
            "ensure-worker-running",
            name,
            "--storage",
            storage,
            "--uuid",
            &vm.to_string(),
        ],
        25,
    )
    .await
    .context("restore the managed worker VM")?;
    Ok(())
}
