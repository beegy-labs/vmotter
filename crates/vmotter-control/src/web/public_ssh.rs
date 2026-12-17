use super::*;
use std::{collections::HashMap, net::SocketAddrV4};
use vmotter_edge::{RouteValidity, SshTlsRoute};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    enabled: bool,
}

pub(super) async fn change(
    State(app): State<App>,
    Path(id): Path<Uuid>,
    Json(input): Json<Request>,
) -> Result<StatusCode, ApiError> {
    if input.enabled && app.config.ssh_tls_port.is_none() {
        return Err((
            StatusCode::CONFLICT,
            "Set up the public SSH listener on the Edge first.",
        ));
    }
    task::spawn_blocking(move || -> Result<_, ApiError> {
        let mut db = crate::storage::connect().map_err(internal)?;
        let mut tx = db.transaction().map_err(internal)?;
        tx.query_one("SELECT id FROM vmotter.edge_policy WHERE id FOR UPDATE", &[]).map_err(internal)?;
        let job = tx.query_opt(
            "SELECT public_hostname,dns_region FROM vmotter.jobs
             WHERE id=$1 AND project_id='default' AND worker_group_id IS NULL AND worker_release_id IS NULL
               AND monitoring_slot IS NULL AND network_port_id IS NULL AND status='succeeded'
               AND deletion_state IS NULL AND NOT internal_only AND result->>'private_mac' <> '' FOR UPDATE",
            &[&id],
        ).map_err(internal)?.ok_or((StatusCode::NOT_FOUND, "This instance cannot publish direct SSH."))?;
        if input.enabled {
            let region: Option<String> = job.get(1);
            let hostname: Option<String> = job.get(0);
            let addresses = crate::networking::settings::regional_ingress().map_err(internal)?;
            if hostname.is_none() || !region.as_ref().and_then(|region| addresses.get(region)).is_some_and(std::net::IpAddr::is_ipv4) {
                return Err((StatusCode::CONFLICT, "Configure an IPv4 public address for this instance's region."));
            }
        }
        tx.execute("UPDATE vmotter.jobs SET ssh_tls_enabled=$2 WHERE id=$1", &[&id,&input.enabled])
            .map_err(internal)?;
        tx.commit().map_err(internal)?;
        Ok(StatusCode::NO_CONTENT)
    }).await.map_err(internal)?
}

pub(super) fn routes(
    leases: &HashMap<Uuid, crate::dns::ActiveLease>,
    now: u64,
) -> Result<Vec<SshTlsRoute>> {
    let regions = crate::networking::settings::regional_ingress()?;
    let mut targets = Vec::new();
    for row in crate::storage::connect()?.query(
        "SELECT public_hostname,dns_region,result->>'id' FROM vmotter.jobs
         WHERE ssh_tls_enabled AND status='succeeded' AND deletion_state IS NULL AND NOT internal_only
           AND project_id='default' AND worker_group_id IS NULL AND worker_release_id IS NULL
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
        targets.push(SshTlsRoute {
            hostname: row.get(0),
            target: SocketAddrV4::new(lease.address, 22),
            validity: RouteValidity { from, until },
        });
    }
    Ok(targets)
}
