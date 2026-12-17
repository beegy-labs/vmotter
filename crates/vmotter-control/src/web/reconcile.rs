use super::*;
use std::net::Ipv4Addr;

pub(super) async fn reconcile_worker_cluster(
    app: &App,
    cluster: &worker_cluster::Cluster,
) -> Result<()> {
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
            let mut db = crate::storage::connect()?;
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
        let mut db = crate::storage::connect()?;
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

pub(super) async fn probe_load_balancer_replacement(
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
    let member = cluster
        .group_member(
            &job.name,
            vm,
            job.worker_node_uid.as_deref(),
            job.worker_group_id.as_deref(),
        )
        .await?;
    let managed_network = job.network_port_id.is_some();
    if !managed_network && member.as_ref().is_some_and(|member| member.ready) {
        return Ok(member);
    }

    if member.is_none() {
        let release = job
            .worker_release_id
            .as_ref()
            .and_then(|id| app.config.worker_releases.get(id))
            .context("worker release is unavailable")?;
        ensure!(
            release.supports_server(version),
            "waiting for a compatible Kubernetes API version"
        );
    }
    let worker = app
        .config
        .workers
        .get(&job.host)
        .context("worker host is unavailable")?;
    ensure_worker_running(&app.config, worker, &job.name, vm).await?;
    if let Some(ready) = member.as_ref().filter(|member| member.ready) {
        let mac = job.result.as_ref()
            .and_then(|result| result["management_mac"].as_str())
            .context("managed VKS worker has no management NIC identity")?;
        let leases = app.config.vks_management_leases.as_ref()
            .context("VKS management DHCP leases are not configured")?;
        let address = crate::dns::reserved_address(leases, vm, mac)?
            .context("waiting for the worker management DHCP lease")?;
        ensure!(
            ready.internal_ipv4 == Some(address),
            "Kubernetes InternalIP differs from the worker management DHCP lease"
        );
        return Ok(member);
    }
    if member.is_some() {
        let (target, access, _permit) = worker_ssh_session(app, job.id, vm).await?;
        access.configure_worker_boot(&target).await?;
        return Ok(member);
    }
    let (target, access, _permit) = worker_ssh_session(app, job.id, vm).await?;
    let node_ip = if managed_network {
        ensure!(
            job.result.as_ref().is_some_and(|result| result["management_mac"].is_string()),
            "managed VKS worker has no management NIC identity"
        );
        let ip = access.worker_node_ip(&target, "management0").await?;
        ensure!(ip == target.ip, "the kubelet address differs from the reserved management lease");
        let api_host = cluster.api_host().context("the VKS API endpoint is not configured")?;
        access.check_worker_management_route(&target, api_host).await?;
        Some(ip)
    } else if let Some(tailnet) = cluster.tailnet() {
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
    access.configure_worker_boot(&target).await?;
    let subnet = if let Some(port) = job.network_port_id {
        let job_id = job.id;
        let (subnet, data_ip) = task::spawn_blocking(move || -> Result<(Uuid, Ipv4Addr)> {
            let row = crate::storage::connect()?.query_opt(
                "SELECT p.subnet_id, host(p.address) FROM vmotter.network_ports p
                 JOIN vmotter.jobs j ON j.network_port_id=p.id
                 JOIN vmotter.worker_group g ON g.id=j.worker_group_id AND g.subnet_id=p.subnet_id
                 WHERE p.id=$1 AND j.id=$2 AND p.released_at IS NULL AND p.withdrawn_at IS NULL",
                &[&port, &job_id],
            )?.context("the managed VKS worker has no reserved data subnet")?;
            Ok((row.get(0), row.get::<_, String>(1).parse()?))
        }).await??;
        ensure!(
            task::spawn_blocking(move || edge::managed_lease_confirmed(port)).await??,
            "waiting for the Edge to confirm the VKS data DHCP lease"
        );
        ensure!(
            access.worker_node_ip(&target, "data0").await? == data_ip,
            "worker data NIC address differs from its IPAM reservation"
        );
        super::vks_network::verify(app, subnet).await?;
        Some(subnet)
    } else {
        None
    };
    let config = cluster.join_config(&job.name, vm, node_ip, subnet).await?;
    access.join_worker(&target, &config).await?;
    if managed_network {
        // The next pass verifies that Kubernetes observed the management address.
        Ok(None)
    } else {
        cluster.member(&job.name, vm, None).await
    }
}
