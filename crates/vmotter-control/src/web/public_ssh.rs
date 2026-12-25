use super::*;
use std::{collections::HashMap, net::SocketAddrV4};
use vmotter_edge::{RouteValidity, SshTlsRoute};

impl Config {
    pub(super) fn public_ssh_port(&self) -> Option<u16> {
        if self.ssh_version_addendum { Some(22) } else { self.ssh_tls_port }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    enabled: bool,
}

pub(super) async fn change(
    State(app): State<App>,
    Path(id): Path<Uuid>,
    axum::Extension(auth::ProjectScope(project)): axum::Extension<auth::ProjectScope>,
    Json(input): Json<Request>,
) -> Result<StatusCode, ApiError> {
    if input.enabled && app.config.public_ssh_port().is_none() {
        return Err((
            StatusCode::CONFLICT,
            "Set up the public SSH listener on the Edge first.",
        ));
    }
    let managed_subnets = super::edge_routes::balancer_subnets(&app.config);
    let zone = app.config.cloudflare_zone.clone();
    let config = app.config.clone();
    task::spawn_blocking(move || -> Result<_, ApiError> {
        let mut db = crate::storage::connect().map_err(internal)?;
        let mut tx = db.transaction().map_err(internal)?;
        tx.query_one("SELECT id FROM vmotter.edge_policy WHERE id FOR UPDATE", &[]).map_err(internal)?;
        let job = tx.query_opt(
            "SELECT j.public_hostname, COALESCE(r.name,j.dns_region), j.public_dns_label, j.network_port_id
             FROM vmotter.jobs j LEFT JOIN vmotter.network_ports p ON p.id=j.network_port_id
             LEFT JOIN vmotter.subnets s ON s.id=p.subnet_id
             LEFT JOIN vmotter.vpcs v ON v.id=s.vpc_id
             LEFT JOIN vmotter.network_regions r ON r.id=s.region_id
             WHERE j.id=$1 AND j.project_id=$2 AND j.managed_vks_worker_id IS NULL AND j.worker_group_id IS NULL AND j.worker_release_id IS NULL
               AND j.monitoring_slot IS NULL AND j.status='succeeded' AND j.deletion_state IS NULL
               AND ( (j.network_port_id IS NULL AND NOT j.internal_only AND j.result->>'private_mac' <> '')
                  OR (v.project_id=j.project_id AND j.result->>'ssh_host_key' <> '' AND
                    (NOT $3 OR (s.id=ANY($4) AND NOT s.external_dhcp AND p.released_at IS NULL AND p.withdrawn_at IS NULL))) )
             FOR UPDATE OF j",
            &[&id, &project, &input.enabled, &managed_subnets],
        ).map_err(internal)?.ok_or((StatusCode::NOT_FOUND, "This instance cannot publish direct SSH."))?;
        if input.enabled {
            let region: Option<String> = job.get(1);
            let managed = job.get::<_, Option<Uuid>>(3).is_some();
            let hostname = if managed {
                hostname(&job.get::<_, String>(2), region.as_deref(), zone.as_deref())
            } else { job.get(0) };
            if hostname.as_deref().is_some_and(|hostname| super::edge_routes::gateway_hostname(&config, hostname)) {
                return Err(super::edge_routes::GATEWAY_HOSTNAME_CONFLICT);
            }
            let addresses = crate::networking::settings::regional_ingress().map_err(internal)?;
            if hostname.is_none() || !region.as_ref().and_then(|region| addresses.get(region)).is_some_and(std::net::IpAddr::is_ipv4) {
                return Err((StatusCode::CONFLICT, "Configure an IPv4 public address for this instance's region."));
            }
        }
        if tx.execute("UPDATE vmotter.jobs SET ssh_tls_enabled=$2 WHERE id=$1 AND ssh_tls_enabled IS DISTINCT FROM $2", &[&id,&input.enabled])
            .map_err(internal)? > 0 {
            tx.execute("UPDATE vmotter.edge_policy SET generation=generation+1,status=NULL,reported_at=NULL WHERE id", &[])
                .map_err(internal)?;
        }
        tx.commit().map_err(internal)?;
        Ok(StatusCode::NO_CONTENT)
    }).await.map_err(internal)?
}

pub(super) fn hostname(label: &str, region: Option<&str>, zone: Option<&str>) -> Option<String> {
    let region = region.filter(|region| crate::dns::valid_region(region))?;
    let host = crate::dns::public_name(label, Some(region), zone?);
    vmotter_edge::valid_hostname(&host).then_some(host)
}

pub(super) fn managed_regions(config: &Config, jobs: &[Job]) -> Result<HashMap<Uuid, String>> {
    let approved = super::edge_routes::balancer_subnets(config);
    let ports: Vec<_> = jobs.iter().filter_map(|job| job.network_port_id).collect();
    if config.public_ssh_port().is_none() || config.cloudflare_zone.is_none() || approved.is_empty() || ports.is_empty() {
        return Ok(HashMap::new());
    }
    let regions = crate::networking::settings::regional_ingress()?;
    Ok(crate::storage::connect()?.query(
        "SELECT p.id,r.name FROM vmotter.network_ports p JOIN vmotter.subnets s ON s.id=p.subnet_id
         JOIN vmotter.network_regions r ON r.id=s.region_id
         WHERE p.id=ANY($1) AND s.id=ANY($2) AND NOT s.external_dhcp
           AND p.released_at IS NULL AND p.withdrawn_at IS NULL", &[&ports,&approved],
    )?.into_iter().filter_map(|row| {
        let region: String = row.get(1);
        regions.get(&region).is_some_and(std::net::IpAddr::is_ipv4).then(|| (row.get(0),region))
    }).collect())
}

pub(super) fn managed_routes(
    leases: &HashMap<Uuid, (String, crate::networking::edge::ManagedLease)>,
    now: u64,
    zone: Option<&str>,
) -> Result<Vec<(Uuid, SshTlsRoute, Uuid)>> {
    if leases.is_empty() || zone.is_none() { return Ok(Vec::new()); }
    let regions = crate::networking::settings::regional_ingress()?;
    let rows = crate::storage::connect()?.query(
        "SELECT j.public_dns_label,r.name,j.result->>'id',j.project_id,s.id
         FROM vmotter.jobs j JOIN vmotter.network_ports p ON p.id=j.network_port_id
         JOIN vmotter.subnets s ON s.id=p.subnet_id JOIN vmotter.network_regions r ON r.id=s.region_id
         WHERE j.ssh_tls_enabled AND j.status='succeeded' AND j.deletion_state IS NULL
           AND j.result->>'ssh_host_key' <> '' AND j.result->>'id' IS NOT NULL
           AND j.managed_vks_worker_id IS NULL AND j.worker_group_id IS NULL AND j.worker_release_id IS NULL AND j.monitoring_slot IS NULL
         ORDER BY j.public_dns_label", &[],
    )?;
    let from = (now / 5 * 5).saturating_sub(5);
    let mut routes = Vec::new();
    for row in rows {
        let region: String = row.get(1);
        if !regions.get(&region).is_some_and(std::net::IpAddr::is_ipv4) { continue; }
        let vm = row.get::<_, String>(2).parse::<Uuid>()?;
        let Some((project, lease)) = leases.get(&vm) else { continue; };
        if *project != row.get::<_, String>(3) || lease.subnet != row.get::<_, Uuid>(4) { continue; }
        let until = lease.expires_at.min(from.saturating_add(65));
        if until <= now { continue; }
        if let Some(hostname) = hostname(&row.get::<_, String>(0), Some(&region), zone) {
            routes.push((vm, SshTlsRoute {
                hostname, target: SocketAddrV4::new(lease.address, 22),
                validity: RouteValidity { from, until },
            }, lease.subnet));
        }
    }
    Ok(routes)
}

pub(super) fn routes(
    leases: &HashMap<Uuid, crate::dns::ActiveLease>,
    now: u64,
) -> Result<Vec<(Uuid, SshTlsRoute)>> {
    let regions = crate::networking::settings::regional_ingress()?;
    let mut targets = Vec::new();
    for row in crate::storage::connect()?.query(
        "SELECT public_hostname,dns_region,result->>'id' FROM vmotter.jobs
         WHERE ssh_tls_enabled AND status='succeeded' AND deletion_state IS NULL AND NOT internal_only
           AND project_id='default' AND managed_vks_worker_id IS NULL AND worker_group_id IS NULL AND worker_release_id IS NULL
           AND monitoring_slot IS NULL AND network_port_id IS NULL
           AND public_hostname IS NOT NULL AND dns_region IS NOT NULL AND result->>'id' IS NOT NULL
         ORDER BY public_hostname",
        &[],
    )? {
        let region: String = row.get(1);
        if !regions.get(&region).is_some_and(std::net::IpAddr::is_ipv4) { continue; }
        let vm = row.get::<_, String>(2).parse::<Uuid>()?;
        let Some(lease) = leases.get(&vm) else { continue; };
        let from = (now / 5 * 5).saturating_sub(5);
        let until = lease.expires_at.min(from.saturating_add(65));
        if until <= now { continue; }
        targets.push((vm, SshTlsRoute {
            hostname: row.get(0),
            target: SocketAddrV4::new(lease.address, 22),
            validity: RouteValidity { from, until },
        }));
    }
    Ok(targets)
}

pub(super) fn route_target(vm: Uuid, hostname: &str, version_addendum: bool) -> crate::route_evidence::Target {
    crate::route_evidence::Target {
        kind: if version_addendum { "ssh_version" } else { "ssh_tls" }.into(),
        listener: hostname.into(),
        vm,
        port: 22,
    }
}
