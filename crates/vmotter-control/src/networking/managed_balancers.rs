use anyhow::Result;
use std::collections::{BTreeSet, HashMap};
use uuid::Uuid;

use super::edge::ManagedLease;
use crate::jobs::Job;

const ELIGIBLE: &str = "j.project_id=v.project_id AND j.worker_group_id IS NULL
    AND j.worker_release_id IS NULL AND j.monitoring_slot IS NULL
    AND j.status='succeeded' AND j.deletion_state IS NULL AND j.result->>'id' IS NOT NULL
    AND p.released_at IS NULL AND p.withdrawn_at IS NULL AND NOT s.external_dhcp";
const PORTS: &str = "FROM vmotter.jobs j JOIN vmotter.network_ports p ON p.id=j.network_port_id
    JOIN vmotter.subnets s ON s.id=p.subnet_id JOIN vmotter.vpcs v ON v.id=s.vpc_id";

pub(crate) fn candidates(project: &str, subnets: &[Uuid]) -> Result<Vec<Job>> {
    if subnets.is_empty() {
        return Ok(Vec::new());
    }
    Ok(crate::storage::connect()?
        .query(
            &format!(
                "SELECT j.* {PORTS} WHERE {ELIGIBLE} AND j.project_id=$1 AND s.id=ANY($2)
                 ORDER BY j.created_at DESC, j.id DESC"
            ),
            &[&project, &subnets],
        )?
        .into_iter()
        .map(Job::from)
        .collect())
}

pub(super) fn eligible(
    db: &mut impl postgres::GenericClient,
    project: &str,
    ids: &[String],
    subnets: &[Uuid],
) -> Result<(BTreeSet<String>, BTreeSet<Uuid>)> {
    let rows = db.query(
        &format!(
            "SELECT j.result->>'id', v.id {PORTS} WHERE {ELIGIBLE}
                  AND j.project_id=$1 AND j.result->>'id'=ANY($2) AND s.id=ANY($3)"
        ),
        &[&project, &ids, &subnets],
    )?;
    let mut eligible = BTreeSet::new();
    let mut duplicates = BTreeSet::new();
    let mut scopes = BTreeSet::new();
    for row in rows {
        let id: String = row.get(0);
        scopes.insert(row.get::<_, Uuid>(1));
        if !eligible.insert(id.clone()) {
            duplicates.insert(id);
        }
    }
    eligible.retain(|id| !duplicates.contains(id));
    Ok((eligible, scopes))
}

pub(crate) fn active(subnets: &[Uuid]) -> Result<HashMap<Uuid, (String, ManagedLease)>> {
    if subnets.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = crate::storage::connect()?.query(
        &format!("SELECT j.result->>'id', j.project_id, s.id, v.id, host(p.address), min(lease.expires_at)
                  {PORTS} JOIN vmotter.network_port_bindings binding ON binding.port_id=p.id
                    AND binding.vm_id::text=j.result->>'id'
                  JOIN vmotter.fleet_hosts host ON host.id=binding.host_id AND host.worker_name=j.host
                  JOIN vmotter.network_port_evidence nic ON nic.binding_id=binding.id
                  CROSS JOIN vmotter.edge_policy edge
                  CROSS JOIN LATERAL jsonb_to_recordset(coalesce(nullif(edge.status->'managed_leases','null'::jsonb),'[]'::jsonb))
                    AS lease(subnet uuid,address text,mac text,expires_at bigint)
                  WHERE {ELIGIBLE} AND s.id=ANY($1)
                    AND lease.subnet=s.id AND lease.address=host(p.address) AND lease.mac=p.mac::text
                    AND nic.state='connected' AND nic.observed_at>now()-interval '90 seconds'
                    AND edge.id AND edge.status->>'applied'='true' AND edge.reported_at>now()-interval '90 seconds'
                    AND (edge.status->>'generation')::bigint=edge.generation AND lease.expires_at>extract(epoch from now())
                  GROUP BY j.id,s.id,v.id,p.address"),
        &[&subnets],
    )?;
    let mut addresses = HashMap::new();
    let mut duplicates = BTreeSet::new();
    for row in rows {
        let vm = row.get::<_, String>(0).parse()?;
        let lease = ManagedLease {
            subnet: row.get(2),
            vpc: row.get(3),
            address: row.get::<_, String>(4).parse()?,
            expires_at: row.get::<_, i64>(5).try_into()?,
        };
        if addresses.insert(vm, (row.get(1), lease)).is_some() {
            duplicates.insert(vm);
        }
    }
    addresses.retain(|id, _| !duplicates.contains(id));
    Ok(addresses)
}
