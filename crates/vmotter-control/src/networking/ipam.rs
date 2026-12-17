use anyhow::{Context, Result, ensure};
use postgres::Transaction;
use uuid::Uuid;

pub(crate) fn reserve_address(tx: &mut Transaction<'_>, subnet_id: Uuid, request_id: Uuid) -> Result<(), postgres::Error> {
    tx.execute(
        "UPDATE vmotter.network_ports p SET released_at=now() FROM vmotter.jobs j
             WHERE p.subnet_id=$1 AND j.network_port_id=p.id AND j.deletion_state='deleted'
               AND p.released_at IS NULL AND p.withdrawn_at < now() - interval '1 hour'
               AND (NOT p.edge_withdrawal_required OR p.edge_withdrawn_at >= p.withdrawn_at)
               AND NOT EXISTS (SELECT 1 FROM vmotter.network_port_bindings b WHERE b.port_id=p.id)",
        &[&subnet_id],
    )
    ?;

    // Test the first usable address after the gateway, then the address
    // following each live reservation. This also finds holes after release.
    tx.execute(
            "WITH candidates AS (
                SELECT network(prefix)::inet + 2 AS address FROM vmotter.subnets WHERE id = $1
                UNION ALL
                SELECT address + 1 FROM vmotter.network_ports WHERE subnet_id = $1 AND released_at IS NULL
            ), free AS (
                SELECT set_masklen(c.address, 32) AS address
                FROM candidates c JOIN vmotter.subnets s ON s.id = $1
                WHERE set_masklen(c.address, 32) < set_masklen(broadcast(s.prefix), 32)
                  AND NOT EXISTS (
                    SELECT 1 FROM vmotter.network_ports p
                    WHERE p.subnet_id = s.id AND p.address = set_masklen(c.address, 32) AND p.released_at IS NULL
                  )
                ORDER BY c.address LIMIT 1
            )
            INSERT INTO vmotter.network_ports (request_id, subnet_id, address, mac)
            SELECT $2::uuid, $1, address,
                ('02' || substr(md5($2::uuid::text), 1, 10))::macaddr
            FROM free ON CONFLICT (request_id) DO NOTHING",
            &[&subnet_id, &request_id],
        )?;
    Ok(())
}

pub(crate) fn allocate_vm_port(
    tx: &mut Transaction<'_>,
    job: Uuid,
    project: &str,
    subnet: Uuid,
    request: Uuid,
    worker: &str,
) -> Result<()> {
    ensure!(tx.query_opt(
        "SELECT s.id FROM vmotter.subnets s JOIN vmotter.vpcs v ON v.id=s.vpc_id
         JOIN vmotter.fleet_sites site ON site.zone_id=s.zone_id JOIN vmotter.fleet_hosts h ON h.site_id=site.id
         WHERE s.id=$1 AND v.project_id=$2 AND h.worker_name=$3 AND NOT s.external_dhcp FOR UPDATE OF s",
        &[&subnet,&project,&worker],
    )?.is_some(), "managed VM has no eligible worker in its subnet Zone");
    reserve_address(tx,subnet,request)?;
    tx.query_opt(
        "UPDATE vmotter.jobs j SET network_port_id=p.id FROM vmotter.network_ports p
         WHERE j.id=$1 AND j.project_id=$2 AND p.request_id=$3 AND p.subnet_id=$4 AND p.released_at IS NULL AND p.withdrawn_at IS NULL
           AND (j.network_port_id IS NULL OR j.network_port_id=p.id)
           AND (j.network_port_id=p.id OR NOT EXISTS (SELECT 1 FROM vmotter.network_port_bindings b WHERE b.port_id=p.id))
         RETURNING j.id",
        &[&job,&project,&request,&subnet],
    )?.context("no usable address remains or the request already owns another port")?;
    Ok(())
}
