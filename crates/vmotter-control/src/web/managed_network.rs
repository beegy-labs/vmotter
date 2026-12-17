use super::*;
use postgres::{Client, Transaction};
use std::collections::BTreeSet;

pub(super) async fn project_quota(Path(project): Path<String>) -> Result<Json<Value>, ApiError> {
    task::spawn_blocking(move || -> Result<_, ApiError> {
        let mut db = crate::storage::connect().map_err(internal)?;
        if db
            .query_opt("SELECT id FROM vmotter.projects WHERE id=$1", &[&project])
            .map_err(internal)?
            .is_none()
        {
            return Err((StatusCode::NOT_FOUND, "Project not found."));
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
                "Check the project and nonnegative compute limits.",
            )
        })?;
        tx.commit().map_err(internal)?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
    .map_err(internal)?
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Subnet {
    pub(super) worker: String,
    bridge: String,
    gateway_mac: String,
}

pub(super) fn validate(config: &Config) -> Result<()> {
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
                .all(|id| !id.is_nil() && !config.managed_subnets.contains_key(id)),
        "a subnet may have one DHCP owner and the Edge supports up to 64 subnets"
    );
    ensure!(
        config
            .reserved_networks
            .iter()
            .all(|prefix| internal_network::valid_prefix(prefix)),
        "reserved networks must be canonical IPv4 prefixes"
    );
    let mut bridges = BTreeSet::new();
    for subnet in config.managed_subnets.values() {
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
    Ok(())
}

#[derive(Serialize)]
pub(super) struct Choice {
    id: Uuid,
    name: String,
    prefix: String,
}

pub(super) async fn available(State(app): State<App>) -> Result<Json<Vec<Choice>>, ApiError> {
    task::spawn_blocking(move || -> Result<_> {
        if app.config.managed_subnets.is_empty() {
            return Ok(Vec::new());
        }
        let mut db = crate::storage::connect()?;
        let settings = serde_json::to_value(app.config.managed_subnets.iter()
            .map(|(id, subnet)| (id.to_string(), subnet.worker.as_str())).collect::<BTreeMap<_, _>>())?;
        Ok(db.query(
            "SELECT s.id, v.name || ' / ' || s.name, s.prefix::text
             FROM vmotter.subnets s JOIN vmotter.vpcs v ON v.id=s.vpc_id
             JOIN jsonb_each_text($1) configured ON configured.key=s.id::text
             WHERE v.project_id='default' AND NOT s.external_dhcp AND EXISTS (
                 SELECT 1 FROM vmotter.fleet_hosts h JOIN vmotter.fleet_sites site ON site.id=h.site_id
                 WHERE h.worker_name=configured.value AND site.zone_id=s.zone_id
             ) AND NOT EXISTS (SELECT 1 FROM unnest($2::text[]) AS r(prefix) WHERE r.prefix::cidr && s.prefix)
             ORDER BY v.name,s.name,s.id",
            &[&settings,&app.config.reserved_networks],
        )?.into_iter().map(|row| Choice { id: row.get(0), name: row.get(1), prefix: row.get(2) }).collect())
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
         JOIN vmotter.fleet_sites site ON site.zone_id=s.zone_id
         JOIN vmotter.fleet_hosts h ON h.site_id=site.id
         WHERE s.id=$1 AND h.worker_name=$2
             AND NOT EXISTS (SELECT 1 FROM unnest($3::text[]) AS r(prefix) WHERE r.prefix::cidr && s.prefix)",
        &[&subnet,&worker,&reserved],
    ).map_err(internal)?.is_none() {
        return Err((StatusCode::CONFLICT, "The managed subnet has no configured worker in its Zone."));
    }
    internal_network::reserve_address(tx, subnet, request)?;
    tx.query_opt(
        "UPDATE vmotter.jobs j SET network_port_id=p.id
         FROM vmotter.network_ports p
         WHERE j.id=$1 AND j.project_id='default' AND p.request_id=$2 AND p.subnet_id=$3
           AND (j.network_port_id IS NULL OR j.network_port_id=p.id)
           AND p.released_at IS NULL AND (j.network_port_id = p.id OR NOT EXISTS (
               SELECT 1 FROM vmotter.network_port_bindings b WHERE b.port_id=p.id))
         RETURNING j.*",
        &[&job.id, &request, &subnet],
    )
    .map_err(internal)?
    .map(Job::from)
    .ok_or((
        StatusCode::CONFLICT,
        "The request already identifies a different or reserved port.",
    ))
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

fn tap(id: Uuid) -> String {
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
        .filter(|settings| settings.worker == job.host)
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
) -> Result<Vec<u8>> {
    let rows = db.query(
        "SELECT p.id,b.tap
         FROM vmotter.network_ports p LEFT JOIN vmotter.network_port_bindings b ON b.port_id=p.id
         LEFT JOIN vmotter.jobs j ON j.network_port_id=p.id
         WHERE p.subnet_id=$1 AND p.released_at IS NULL AND p.withdrawn_at IS NULL
           AND (b.host_id=$2 OR j.host=$3)
           AND (NOT $4 OR p.id<>$5)",
        &[
            &attachment.subnet_id,
            &attachment.host,
            &attachment.config.worker,
            &exclude_current,
            &attachment.port,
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
    let value = internal_network::compile_bridge_policy(
        db,
        internal_network::BridgePolicyRequest {
            subnet_id: attachment.subnet_id,
            bridge: attachment.config.bridge.clone(),
            ports,
            gateway_mac: Some(attachment.config.gateway_mac.clone()),
        },
    )
    .map_err(|(_, message)| anyhow::anyhow!(message))?;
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
        &["sync-isolated-bridge", &attachment.config.bridge],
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
    // The bridge policy and DHCP reservation have already been withdrawn. Keep the
    // address reserved for the maximum remaining static dnsmasq lease lifetime.
    let mut tx = db.transaction()?;
    tx.execute(
        "DELETE FROM vmotter.network_port_bindings WHERE port_id=$1",
        &[&attachment.port],
    )?;
    tx.execute(
        "UPDATE vmotter.network_ports SET withdrawn_at=COALESCE(withdrawn_at,now()) WHERE id=$1",
        &[&attachment.port],
    )?;
    tx.commit()?;
    Ok(())
}

pub(super) async fn reconcile(app: App) {
    let mut tick = crate::clock::delayed_interval(Duration::from_secs(30));
    loop {
        tick.tick().await;
        for &subnet in app.config.managed_subnets.keys() {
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
                       AND j.status='succeeded' AND j.deletion_state IS NULL ORDER BY j.id LIMIT 1",
                    &[&subnet],
                )?.map(Job::from) else { return Ok(()); };
                let attached = attachment(&mut db, &config, &job)?.context("managed job lost its port")?;
                let worker = config.workers.get(&job.host).context("worker is unavailable")?;
                let desired = policy(&mut db, &attached, false)?;
                runtime.block_on(sync(&config, worker, &attached, &desired))
            }).await;
            match result {
                Ok(Ok(())) => {}
                Ok(Err(error)) => eprintln!("VMOtter managed subnet {subnet}: {error:#}"),
                Err(error) => eprintln!("VMOtter managed subnet {subnet} task: {error}"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        tx.commit()?;
        assert!(same_subnet(&job, Some(subnet))?);
        assert!(!same_subnet(&job, None)?);
        let policy = internal_network::compile_bridge_policy(
            &mut db,
            internal_network::BridgePolicyRequest {
                subnet_id: subnet,
                bridge: "vmo_test".into(),
                gateway_mac: Some("02:00:00:00:00:01".into()),
                ports: BTreeMap::from([(port, tap(port))]),
            },
        )
        .map_err(|(_, msg)| anyhow::anyhow!(msg))?;
        assert_eq!(policy["ports"][0]["address"], "172.30.2.2");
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
        Ok(())
    }
}
