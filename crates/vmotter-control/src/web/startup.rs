use super::*;

pub(super) struct Startup {
    pub(super) config: Config,
    pub(super) config_path: PathBuf,
    pub(super) edge_token: Option<String>,
    pub(super) managed_ssh: Option<Arc<ssh::Access>>,
}

pub(super) fn load_startup(config: &FilePath, dashboard: &FilePath) -> Result<Startup> {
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
    let config_path = std::path::absolute(config)?;
    let mut config: Config = serde_json::from_slice(&fs::read(&config_path)?)
        .context("read the worker configuration")?;
    if let Some(executor) = &config.managed_vks_executor {
        executor.validate()?;
    }
    if let Some(settings) = &config.monitoring {
        settings.validate(&config)?;
    }
    if let Some(storage) = &config.log_storage {
        storage.validate()?;
    }
    if let Some(history) = &config.instance_history {
        history.validate()?;
    }
    if let Some(access) = &config.project_access {
        access.validate()?;
        ensure!(
            config.worker_cluster.is_some() && config.kubernetes_edge.is_some(),
            "project access requires a cluster and edge endpoint"
        );
        ensure!(access.worker_vpcs.is_empty() || config.project_gateway.is_some(),
            "project VKS worker provisioning requires Edge and Cilium observation");
    }
    if let Some(internet) = &config.project_internet {
        internet.validate()?;
    }
    if let Some(gateway) = &config.project_gateway {
        gateway.validate()?;
        ensure!(gateway.hostnames.iter().chain(gateway.vpcs.values()).all(|hostname| {
            config.dashboard_hosts.as_ref().is_none_or(|hosts| hostname != &hosts.admin && hostname != &hosts.console)
                && config.kubernetes_edge.as_deref().and_then(|endpoint| endpoint.split_once(':'))
                    .is_none_or(|(host, _)| hostname != host)
        }), "Gateway hostnames must be distinct from dashboard and Kubernetes API hosts");
        ensure!(
            gateway.vpcs.is_empty() || config.project_access.as_ref().is_some_and(|access| {
                gateway.vpcs.keys().all(|vpc| access.worker_vpcs.contains(vpc))
            }),
            "VPC Gateways require approved project worker VPCs"
        );
        ensure!(
            config.worker_cluster.is_some()
                && edge_token.is_some()
                && (gateway.hostnames.is_empty() || config.dns.is_some())
                && (gateway.vpcs.is_empty() || !config.edge_dhcp_subnets.is_empty()),
            "Gateway publication requires a cluster, an Edge credential, and the corresponding guest or VPC DHCP configuration"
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
            worker.management_routes.is_empty() || worker.management_network.is_some(),
            "management routes require a dedicated VKS management network"
        );
        let mut management_destinations = std::collections::BTreeSet::new();
        ensure!(worker.management_routes.len() <= 64, "too many VKS management routes");
        for route in &worker.management_routes {
            route.validate()?;
            ensure!(
                management_destinations.insert(&route.to)
                    && config.reserved_networks.iter().any(|prefix| route.is_covered_by(prefix)),
                "VKS management routes must be unique and covered by reserved networks"
            );
        }
        if let Some(network) = &worker.management_network {
            ensure!(!network.is_empty() && worker.network.as_ref() != Some(network)
                && worker.lan_network.as_ref() != Some(network)
                && network.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte)),
                "configure a dedicated libvirt management network for VKS workers");
            ensure!(config.vks_management_leases.as_ref().is_some_and(|path| path.is_absolute()),
                "configure the dedicated VKS management DHCP lease file");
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
    managed_network::validate(&mut config)?;
    if let Some(settings) = &config.managed_vks_executor {
        ensure!(settings.worker_subnets.iter().all(|subnet| config.managed_subnets.get(subnet)
            .filter(|_| config.edge_dhcp_subnets.contains(subnet))
            .and_then(|profile| config.workers.get(&profile.worker))
            .is_some_and(|worker| worker.management_network.is_some())),
            "managed VKS worker placement requires Edge DHCP and a dedicated management NIC");
        ensure!(settings.web_suffix.is_none() || (edge_token.is_some() && !settings.worker_subnets.is_empty()),
            "managed VKS web routing requires an Edge credential and approved worker subnets");
    }
    ensure!(
        !config.ssh_version_addendum || (config.ssh_tls_port.is_none() && !config.ssh_ports.contains(&22)),
        "reserve TCP 22 exclusively for VersionAddendum and disable the SSH TLS listener"
    );
    ensure!(config.ssh_tls_port.is_none_or(|port| port > 1023), "choose a dedicated public SSH TLS port above 1023");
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
    if config.managed_vks_executor.as_ref().is_some_and(|s| !s.worker_subnets.is_empty()) {
        ensure!(managed_ssh.is_some() && config.vks_management_leases.as_ref().is_some_and(|p| p.is_absolute()),
            "managed VKS worker joining needs managed SSH and the leased management addresses");
    }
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
    ensure!(
        config.admin_clusters.len() <= 64,
        "configure at most 64 additional clusters"
    );
    for (id, cluster) in &config.admin_clusters {
        ensure!(
            id != "default" && crate::dns::valid_region(id),
            "use a DNS label other than default for the cluster ID"
        );
        cluster.validate()?;
        ensure!(
            cluster.has_authority(),
            "configure an admission report command for cluster {id}"
        );
    }
    Ok(Startup {
        config,
        config_path,
        edge_token,
        managed_ssh,
    })
}
