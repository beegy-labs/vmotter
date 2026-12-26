use super::*;
use postgres::{Client, Transaction};
use std::collections::BTreeSet;
use std::sync::Mutex;
use tokio::sync::Notify;

struct WebBridgeRefresh {
    subnets: Mutex<BTreeSet<Uuid>>,
    ready: Notify,
}

impl WebBridgeRefresh {
    const fn new() -> Self {
        Self {
            subnets: Mutex::new(BTreeSet::new()),
            ready: Notify::const_new(),
        }
    }

    fn enqueue(&self, subnets: BTreeSet<Uuid>) {
        if !subnets.is_empty() {
            self.subnets.lock().unwrap().extend(subnets);
            self.ready.notify_one();
        }
    }

    fn take(&self) -> BTreeSet<Uuid> {
        std::mem::take(&mut *self.subnets.lock().unwrap())
    }
}

static WEB_BRIDGE_REFRESH: WebBridgeRefresh = WebBridgeRefresh::new();

pub(super) fn refresh_web_bridges(subnets: BTreeSet<Uuid>) {
    WEB_BRIDGE_REFRESH.enqueue(subnets);
}

pub(super) async fn project_quota(Path(project): Path<String>) -> Result<Json<Value>, ApiError> {
    task::spawn_blocking(move || -> Result<_, ApiError> {
        let mut db = crate::storage::connect().map_err(internal)?;
        if db
            .query_opt("SELECT id FROM vmotter.projects WHERE id=$1", &[&project])
            .map_err(internal)?
            .is_none()
        {
            return Err((StatusCode::NOT_FOUND, "Account not found."));
        }
        let limit = crate::compute::quota::limits(&mut db, &project).map_err(internal)?;
        let usage = crate::compute::quota::usage(&mut db, &project).map_err(internal)?;
        Ok(Json(serde_json::json!({"limits":limit,"allocated":usage})))
    })
    .await
    .map_err(internal)?
}

pub(super) async fn update_project_quota(
    Path(project): Path<String>,
    Json(limits): Json<crate::compute::quota::Limits>,
) -> Result<StatusCode, ApiError> {
    task::spawn_blocking(move || -> Result<_, ApiError> {
        let mut db = crate::storage::connect().map_err(internal)?;
        let mut tx = db.transaction().map_err(internal)?;
        crate::compute::quota::set(&mut tx, &project, limits).map_err(|_| {
            (
                StatusCode::CONFLICT,
                "Check the account and enter nonnegative limits.",
            )
        })?;
        tx.commit().map_err(internal)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
    .map_err(internal)?
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Subnet {
    #[serde(default)]
    auto_vks_hosts: bool,
    #[serde(skip)]
    pub(super) discovered: bool,
    /// Extra placements are opt-in for managed workers, never generic instances.
    #[serde(default)]
    vks_hosts: Vec<Subnet>,
    pub(super) worker: String,
    pub(super) bridge: String,
    gateway_mac: String,
    pub(super) overlay_interface: Option<String>,
    dhcp_server: Option<DhcpServer>,
}

impl Subnet {
    // A newly registered worker may inherit the standard VXLAN profile.
    // Explicit placements take precedence, especially for a co-located Edge.
    fn discover(&mut self, workers: &BTreeMap<String, Worker>) -> Result<()> {
        if !self.auto_vks_hosts {
            return Ok(());
        }
        let first = workers.get(&self.worker).context("missing primary VKS host")?;
        ensure!(first.management_network.is_some(), "missing management network for discovery");
        for (name, worker) in workers {
            if self.assigned(name, true).is_some()
                || worker.management_network != first.management_network
                || worker.binary != first.binary
            {
                continue;
            }
            self.vks_hosts.push(Subnet {
                worker: name.clone(),
                bridge: self.bridge.clone(),
                gateway_mac: self.gateway_mac.clone(),
                overlay_interface: self.overlay_interface.clone(),
                dhcp_server: self.dhcp_server.clone(),
                vks_hosts: Vec::new(),
                auto_vks_hosts: false,
                discovered: true,
            });
        }
        Ok(())
    }

    pub(super) fn placements(&self) -> impl Iterator<Item = &Self> {
        std::iter::once(self).chain(&self.vks_hosts)
    }

    pub(super) fn assigned(&self, host: &str, managed: bool) -> Option<&Self> {
        self.placements().find(|p| p.worker == host && (managed || self.worker == host))
    }
}

#[derive(Clone, Deserialize, serde::Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct DhcpServer {
    address: std::net::Ipv4Addr,
    mac: String,
}

pub(super) fn validate(config: &mut Config) -> Result<()> {
    ensure!(
        (config.managed_subnets.is_empty() && config.edge_dhcp_subnets.is_empty())
            || !config.reserved_networks.is_empty(),
        "declare the underlay, management, Pod and Service CIDRs before enabling managed subnets"
    );
    ensure!(
        config.edge_dhcp_subnets.len() <= 64
            && config
                .edge_dhcp_subnets
                .iter()
                .all(|id| !id.is_nil() && config.managed_subnets.get(id).is_none_or(|subnet| subnet.overlay_interface.is_some())),
        "a subnet may have one DHCP owner and the Edge supports up to 64 subnets"
    );
    ensure!(
        config.reserved_networks.len() <= vmotter_edge::MAX_EGRESS_EXCLUSIONS
            && config.reserved_networks.iter().all(|prefix| vmotter_edge::valid_ipv4_prefix(prefix)),
        "reserved networks must be canonical IPv4 prefixes"
    );
    for subnet in config.managed_subnets.values_mut() {
        subnet.discover(&config.workers)?;
    }
    let mut bridges = BTreeSet::new();
    for (id, primary) in &config.managed_subnets {
        let mut hosts = BTreeSet::new();
        if primary.auto_vks_hosts || !primary.vks_hosts.is_empty() {
            ensure!(config.managed_vks_executor.as_ref().is_some_and(|v| v.worker_subnets.contains(id))
                && primary.overlay_interface.is_some() && config.vks_management_leases.is_some(),
                "multiple placements require a managed VKS overlay");
        }
        for subnet in primary.placements() {
            ensure!(hosts.insert(&subnet.worker), "duplicate managed subnet worker");
            if subnet.worker != primary.worker {
                ensure!(!subnet.auto_vks_hosts && subnet.vks_hosts.is_empty() && subnet.overlay_interface.is_some()
                    && subnet.gateway_mac == primary.gateway_mac && subnet.dhcp_server == primary.dhcp_server
                    && config.workers.get(&subnet.worker).is_some_and(|w| w.management_network.is_some()),
                    "VKS worker must share the gateway and have an approved management network");
            }
            if let Some(overlay) = &subnet.overlay_interface {
                ensure!(config.edge_dhcp_subnets.contains(id) && overlay.starts_with("vmx_")
                    && (5..16).contains(&overlay.len()) && overlay.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
                    "VXLAN placement requires an approved Edge DHCP subnet and Worker interface");
            }
            ensure!(subnet.dhcp_server.is_none() || subnet.overlay_interface.is_some(),
                "a separate DHCP server requires an Edge-owned overlay");
            ensure!(
                config.workers.contains_key(&subnet.worker)
                    && subnet.bridge.starts_with("vmo_")
                    && (5..16).contains(&subnet.bridge.len())
                    && subnet
                        .bridge
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                    && bridges.insert((&subnet.worker, &subnet.bridge)),
                "managed subnets require a configured worker and a unique dedicated bridge"
            );
            ensure!(
                subnet.gateway_mac.len() == 17
                    && subnet.gateway_mac.split(':').count() == 6
                    && subnet
                        .gateway_mac
                        .split(':')
                        .all(|part| part.len() == 2 && part.bytes().all(|b| b.is_ascii_hexdigit())),
                "managed subnets require a gateway MAC address"
            );
        }
    }
    Ok(())
}

#[derive(Serialize)]
pub(super) struct Choice {
    id: Uuid,
    name: String,
    prefix: String,
    vks_eligible: bool,
}

pub(super) fn vks_worker(config: &super::Config, subnet: Uuid) -> Option<&str> {
    let settings = config.managed_subnets.get(&subnet)?;
    let worker = config.workers.get(&settings.worker)?;
    (settings.overlay_interface.is_some()
        && config.edge_dhcp_subnets.contains(&subnet)
        && worker.management_network.is_some()
        && config.vks_management_leases.is_some())
    .then_some(settings.worker.as_str())
}

pub(super) async fn available(
    State(app): State<App>,
    axum::Extension(auth::ProjectScope(project)): axum::Extension<auth::ProjectScope>,
) -> Result<Json<Vec<Choice>>, ApiError> {
    task::spawn_blocking(move || -> Result<_> {
        if app.config.managed_subnets.is_empty() {
            return Ok(Vec::new());
        }
        let mut db = crate::storage::connect()?;
        let settings = serde_json::to_value(app.config.managed_subnets.iter()
            .map(|(id, subnet)| (id.to_string(), subnet.worker.as_str())).collect::<BTreeMap<_, _>>())?;
        Ok(db.query(
            "SELECT s.id, v.name || ' / ' || s.name, s.prefix::text, s.vni IS NOT NULL, v.id
             FROM vmotter.subnets s JOIN vmotter.vpcs v ON v.id=s.vpc_id
             JOIN jsonb_each_text($1) configured ON configured.key=s.id::text
             WHERE v.project_id=$3 AND NOT s.external_dhcp AND EXISTS (
                 SELECT 1 FROM vmotter.fleet_hosts h JOIN vmotter.fleet_sites site ON site.id=h.site_id
                 WHERE h.worker_name=configured.value AND site.zone_id=s.zone_id
             ) AND NOT EXISTS (SELECT 1 FROM unnest($2::text[]) AS r(prefix) WHERE r.prefix::cidr && s.prefix)
             ORDER BY v.name,s.name,s.id",
            &[&settings,&app.config.reserved_networks,&project],
        )?.into_iter().map(|row| {
            let id = row.get(0);
            let vpc: Uuid = row.get(4);
            let approved = project == jobs::DEFAULT_PROJECT || app.config.project_access.as_ref()
                .is_some_and(|settings| settings.worker_vpcs.contains(&vpc));
            Choice { id, name: row.get(1), prefix: row.get(2), vks_eligible: approved && row.get::<_, bool>(3) && vks_worker(&app.config, id).is_some() }
        }).collect())
    }).await.map_err(internal)?.map_err(internal).map(Json)
}

pub(super) fn attach_port(
    tx: &mut Transaction<'_>,
    job: &Job,
    subnet: Uuid,
    request: Uuid,
    worker: &str,
    reserved: &[String],
) -> Result<Job, ApiError> {
    if tx.query_opt(
        "SELECT h.id FROM vmotter.subnets s
         JOIN vmotter.vpcs v ON v.id=s.vpc_id
         JOIN vmotter.fleet_sites site ON site.zone_id=s.zone_id
         JOIN vmotter.fleet_hosts h ON h.site_id=site.id
         WHERE s.id=$1 AND h.worker_name=$2 AND v.project_id=$4
             AND NOT EXISTS (SELECT 1 FROM unnest($3::text[]) AS r(prefix) WHERE r.prefix::cidr && s.prefix)",
        &[&subnet,&worker,&reserved,&job.project_id],
    ).map_err(internal)?.is_none() {
        return Err((StatusCode::CONFLICT, "The managed subnet has no configured worker in its Zone."));
    }
    crate::networking::ipam::allocate_vm_port(tx, job.id, &job.project_id, subnet, request, worker)
        .map_err(|error| {
            if error.downcast_ref::<postgres::Error>().is_some() {
                internal(error)
            } else {
                (StatusCode::CONFLICT, "The subnet has no address available for this VM.")
            }
        })?;
    tx.query_one("SELECT * FROM vmotter.jobs WHERE id=$1", &[&job.id])
        .map(Job::from)
        .map_err(internal)
}

pub(super) fn same_subnet(job: &Job, subnet: Option<Uuid>) -> Result<bool> {
    match (job.network_port_id, subnet) {
        (None, None) => Ok(true),
        (Some(port), Some(subnet)) => Ok(crate::storage::connect()?
            .query_opt(
                "SELECT id FROM vmotter.network_ports WHERE id=$1 AND subnet_id=$2",
                &[&port, &subnet],
            )?
            .is_some()),
        _ => Ok(false),
    }
}

pub(super) struct Attachment<'a> {
    pub subnet_id: Uuid,
    pub port: Uuid,
    pub tap: String,
    pub mac: String,
    pub address: std::net::Ipv4Addr,
    pub host: Uuid,
    pub config: &'a Subnet,
}

impl Attachment<'_> {
    pub fn policy_path(&self) -> String {
        format!(
            "/var/lib/vmotter/isolated-network/{}/policy.json",
            self.config.bridge
        )
    }
}

pub(super) fn tap(id: Uuid) -> String {
    format!("vmp_{:.11}", id.simple().to_string())
}

pub(super) fn attachment<'a>(
    db: &mut Client,
    config: &'a Config,
    job: &Job,
) -> Result<Option<Attachment<'a>>> {
    let Some(port) = job.network_port_id else {
        return Ok(None);
    };
    let row = db.query_opt(
        "SELECT p.subnet_id,p.mac::text,h.id,host(p.address)
         FROM vmotter.network_ports p JOIN vmotter.subnets s ON s.id=p.subnet_id
         JOIN vmotter.vpcs v ON v.id=s.vpc_id JOIN vmotter.fleet_sites site ON site.zone_id=s.zone_id
         JOIN vmotter.fleet_hosts h ON h.site_id=site.id
         WHERE p.id=$1 AND p.released_at IS NULL AND h.worker_name=$2
           AND v.project_id=$3 AND NOT s.external_dhcp
           AND NOT EXISTS (SELECT 1 FROM unnest($4::text[]) AS r(prefix) WHERE r.prefix::cidr && s.prefix)",
        &[&port,&job.host,&job.project_id,&config.reserved_networks],
    )?.context("managed port or assigned worker is unavailable")?;
    let subnet_id: Uuid = row.get(0);
    let settings = config
        .managed_subnets
        .get(&subnet_id)
        .and_then(|s| s.assigned(&job.host, job.managed_vks_worker_id.is_some()))
        .context("managed subnet configuration changed")?;
    db.query_one(
        "SELECT pg_advisory_lock(hashtextextended($1,45171))",
        &[&subnet_id.to_string()],
    )?;
    Ok(Some(Attachment {
        subnet_id,
        port,
        tap: tap(port),
        mac: row.get(1),
        host: row.get(2),
        address: row.get::<_, String>(3).parse()?,
        config: settings,
    }))
}

pub(super) fn policy(
    db: &mut Client,
    attachment: &Attachment<'_>,
    exclude_current: bool,
    node_port: Option<u16>,
) -> Result<Vec<u8>> {
    let rows = db.query(
        "SELECT p.id,b.tap
         FROM vmotter.network_ports p LEFT JOIN vmotter.network_port_bindings b ON b.port_id=p.id
         LEFT JOIN vmotter.jobs j ON j.network_port_id=p.id
         WHERE p.subnet_id=$1 AND p.released_at IS NULL AND p.withdrawn_at IS NULL
           AND (b.host_id=$2 OR j.host=$3 OR ($6 AND b.host_id IS NOT NULL))
           AND (NOT $4 OR p.id<>$5)",
        &[
            &attachment.subnet_id,
            &attachment.host,
            &attachment.config.worker,
            &exclude_current,
            &attachment.port,
            &attachment.config.overlay_interface.is_some(),
        ],
    )?;
    let ports = rows
        .into_iter()
        .map(|row| {
            let id = row.get(0);
            let name: Option<String> = row.get(1);
            (id, name.unwrap_or_else(|| tap(id)))
        })
        .collect();
    let mut value = internal_network::compile_bridge_policy(
        db,
        internal_network::BridgePolicyRequest {
            overlay: attachment.config.overlay_interface.as_ref().map(|interface| internal_network::OverlayWorker {
                host_id: attachment.host, interface: interface.clone(), gateway: true, vks_gateway: node_port.is_some(),
            }),
            gateway_node_port: node_port.filter(|_| attachment.config.overlay_interface.is_some()),
            subnet_id: attachment.subnet_id,
            bridge: attachment.config.bridge.clone(),
            ports,
            gateway_mac: Some(attachment.config.gateway_mac.clone()),
        },
    )
    .map_err(|(_, message)| anyhow::anyhow!(message))?;
    if let Some(server) = &attachment.config.dhcp_server {
        value["dhcp"]["server"] = serde_json::to_value(server)?;
    }
    Ok(serde_json::to_vec(&value)?)
}

pub(super) async fn sync(
    config: &Config,
    worker: &Worker,
    attachment: &Attachment<'_>,
    policy: &[u8],
) -> Result<()> {
    worker_transport::worker_command_with_input(
        config,
        worker,
        &[if attachment.config.overlay_interface.is_some() {"sync-overlay-bridge"} else {"sync-isolated-bridge"}, &attachment.config.bridge],
        90,
        Some(policy),
    )
    .await?;
    Ok(())
}

pub(super) async fn wait_for_lease(
    config: &Config,
    worker: &Worker,
    attachment: &Attachment<'_>,
) -> Result<()> {
    timeout(Duration::from_secs(75), async {
        loop {
            if attachment.config.overlay_interface.is_some() {
                let port = attachment.port;
                if task::spawn_blocking(move || edge::managed_lease_confirmed(port)).await?? {
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_secs(3)).await;
                continue;
            }
            let output = worker_command(
                config,
                worker,
                &[
                    "isolated-bridge-lease",
                    &attachment.config.bridge,
                    &attachment.mac,
                ],
                10,
            )
            .await?;
            if let Some(address) = serde_json::from_slice::<Option<std::net::Ipv4Addr>>(&output)? {
                ensure!(
                    address == attachment.address,
                    "the guest lease does not match its reservation"
                );
                return Ok(());
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    })
    .await
    .context("waiting for the reserved DHCP lease timed out")?
}

pub(super) fn bind(db: &mut Client, attachment: &Attachment<'_>, result: &Value) -> Result<()> {
    let vm: Uuid = result["id"]
        .as_str()
        .context("missing managed VM UUID")?
        .parse()?;
    ensure!(
        result["private_mac"]
            .as_str()
            .is_some_and(|mac| mac.eq_ignore_ascii_case(&attachment.mac)),
        "worker returned a NIC outside the managed port reservation"
    );
    let changed = db.execute(
        "INSERT INTO vmotter.network_port_bindings (port_id,host_id,vm_id,bridge,tap)
         VALUES ($1,$2,$3,$4,$5)
         ON CONFLICT (port_id) DO UPDATE SET tap=excluded.tap
         WHERE network_port_bindings.host_id=excluded.host_id
           AND network_port_bindings.vm_id=excluded.vm_id
           AND network_port_bindings.bridge=excluded.bridge
           AND network_port_bindings.tap=excluded.tap",
        &[
            &attachment.port,
            &attachment.host,
            &vm,
            &attachment.config.bridge,
            &attachment.tap,
        ],
    )?;
    ensure!(changed == 1, "the managed port is bound to a different VM");
    Ok(())
}

pub(super) fn retire(db: &mut Client, attachment: &Attachment<'_>) -> Result<()> {
    // Local dnsmasq has withdrawn its reservation. For an Edge-owned port the
    // allocator must also wait for explicit Edge withdrawal and flow cleanup.
    let mut tx = db.transaction()?;
    tx.execute(
        "DELETE FROM vmotter.network_port_bindings WHERE port_id=$1",
        &[&attachment.port],
    )?;
    tx.execute(
        "UPDATE vmotter.network_ports SET withdrawn_at=COALESCE(withdrawn_at,now()),
            edge_withdrawal_required=edge_withdrawal_required OR $2 WHERE id=$1",
        &[&attachment.port, &attachment.config.overlay_interface.is_some()],
    )?;
    tx.commit()?;
    Ok(())
}

pub(super) async fn gateway_port(app: &App, subnet: Uuid) -> Option<u16> {
    vks_worker(&app.config, subnet)?;
    super::project_gateway::verified_node_port(app, subnet).await.ok()
}

// Persistent bridge links boot disconnected. Repair one freshly observed
// inactive worker per pass, only after installing the current bridge policy.
pub(super) fn inactive_worker(
    tx: &mut Transaction<'_>,
    subnet: Uuid,
    host: Uuid,
    bridge: &str,
) -> Result<Option<(String, Uuid)>> {
    let row = tx.query_opt(
        "SELECT j.name,b.vm_id,p.id,b.tap
         FROM vmotter.network_port_evidence e
         JOIN vmotter.network_port_bindings b ON b.id=e.binding_id
         JOIN vmotter.network_ports p ON p.id=b.port_id
         JOIN vmotter.vks_worker_reservations r ON r.port_id=p.id AND r.fleet_host_id=b.host_id
         JOIN vmotter.jobs j ON j.id=r.id AND j.managed_vks_worker_id=r.id
             AND j.project_id=r.project_id AND j.network_port_id=p.id
         JOIN vmotter.fleet_hosts h ON h.id=b.host_id AND h.worker_name=j.host
         JOIN vmotter.vks_worker_groups g ON g.id=r.group_id AND g.project_id=r.project_id
         JOIN vmotter.vks_clusters c ON c.id=g.cluster_id AND c.project_id=g.project_id
         JOIN vmotter.subnets s ON s.id=p.subnet_id AND s.vpc_id=c.vpc_id
         WHERE p.subnet_id=$1 AND g.subnet_id=$1 AND b.host_id=$2 AND b.bridge=$3
           AND p.withdrawn_at IS NULL AND p.released_at IS NULL
           AND e.state='inactive' AND e.observed_at BETWEEN now()-interval '90 seconds' AND now()
           AND j.status='succeeded' AND j.deletion_state IS NULL AND b.vm_id::text=j.result->>'id'
           AND p.mac::text=lower(j.result->>'private_mac')
           AND b.node_uid IS NOT DISTINCT FROM r.node_uid
           AND (b.cluster_id IS NULL OR b.cluster_id=c.id::text)
           AND r.state IN ('joining','ready') AND g.retired_at IS NULL AND g.retirement_requested_at IS NULL
           AND c.kind='managed' AND c.desired_state='present' AND c.observed_state='ready'
           AND NOT EXISTS (SELECT 1 FROM vmotter.vks_worker_retirements t WHERE t.reservation_id=r.id)
         ORDER BY random() LIMIT 1 FOR NO KEY UPDATE OF r,j,p,b SKIP LOCKED",
        &[&subnet, &host, &bridge],
    )?;
    Ok(row.filter(|r| r.get::<_, &str>(3) == tap(r.get(2)))
        .map(|r| (r.get(0), r.get(1))))
}

pub(super) async fn reconcile(app: App) {
    let aliases = app.config.managed_vks_executor.as_ref()
        .is_some_and(|settings| !settings.web_alias_edge_addresses.is_empty());
    let mut tick = crate::clock::delayed_interval(Duration::from_secs(if aliases { 10 } else { 30 }));
    loop {
        let (subnets, periodic) = tokio::select! {
            _ = tick.tick() => {
                // A full pass covers the requests already queued.
                WEB_BRIDGE_REFRESH.take();
                (app.config.managed_subnets.keys().copied().collect(), true)
            }
            _ = WEB_BRIDGE_REFRESH.ready.notified() => (WEB_BRIDGE_REFRESH.take(), false),
        };
        for subnet in subnets
            .into_iter()
            .filter(|subnet| app.config.managed_subnets.contains_key(subnet))
        {
            let node_port = gateway_port(&app, subnet).await;
            // Refresh each host independently. One subnet can have bindings on several bridges.
            for placement in app.config.managed_subnets[&subnet].placements() {
                let host = placement.worker.clone();
                let runtime = runtime::Handle::current();
                let config = app.config.clone();
                let result = task::spawn_blocking(move || -> Result<()> {
                    let mut db = crate::storage::connect()?;
                    let locked: bool = db.query_one(
                        "SELECT pg_try_advisory_lock(hashtextextended($1,45171))",
                        &[&subnet.to_string()],
                    )?.get(0);
                    if !locked { return Ok(()); }
                    let Some(job) = db.query_opt(
                        "SELECT j.* FROM vmotter.jobs j JOIN vmotter.network_ports p ON p.id=j.network_port_id
                         WHERE p.subnet_id=$1 AND p.released_at IS NULL AND p.withdrawn_at IS NULL
                           AND j.host=$2 AND j.status='succeeded' AND j.deletion_state IS NULL ORDER BY j.id LIMIT 1",
                        &[&subnet, &host],
                    )?.map(Job::from) else { return Ok(()); };
                    let attached = attachment(&mut db, &config, &job)?.context("managed job lost its port")?;
                    let worker = config.workers.get(&job.host).context("worker is unavailable")?;
                    let desired = policy(&mut db, &attached, false, node_port)?;
                    runtime.block_on(sync(&config, worker, &attached, &desired))?;
                    let applied: Value = serde_json::from_slice(&desired)?;
                    db.execute(
                        "UPDATE vmotter.vks_web_targets t SET bridge_until=least(t.observed_until,applied.until)
                         FROM vmotter.network_port_bindings b JOIN vmotter.network_ports p ON p.id=b.port_id
                         JOIN jsonb_to_recordset($2::jsonb) AS applied(destination text,port integer,until bigint)
                           ON applied.destination=b.tap
                         WHERE t.port_id=p.id AND p.subnet_id=$1 AND b.host_id=$3 AND t.vm_id=b.vm_id AND t.node_uid=b.node_uid
                           AND t.node_port=applied.port AND t.observed_until>=applied.until",
                        &[&subnet,&applied["gateway_ports"],&attached.host],
                    )?;
                    db.execute(
                        "UPDATE vmotter.vks_web_alias_targets t SET bridge_until=least(t.observed_until,applied.until)
                         FROM vmotter.network_port_bindings b JOIN vmotter.network_ports p ON p.id=b.port_id
                         JOIN jsonb_to_recordset($2::jsonb) AS applied(destination text,port integer,until bigint)
                           ON applied.destination=b.tap
                         WHERE t.port_id=p.id AND p.subnet_id=$1 AND b.host_id=$3
                           AND (t.vm_id,t.node_uid,t.address)=(b.vm_id,b.node_uid,p.address)
                           AND t.node_port=applied.port AND t.observed_until>=applied.until",
                        &[&subnet,&applied["gateway_ports"],&attached.host],
                    )?;
                    if periodic && config.managed_vks_executor.as_ref().is_some_and(|s| s.worker_subnets.contains(&subnet))
                        && attached.config.overlay_interface.is_some() && worker.management_network.is_some()
                    {
                        let mut tx = db.transaction()?;
                        if let Some((name, vm)) = inactive_worker(&mut tx, subnet, attached.host, &attached.config.bridge)? {
                            runtime.block_on(ensure_worker_running(&config, worker, &name, vm))?;
                        }
                        tx.commit()?;
                    }
                    Ok(())
                }).await;
                match result {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => eprintln!("VMOtter managed subnet {subnet}: {error:#}"),
                    Err(error) => eprintln!("VMOtter managed subnet {subnet} task: {error}"),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vks_discovery_is_scoped_and_keeps_explicit_bridges() {
        let mut subnet: Subnet = serde_json::from_value(serde_json::json!({
            "worker":"primary","bridge":"vmo_12","overlay_interface":"vmx_12",
            "gateway_mac":"02:00:00:00:00:01",
            "vks_hosts":[{"worker":"edge","bridge":"vmo_99","overlay_interface":"vmx_p12",
                          "gateway_mac":"02:00:00:00:00:01"}]
        })).unwrap();
        let workers = ["primary","edge","new","other"].into_iter().map(|name| {
            let worker: Worker = serde_json::from_value(serde_json::json!({
                "ssh_target":name,"binary":"/bin/worker","storage":"/data","images":{},
                "management_network":if name=="other" {"outside"} else {"inside"}
            })).unwrap();
            (name.to_string(),worker)
        }).collect();
        subnet.discover(&workers).unwrap();
        assert_eq!(subnet.placements().count(), 2);
        subnet.auto_vks_hosts = true;
        subnet.discover(&workers).unwrap();
        subnet.discover(&workers).unwrap();
        assert_eq!(subnet.placements().count(), 3);
        assert_eq!(subnet.assigned("edge", true).unwrap().bridge, "vmo_99");
        assert!(subnet.assigned("new", true).unwrap().discovered);
        assert!(subnet.assigned("new", false).is_none());
        assert!(subnet.assigned("other", true).is_none());
    }

    #[tokio::test]
    async fn gateway_observations_coalesce_refreshes_by_subnet() {
        let refresh = WebBridgeRefresh::new();
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();

        refresh.enqueue(BTreeSet::new());
        assert!(refresh.take().is_empty());
        refresh.enqueue([first].into());
        refresh.enqueue([first, second].into());

        tokio::time::timeout(Duration::from_secs(1), refresh.ready.notified())
            .await
            .unwrap();
        assert_eq!(refresh.take(), BTreeSet::from([first, second]));
        assert!(refresh.take().is_empty());

        refresh.enqueue([second].into());
        tokio::time::timeout(Duration::from_secs(1), refresh.ready.notified())
            .await
            .unwrap();
        assert_eq!(refresh.take(), BTreeSet::from([second]));
    }

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn creates_job_with_its_only_address_and_rolls_back_an_unplaceable_job() -> Result<()> {
        crate::storage::initialize()?;
        let mut db = crate::storage::connect()?;
        let subnet: Uuid = db.query_one(
            "WITH region AS (INSERT INTO vmotter.network_regions(name) VALUES ('test') RETURNING id),
             zone AS (INSERT INTO vmotter.network_zones(region_id,name) SELECT id,'zone' FROM region RETURNING id,region_id),
             site AS (INSERT INTO vmotter.fleet_sites(zone_id,name) SELECT id,'rack' FROM zone RETURNING id),
             worker AS (INSERT INTO vmotter.fleet_hosts(worker_name,site_id) SELECT 'node',id FROM site),
             vpc AS (INSERT INTO vmotter.vpcs(project_id,region_id,name) SELECT 'default',id,'vpc' FROM region RETURNING id,region_id)
             INSERT INTO vmotter.subnets(vpc_id,zone_id,region_id,name,prefix)
             SELECT vpc.id,zone.id,vpc.region_id,'subnet','172.30.2.0/30' FROM vpc JOIN zone USING (region_id) RETURNING id", &[],
        )?.get(0);
        let request = Uuid::new_v4();
        let mut tx = db.transaction()?;
        let job = jobs::queue_sized_in(
            &mut tx,
            request,
            Some("node"),
            "vm",
            "ubuntu",
            VmSize::default(),
            jobs::LaunchOptions::default(),
        )?;
        assert!(
            attach_port(
                &mut tx,
                &job,
                subnet,
                request,
                "node",
                &["172.30.2.0/24".into()]
            )
            .is_err()
        );
        let job = attach_port(&mut tx, &job, subnet, request, "node", &[])
            .map_err(|(_, msg)| anyhow::anyhow!(msg))?;
        let port = job.network_port_id.context("job has no port")?;
        let original_job = job.id;
        tx.commit()?;
        assert!(same_subnet(&job, Some(subnet))?);
        assert!(!same_subnet(&job, None)?);
        let policy = internal_network::compile_bridge_policy(
            &mut db,
            internal_network::BridgePolicyRequest {
                overlay: None,
                gateway_node_port: None,
                subnet_id: subnet,
                bridge: "vmo_test".into(),
                gateway_mac: Some("02:00:00:00:00:01".into()),
                ports: BTreeMap::from([(port, tap(port))]),
            },
        )
        .map_err(|(_, msg)| anyhow::anyhow!(msg))?;
        assert_eq!(policy["ports"][0]["address"], "172.30.2.2");
        assert!(policy.get("overlay_vni").is_none());
        db.execute("UPDATE vmotter.subnets SET vni=4096 WHERE id=$1", &[&subnet])?;
        let host = db.query_one("SELECT id FROM vmotter.fleet_hosts WHERE worker_name='node'", &[])?.get(0);
        let overlay = internal_network::compile_bridge_policy(
            &mut db,
            internal_network::BridgePolicyRequest {
                overlay: Some(internal_network::OverlayWorker {
                    host_id: host,
                    interface: "vmx_test".into(),
                    gateway: true,
                    vks_gateway: false,
                }),
                gateway_node_port: None,
                subnet_id: subnet,
                bridge: "vmo_test".into(),
                gateway_mac: Some("02:00:00:00:00:01".into()),
                ports: BTreeMap::from([(port, tap(port))]),
            },
        )
        .map_err(|(_, msg)| anyhow::anyhow!(msg))?;
        assert_eq!(overlay["overlay_vni"], 4096);
        let mut tx = db.transaction()?;
        let second = Uuid::new_v4();
        let job = jobs::queue_sized_in(
            &mut tx,
            second,
            Some("node"),
            "vm-2",
            "ubuntu",
            VmSize::default(),
            jobs::LaunchOptions::default(),
        )?;
        assert!(attach_port(&mut tx, &job, subnet, second, "node", &[]).is_err());
        tx.rollback()?;
        assert!(jobs::get_by_request(second)?.is_none());

        // A stopped Worker cannot provide enough evidence to reuse an Edge-owned IP.
        let subnets = BTreeSet::from([subnet]);
        let leases = crate::edge::dhcp_reservations(&subnets, &[])?;
        assert_eq!(leases[&subnet].reservations[0].address.to_string(), "172.30.2.2");
        assert!(db.query_one(
            "SELECT edge_withdrawal_required FROM vmotter.network_ports WHERE id=$1",
            &[&port],
        )?.get::<_, bool>(0));
        let (previous_generation, _) = crate::edge::policy()?;
        let old_vm = Uuid::new_v4();
        let replacement_vm = Uuid::new_v4();
        db.execute("INSERT INTO vmotter.worker_releases (id, spec) VALUES ('fixture', '{}')", &[])?;
        db.execute(
            "INSERT INTO vmotter.worker_group (id, release_id, desired_count) VALUES ('fixture','fixture',1)",
            &[],
        )?;
        db.execute("UPDATE vmotter.subnets SET prefix='172.30.2.0/29' WHERE id=$1", &[&subnet])?;
        let replacement_request = Uuid::new_v4();
        let replacement = jobs::queue_create(replacement_request, "node", "replacement", "ubuntu")?;
        let mut tx = db.transaction()?;
        let replacement = attach_port(&mut tx, &replacement, subnet, replacement_request, "node", &[])
            .map_err(|(_, message)| anyhow::anyhow!(message))?;
        tx.execute(
            "UPDATE vmotter.jobs SET status='succeeded', worker_node_ready=true, result=$2 WHERE id=$1",
            &[&replacement.id, &serde_json::json!({"id":replacement_vm})],
        )?;
        tx.commit()?;
        let rollout = Uuid::new_v4();
        db.execute(
            "INSERT INTO vmotter.worker_rollouts (id,target_release,releases,group_id)
             VALUES ($1,'fixture',ARRAY['fixture'],'fixture')",
            &[&rollout],
        )?;
        db.execute(
            "INSERT INTO vmotter.worker_replacements (rollout_id,stage,old_job,new_job)
             VALUES ($1,0,$2,$3)",
            &[&rollout, &original_job, &replacement.id],
        )?;
        db.execute(
            "UPDATE vmotter.jobs SET status='succeeded', worker_release_id='fixture', result=$2
             WHERE id=$1",
            &[&original_job, &serde_json::json!({"id":old_vm})],
        )?;
        let old_job = jobs::get(original_job)?.context("missing old worker")?;
        let now = crate::clock::epoch_seconds()?;
        let offer = |generation, targets: &[&str], draining_ports: &[Uuid]| {
            crate::gateway_publication::offer(
                generation,
                now,
                &[vmotter_edge::HttpLoadBalancer {
                    validity: Some(vmotter_edge::RouteValidity { from: now, until: now + 60 }),
                    resource_id: None,
                    hostname: "app.example.test".into(),
                    targets: targets.iter().map(|target| target.parse().unwrap()).collect(),
                    public: true,
                    private_hostname: None,
                }],
                draining_ports,
                false,
            )
        };
        let report_gateway = |generation, gateway_offer, applied, drained_gateway_ports: &[Uuid]| -> Result<bool> {
            let status = serde_json::from_value(serde_json::json!({
                "applied": applied,
                "generation": generation,
                "http_routes": 1,
                "tcp_routes": 0,
                "gateway_offer": gateway_offer,
                "drained_gateway_ports": drained_gateway_ports,
            }))?;
            crate::edge::report(status, false, false, None, &subnets)
        };
        let vpc: Uuid = db.query_one("SELECT vpc_id FROM vmotter.subnets WHERE id=$1", &[&subnet])?.get(0);
        let dedicated = BTreeMap::from([(vpc, "app.example.test".to_owned())]);
        let pre_rollout = offer(previous_generation, &["172.30.2.2:30080"], &[])?;
        assert!(report_gateway(previous_generation, Some(pre_rollout), true, &[])?);
        assert!(worker_rollout::queue_retirement(&mut db, &old_job, old_vm, replacement_vm, &[], &dedicated).is_err());
        assert!(jobs::get(original_job)?.unwrap().deletion_state.is_none());
        let with_replacement = offer(previous_generation, &["172.30.2.2:30080", "172.30.2.3:30080"], &[])?;
        assert!(report_gateway(previous_generation, Some(with_replacement), true, &[])?);
        worker_rollout::queue_retirement(&mut db, &old_job, old_vm, replacement_vm, &[], &dedicated)?;
        let (generation, _) = crate::edge::policy()?;
        assert_eq!(generation, previous_generation + 1);
        assert!(crate::gateway_publication::drains(previous_generation)?.is_empty());
        let drains = crate::gateway_publication::drains(generation)?;
        assert_eq!(drains, vec![vmotter_edge::GatewayDrain {
            port,
            subnet,
            address: "172.30.2.2".parse()?,
        }]);


        let previous_offer = offer(previous_generation, &["172.30.2.3:30080"], &[port])?;
        assert!(!report_gateway(previous_generation, Some(previous_offer), true, &[port])?);
        assert!(report_gateway(generation, None, true, &[port])?);
        assert!(jobs::claim_next(false)?.is_none(), "generic Edge report allowed deletion");
        let incorrect = offer(generation, &["172.30.2.2:30081", "172.30.2.3:30080"], &[port])?;
        assert!(report_gateway(generation, Some(incorrect), true, &[port])?);
        assert!(jobs::claim_next(false)?.is_none(), "an old IP on a different port allowed deletion");
        let unoffered = offer(generation, &["172.30.2.3:30080"], &[])?;
        assert!(report_gateway(generation, Some(unoffered), true, &[port])?);
        assert!(jobs::claim_next(false)?.is_none(), "an unoffered drain allowed deletion");
        let open_socket = offer(generation, &["172.30.2.3:30080"], &[port])?;
        assert!(report_gateway(generation, Some(open_socket), true, &[])?);
        assert!(jobs::claim_next(false)?.is_none(), "a live socket allowed deletion");
        let unrelated = offer(generation, &["172.30.3.2:30080"], &[port])?;
        assert!(report_gateway(generation, Some(unrelated), true, &[port])?);
        assert!(jobs::claim_next(false)?.is_none(), "an unrelated backend allowed worker deletion");
        let correct = offer(generation, &["172.30.2.3:30080"], &[port])?;
        assert!(report_gateway(generation, Some(correct), true, &[port])?);
        let claim = jobs::claim_next(false)?.context("confirmed Gateway retirement did not unlock deletion")?;
        db.execute("UPDATE vmotter.gateway_applied SET complete_until=0", &[])?;
        jobs::dispatch_deletion(claim, |_| panic!("expired Gateway report allowed dispatch"))?;
        assert!(jobs::claim_next(false)?.is_none());

        db.execute(
            "UPDATE vmotter.jobs SET deletion_state='failed', deletion_error='eviction blocked' WHERE id=$1",
            &[&original_job],
        )?;
        assert_eq!(crate::gateway_publication::drains(generation)?, drains);
        assert!(jobs::claim_next(false)?.is_none());
        assert!(worker_rollout::resume(rollout, jobs::DEFAULT_PROJECT)?);
        let current_job = jobs::get(original_job)?.context("old worker vanished after retry")?;
        assert_eq!(current_job.deletion_state.as_deref(), Some("queued"));
        assert_eq!(crate::edge::policy()?.0, generation);
        assert!(jobs::claim_next(false)?.is_none(), "retry bypassed expired drain evidence");
        let retry_offer = offer(generation, &["172.30.2.3:30080"], &[port])?;
        assert!(report_gateway(generation, Some(retry_offer), true, &[port])?);
        let claim = jobs::claim_next(false)?.context("fresh drain report did not resume deletion")?;
        jobs::dispatch_deletion(claim, |job| {
            db.execute("UPDATE vmotter.gateway_applied SET complete_until=0", &[])?;
            jobs::verify_ready_deletion(job.id)
        })?;
        assert_eq!(jobs::get(original_job)?.unwrap().deletion_state.as_deref(), Some("queued"));
        assert!(jobs::claim_next(false)?.is_none(), "expired report allowed an automatic retry");
        let fresh = offer(generation, &["172.30.2.3:30080"], &[port])?;
        assert!(report_gateway(generation, Some(fresh), true, &[port])?);
        assert!(jobs::claim_next(false)?.is_some(), "a new report did not unlock the automatic retry");

        db.execute(
            "UPDATE vmotter.network_ports SET withdrawn_at=now()-interval '2 hours' WHERE id=$1",
            &[&port],
        )?;
        db.execute("UPDATE vmotter.jobs SET deletion_state='deleted' WHERE id=$1", &[&original_job])?;
        let mut tx = db.transaction()?;
        crate::networking::ipam::reserve_address(&mut tx, subnet, second)?;
        assert_ne!(tx.query_one(
            "SELECT host(address) FROM vmotter.network_ports WHERE request_id=$1", &[&second]
        )?.get::<_, String>(0), "172.30.2.2");
        tx.rollback()?;
        assert!(!db.query_one(
            "SELECT released_at IS NOT NULL FROM vmotter.network_ports WHERE id=$1",
            &[&port],
        )?.get::<_, bool>(0));

        let stale = crate::edge::withdrawals(&subnets)?[0];
        let current = crate::edge::withdrawals(&subnets)?[0];
        assert_eq!(current.port, port);
        assert_ne!(stale.offer, current.offer);
        let (generation, _) = crate::edge::policy()?;
        let report = |proof: vmotter_edge::Withdrawal, applied: bool, generation: i64| {
            let status = serde_json::from_value(serde_json::json!({
                "applied": applied,
                "generation": generation,
                "http_routes": 0,
                "tcp_routes": 0,
                "withdrawn": [proof],
            }))?;
            crate::edge::report(status, false, false, None, &subnets)
        };
        report(stale, true, generation)?;
        report(current, false, generation)?;
        report(current, true, generation - 1)?;
        report(vmotter_edge::Withdrawal { address: "172.30.2.3".parse()?, ..current }, true, generation)?;
        assert!(db.query_one("SELECT edge_withdrawn_at IS NULL FROM vmotter.network_ports WHERE id=$1", &[&port])?.get::<_, bool>(0));
        report(current, true, generation)?;
        report(stale, true, generation)?;
        let mut tx = db.transaction()?;
        crate::networking::ipam::reserve_address(&mut tx, subnet, second)?;
        assert_eq!(tx.query_one("SELECT host(address) FROM vmotter.network_ports WHERE request_id=$1", &[&second])?.get::<_, String>(0), "172.30.2.2");
        tx.commit()?;
        Ok(())
    }
}
