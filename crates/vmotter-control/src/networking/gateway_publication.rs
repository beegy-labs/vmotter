use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    net::{Ipv4Addr, SocketAddrV4},
};
use uuid::Uuid;
use vmotter_edge::{GatewayDrain, HttpLoadBalancer};

const REPORT_WINDOW_SECONDS: u64 = 60;

pub(crate) struct Confirmation {
    complete_until: u64,
    hosts: BTreeMap<String, AppliedRoute>,
}

#[derive(Deserialize, Serialize)]
struct AppliedRoute {
    #[serde(default)]
    direct_https: bool,
    until: u64,
    targets: Vec<SocketAddrV4>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EdgeStatus {
    Unconfirmed,
    Expired,
    TargetsChanged,
    Applied,
}

pub(crate) fn drains(generation: i64) -> Result<Vec<GatewayDrain>> {
    let limit = i64::try_from(vmotter_edge::MAX_WITHDRAWALS)?;
    crate::storage::connect()?.query(
        "SELECT p.id, p.subnet_id, host(p.address)
         FROM vmotter.jobs j JOIN vmotter.network_ports p ON p.id=j.network_port_id
         WHERE (j.worker_release_id IS NOT NULL OR j.managed_vks_worker_id IS NOT NULL OR EXISTS (
             SELECT 1 FROM vmotter.vks_internal_master_vms vm WHERE vm.job_id=j.id AND vm.retired_at IS NULL))
           AND j.deletion_state IN ('queued','running','failed')
           AND coalesce(j.deletion_edge_generation, 0) <= $1
           AND p.withdrawn_at IS NULL AND p.released_at IS NULL
         ORDER BY j.created_at, j.id LIMIT $2",
        &[&generation, &limit],
    )?.into_iter().map(|row| {
        Ok(GatewayDrain {
            port: row.get(0),
            subnet: row.get(1),
            address: row.get::<_, String>(2).parse()?,
        })
    }).collect()
}

pub(crate) fn offer(
    generation: i64,
    observed_at: u64,
    routes: &[HttpLoadBalancer],
    draining_ports: &[Uuid],
    direct_https: bool,
) -> Result<Uuid> {
    let token = Uuid::new_v4();
    let complete_until = observed_at.saturating_add(REPORT_WINDOW_SECONDS);
    let hosts: BTreeMap<_, _> = routes
        .iter()
        .filter_map(|route| {
            // An installed 503 route keeps its hostname while its backend recovers.
            let until = if route.targets.is_empty() {
                complete_until
            } else {
                route.validity.as_ref()?.until
            };
            Some((
                &route.hostname,
                AppliedRoute {
                    direct_https: direct_https && route.public,
                    until,
                    targets: route.targets.clone(),
                },
            ))
        })
        .collect();
    let mut db = crate::storage::connect()?;
    let mut tx = db.transaction()?;
    tx.query_one("SELECT pg_advisory_xact_lock(197011, 29)", &[])?;
    tx.execute(
        "DELETE FROM vmotter.gateway_offers
         WHERE expires_at <= clock_timestamp() OR revision IN (
             SELECT revision FROM vmotter.gateway_offers ORDER BY revision DESC OFFSET 63
         )",
        &[],
    )?;
    tx.execute(
        "INSERT INTO vmotter.gateway_offers (token, generation, expires_at, complete_until, routes, draining_ports)
         VALUES ($1, $2, clock_timestamp() + make_interval(secs => $3),
                 $4, $5, $6)",
        &[
            &token,
            &generation,
            &(REPORT_WINDOW_SECONDS as f64),
            &i64::try_from(complete_until)?,
            &serde_json::to_value(hosts)?,
            &draining_ports,
        ],
    )?;
    tx.commit()?;
    Ok(token)
}

pub(crate) fn acknowledge(
    tx: &mut postgres::Transaction<'_>,
    token: Uuid,
    generation: i64,
    applied: bool,
    drained_ports: &[Uuid],
) -> Result<()> {
    tx.execute(
        "WITH consumed AS (
             DELETE FROM vmotter.gateway_offers WHERE token = $1
             RETURNING revision, generation, expires_at, complete_until, routes, draining_ports
         )
         INSERT INTO vmotter.gateway_applied (revision, generation, complete_until, routes, drained_ports)
         SELECT revision, generation, complete_until, routes,
             ARRAY(SELECT port FROM unnest(draining_ports) AS port WHERE port=ANY($4::uuid[]))
         FROM consumed
         WHERE generation = $2 AND expires_at > clock_timestamp() AND $3
         ON CONFLICT (id) DO UPDATE SET revision = excluded.revision,
             generation = excluded.generation, complete_until = excluded.complete_until,
             routes = excluded.routes, drained_ports = excluded.drained_ports
         WHERE vmotter.gateway_applied.revision < excluded.revision",
        &[&token, &generation, &applied, &drained_ports],
    )?;
    Ok(())
}

pub(crate) fn current(db: &mut impl postgres::GenericClient, generation: i64) -> Result<Option<Confirmation>> {
    db.query_opt(
        "SELECT routes, complete_until FROM vmotter.gateway_applied WHERE id AND generation = $1",
        &[&generation],
    )?
    .map(|row| {
        Ok(Confirmation {
            hosts: serde_json::from_value(row.get(0))?,
            complete_until: u64::try_from(row.get::<_, i64>(1))?,
        })
    })
    .transpose()
}

impl Confirmation {
    pub(crate) fn ensure_worker_unused(&self, address: Ipv4Addr, now: u64) -> Result<()> {
        anyhow::ensure!(now < self.complete_until, "Waiting for a fresh Edge Gateway report");
        anyhow::ensure!(
            !self.hosts.values().any(|route| route.targets.iter().any(|target| *target.ip() == address)),
            "Remove the worker from active Gateway routes before retrying."
        );
        Ok(())
    }

    pub(crate) fn replacement_hosts(
        &self,
        previous: Ipv4Addr,
        replacement: Ipv4Addr,
        dedicated_host: Option<&str>,
        now: u64,
    ) -> Result<Vec<String>> {
        anyhow::ensure!(now < self.complete_until, "Waiting for a fresh Edge Gateway report");
        let mut hosts = Vec::new();
        for (name, route) in &self.hosts {
            if dedicated_host != Some(name)
                && !route.targets.iter().any(|target| *target.ip() == previous)
            {
                continue;
            }
            anyhow::ensure!(
                now < route.until && route.targets.iter().any(|target| *target.ip() == replacement),
                "Waiting for Edge to route {name} to the replacement worker"
            );
            hosts.push(name.clone());
        }
        Ok(hosts)
    }

    pub(crate) fn ready_hosts(&self, now: u64) -> BTreeSet<String> {
        if now >= self.complete_until {
            return BTreeSet::new();
        }
        self.hosts.iter().filter(|(_, route)| now < route.until && !route.targets.is_empty())
            .map(|(hostname, _)| hostname.clone()).collect()
    }
}

pub(crate) fn edge_status(
    confirmation: Option<&Confirmation>,
    host: &str,
    targets: &[SocketAddrV4],
    now: u64,
) -> EdgeStatus {
    let Some((snapshot, route)) =
        confirmation.and_then(|item| item.hosts.get(host).map(|route| (item, route)))
    else {
        return EdgeStatus::Unconfirmed;
    };
    if now >= snapshot.complete_until || now >= route.until {
        EdgeStatus::Expired
    } else if route.targets != targets {
        EdgeStatus::TargetsChanged
    } else {
        EdgeStatus::Applied
    }
}

pub(crate) fn confirmed(
    db: &mut postgres::Client,
    generation: i64,
    require_direct_https: bool,
) -> Result<Option<BTreeSet<String>>> {
    let now = crate::clock::epoch_seconds()?;
    Ok(current(db, generation)?.and_then(|snapshot| {
        (now < snapshot.complete_until
            && snapshot.hosts.values().all(|route| {
                now < route.until && (!require_direct_https || route.direct_https)
            }))
        .then(|| snapshot.hosts.into_keys().collect())
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_readiness_against_the_confirmed_route_and_its_expiry() {
        let host = "web.example.net";
        let snapshot = Confirmation {
            complete_until: 130,
            hosts: BTreeMap::from([(
                host.to_owned(),
                AppliedRoute {
                    direct_https: false,
                    until: 115,
                    targets: vec![],
                },
            )]),
        };
        assert!(matches!(
            edge_status(None, host, &[], 100),
            EdgeStatus::Unconfirmed
        ));
        assert!(matches!(
            edge_status(Some(&snapshot), host, &[], 100),
            EdgeStatus::Applied
        ));
        assert!(matches!(
            edge_status(
                Some(&snapshot),
                host,
                &["192.0.2.10:8080".parse().unwrap()],
                100
            ),
            EdgeStatus::TargetsChanged
        ));
        assert!(matches!(
            edge_status(Some(&snapshot), host, &[], 115),
            EdgeStatus::Expired
        ));
    }

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn confirms_across_connections_and_rejects_stale_callbacks() -> Result<()> {
        crate::storage::initialize()?;
        let mut writer = crate::storage::connect()?;
        let mut reader = crate::storage::connect()?;
        let now = crate::clock::epoch_seconds()?;
        let generation = 4;
        let host = "web.example.net";
        let routes = [HttpLoadBalancer {
            hostname: host.to_owned(),
            targets: Vec::new(),
            validity: None,
            resource_id: None,
            public: true,
            private_hostname: None,
        }];
        let older = offer(generation, now, &routes, &[], false)?;
        let newer = offer(generation, now, &[], &[], false)?;
        let rejected = offer(generation, now, &routes, &[], false)?;
        let expired = offer(generation, now, &routes, &[], false)?;
        writer.execute(
            "UPDATE vmotter.gateway_offers SET expires_at = clock_timestamp() WHERE token = $1",
            &[&expired],
        )?;
        let mut transaction = writer.transaction()?;
        acknowledge(&mut transaction, Uuid::new_v4(), generation, true, &[])?;
        acknowledge(&mut transaction, newer, generation, true, &[])?;
        transaction.commit()?;
        assert_eq!(confirmed(&mut reader, generation, false)?, Some(BTreeSet::new()));

        let mut transaction = writer.transaction()?;
        acknowledge(&mut transaction, older, generation, true, &[])?;
        acknowledge(&mut transaction, rejected, generation, false, &[])?;
        acknowledge(&mut transaction, expired, generation, true, &[])?;
        transaction.commit()?;
        assert_eq!(confirmed(&mut reader, generation, false)?, Some(BTreeSet::new()));
        assert_eq!(confirmed(&mut reader, generation + 1, false)?, None);

        let live = offer(generation, now, &routes, &[], false)?;
        let mut transaction = writer.transaction()?;
        acknowledge(&mut transaction, live, generation, true, &[])?;
        transaction.commit()?;
        assert_eq!(
            confirmed(&mut reader, generation, false)?,
            Some(BTreeSet::from([host.to_owned()]))
        );
        assert_eq!(confirmed(&mut reader, generation, true)?, None);
        let https = offer(generation, now, &routes, &[], true)?;
        let mut transaction = writer.transaction()?;
        acknowledge(&mut transaction, https, generation, false, &[])?;
        transaction.commit()?;
        assert_eq!(confirmed(&mut reader, generation, true)?, None);
        let https = offer(generation, now, &routes, &[], true)?;
        let mut transaction = writer.transaction()?;
        acknowledge(&mut transaction, https, generation, true, &[])?;
        transaction.commit()?;
        assert_eq!(
            confirmed(&mut reader, generation, true)?,
            Some(BTreeSet::from([host.to_owned()]))
        );
        Ok(())
    }
}
