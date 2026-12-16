use super::{Config, FilePath, guest_network, internal_network};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeSet, fs};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Site {
    region: String,
    zone: String,
    site: String,
    vpc: String,
    subnet: String,
    external_prefix: String,
    servers: Vec<Machine>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Machine {
    id: Uuid,
    name: String,
    worker: Option<String>,
    roles: BTreeSet<String>,
}

impl Site {
    fn validate(&self, config: &Config) -> Result<()> {
        let mut names = BTreeSet::new();
        let mut ids = BTreeSet::new();
        let mut workers = BTreeSet::new();
        ensure!(
            !self.servers.is_empty(),
            "provide at least one physical server"
        );
        for name in [
            &self.region,
            &self.zone,
            &self.site,
            &self.vpc,
            &self.subnet,
        ] {
            ensure!(
                crate::dns::valid_region(name),
                "use DNS labels for inventory names"
            );
        }
        for m in &self.servers {
            ensure!(
                !m.id.is_nil()
                    && ids.insert(m.id)
                    && names.insert(&m.name)
                    && vmotter_edge::valid_hostname(&m.name),
                "duplicate or invalid physical identity"
            );
            ensure!(
                !m.roles.is_empty()
                    && m.roles.iter().all(|role| matches!(
                        role.as_str(),
                        "compute"
                            | "controller"
                            | "postgresql"
                            | "clickhouse"
                            | "edge"
                            | "collector"
                    )),
                "unknown or empty server roles"
            );
            ensure!(
                m.roles.contains("compute") == m.worker.is_some(),
                "only compute servers must reference a worker"
            );
            if let Some(name) = &m.worker {
                ensure!(
                    workers.insert(name)
                        && config
                            .workers
                            .get(name)
                            .is_some_and(|w| w.network.is_some()),
                    "duplicate worker or missing worker network"
                );
            }
        }
        Ok(())
    }
}

// Explicit adoption of a pre-existing guest network. No guest, bridge or DHCP changes.
pub fn register_site(config: &FilePath, inventory: &FilePath, apply: bool) -> Result<Value> {
    let config: Config = serde_json::from_slice(&fs::read(config)?)?;
    let input: Site = serde_json::from_slice(&fs::read(inventory)?)?;
    input.validate(&config)?;
    let mut db = crate::storage::connect()?;
    let mut tx = db.transaction()?;
    internal_network::lock_prefix_changes(&mut tx)?;
    let prefix = guest_network::registered_prefix(&mut tx, config.guest_network.as_ref())?
        .context("configure an existing guest network first")?;
    ensure!(
        input.external_prefix == prefix,
        "guest network differs from inventory"
    );
    ensure!(!tx.query_one("SELECT EXISTS (SELECT 1 FROM vmotter.network_exclusions WHERE prefix && $1::text::cidr)",&[&prefix])?.get::<_,bool>(0),"guest network overlaps an excluded range");
    tx.execute(
        "INSERT INTO vmotter.network_regions(name) VALUES ($1) ON CONFLICT DO NOTHING",
        &[&input.region],
    )?;
    let region: Uuid = tx
        .query_one(
            "SELECT id FROM vmotter.network_regions WHERE name=$1",
            &[&input.region],
        )?
        .get(0);
    tx.execute(
        "INSERT INTO vmotter.network_zones(region_id,name) VALUES ($1,$2) ON CONFLICT DO NOTHING",
        &[&region, &input.zone],
    )?;
    let zone: Uuid = tx
        .query_one(
            "SELECT id FROM vmotter.network_zones WHERE region_id=$1 AND name=$2",
            &[&region, &input.zone],
        )?
        .get(0);
    tx.execute(
        "INSERT INTO vmotter.fleet_sites(zone_id,name) VALUES ($1,$2) ON CONFLICT DO NOTHING",
        &[&zone, &input.site],
    )?;
    let site: Uuid = tx
        .query_one(
            "SELECT id FROM vmotter.fleet_sites WHERE zone_id=$1 AND name=$2",
            &[&zone, &input.site],
        )?
        .get(0);
    tx.execute("INSERT INTO vmotter.vpcs(region_id,project_id,name) VALUES ($1,'default',$2) ON CONFLICT DO NOTHING",&[&region,&input.vpc])?;
    let vpc: Uuid = tx
        .query_one(
            "SELECT id FROM vmotter.vpcs WHERE region_id=$1 AND project_id='default' AND name=$2",
            &[&region, &input.vpc],
        )?
        .get(0);
    let added = tx.execute(
        "INSERT INTO vmotter.subnets(vpc_id,zone_id,region_id,name,prefix,external_dhcp)
        VALUES ($1,$2,$3,$4,$5::text::cidr,true) ON CONFLICT DO NOTHING",
        &[&vpc, &zone, &region, &input.subnet, &prefix],
    )?;
    ensure!(tx.query_opt("SELECT id FROM vmotter.subnets WHERE vpc_id=$1 AND zone_id=$2 AND name=$3 AND prefix=$4::text::cidr AND external_dhcp",&[&vpc,&zone,&input.subnet,&prefix])?.is_some(),"conflicting subnet or external DHCP registration");
    let mut machines = Vec::new();
    for machine in &input.servers {
        let worker = if let Some(name) = &machine.worker {
            let row = tx
                .query_opt(
                    "SELECT id,site_id FROM vmotter.fleet_hosts WHERE worker_name=$1 FOR UPDATE",
                    &[name],
                )?
                .context("start the controller first to register the worker")?;
            let id: Uuid = row.get(0);
            let old: Option<Uuid> = row.get(1);
            ensure!(
                old.is_none_or(|s| s == site),
                "worker belongs to another site"
            );
            if old.is_none() {
                tx.execute(
                    "UPDATE vmotter.fleet_hosts SET site_id=$1 WHERE id=$2",
                    &[&site, &id],
                )?;
                tx.execute("INSERT INTO vmotter.fleet_host_events(host_id,actor,source,action,details) VALUES ($1,current_user,'cli','site_registered',jsonb_build_object('site_id',$2::uuid))",&[&id,&site])?;
            }
            Some(id)
        } else {
            None
        };
        let roles: Vec<_> = machine.roles.iter().cloned().collect();
        let standalone_site = worker.is_none().then_some(site);
        let values: &[&(dyn postgres::types::ToSql + Sync)] = &[
            &machine.id,
            &machine.name,
            &standalone_site,
            &roles,
            &worker,
        ];
        let changed=tx.execute("INSERT INTO vmotter.physical_servers(id,name,site_id,roles,worker_id) VALUES ($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING",values)?;
        ensure!(tx.query_opt("SELECT id FROM vmotter.physical_servers WHERE id=$1 AND name=$2 AND site_id IS NOT DISTINCT FROM $3 AND roles=$4 AND worker_id IS NOT DISTINCT FROM $5",values)?.is_some(),"physical server conflicts with inventory");
        machines.push(
            json!({"name":machine.name,"roles":roles,"worker":machine.worker,"new":changed>0}),
        );
    }
    if apply {
        tx.commit()?
    } else {
        tx.rollback()?
    }
    Ok(
        json!({"applied":apply,"region":input.region,"zone":input.zone,"site":input.site,"vpc":input.vpc,"subnet":input.subnet,"external_dhcp":prefix,"new_subnet":added>0,"servers":machines}),
    )
}

pub(super) fn inventory(config: &Config, region: Option<String>) -> Result<Value> {
    let mut db = crate::storage::connect()?;
    let mut data: Value = db
        .query_one(include_str!("site_inventory.sql"), &[&region])?
        .get(0);
    if let Some(pool) = data["external"].as_object_mut() {
        let settings = guest_network::effective_settings(&mut db, config.guest_network.as_ref())?;
        let matching = settings.filter(|s| pool["prefix"] == s.prefix());
        pool.insert("matched".into(), json!(matching.is_some()));
        if let Some(range) = matching.and_then(|s| s.dhcp_range) {
            let free = config
                .dns
                .as_ref()
                .and_then(|dns| dns.lease_availability(Some(range)).ok().flatten());
            pool.insert(
                "addresses".into(),
                json!(u32::from(range[1]) - u32::from(range[0]) + 1),
            );
            pool.insert("free".into(), json!(free));
        }
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_site_examples_and_physical_identity() {
        let config: Config =
            serde_json::from_str(include_str!("../../../../examples/controller.minimal.json"))
                .unwrap();
        let mut site: Site = serde_json::from_str(include_str!(
            "../../../../examples/internal-network/site.json"
        ))
        .unwrap();
        site.validate(&config).unwrap();
        let id = site.servers[0].id;
        site.servers.push(Machine {
            id,
            name: "infra-01".into(),
            worker: None,
            roles: BTreeSet::from(["edge".into()]),
        });
        assert!(site.validate(&config).is_err());
        site.servers[1].id = Uuid::from_u128(1);
        site.validate(&config).unwrap();
        site.servers[1].roles.insert("compute".into());
        assert!(site.validate(&config).is_err());
        site.servers[1].worker = site.servers[0].worker.clone();
        assert!(site.validate(&config).is_err());
    }
}
