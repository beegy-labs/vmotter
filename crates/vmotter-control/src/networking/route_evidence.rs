use anyhow::Result;
use postgres::Client;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, net::Ipv4Addr};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub(crate) struct Target {
    pub kind: String,
    pub listener: String,
    pub vm: Uuid,
    pub port: u16,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct ResolvedTarget {
    pub route: Target,
    pub address: Ipv4Addr,
}

pub(crate) struct Confirmation {
    pub observed_at: u64,
    generation: i64,
    applied: bool,
    targets: HashMap<Target, Ipv4Addr>,
}

pub(crate) fn active_addresses(
    config: Option<&crate::dns::DnsConfig>,
) -> Option<HashMap<Uuid, Ipv4Addr>> {
    Some(
        config?
            .active_leases()
            .ok()?
            .into_iter()
            .map(|(id, lease)| (id, lease.address))
            .collect(),
    )
}

pub(crate) fn offer(generation: i64, targets: &[ResolvedTarget]) -> Result<Option<Uuid>> {
    let token = Uuid::new_v4();
    let mut db = crate::storage::connect()?;
    let mut tx = db.transaction()?;
    tx.query_one("SELECT pg_advisory_xact_lock(197011, 43)", &[])?;
    tx.execute(
        "DELETE FROM vmotter.edge_route_offers
         WHERE issued_at < clock_timestamp() - interval '90 seconds' OR revision IN (
             SELECT revision FROM vmotter.edge_route_offers ORDER BY revision DESC OFFSET 63
         )",
        &[],
    )?;
    let inserted = tx.execute(
        "INSERT INTO vmotter.edge_route_offers (token, generation, targets)
         SELECT $1, generation, $3 FROM vmotter.edge_policy
         WHERE id AND generation = $2 FOR SHARE",
        &[&token, &generation, &serde_json::to_value(targets)?],
    )?;
    tx.commit()?;
    Ok((inserted == 1).then_some(token))
}

pub(crate) fn acknowledge(
    db: &mut Client,
    token: Uuid,
    generation: i64,
    applied: bool,
) -> Result<()> {
    db.execute(
        "WITH consumed AS (
             DELETE FROM vmotter.edge_route_offers WHERE token = $1
             RETURNING revision, generation, issued_at, targets
         )
         INSERT INTO vmotter.edge_route_confirmation (revision, generation, issued_at, applied, targets)
         SELECT revision, generation, issued_at, $3, targets FROM consumed
         WHERE generation = $2 AND issued_at >= clock_timestamp() - interval '90 seconds'
         ON CONFLICT (id) DO UPDATE SET revision = excluded.revision,
             generation = excluded.generation, issued_at = excluded.issued_at,
             applied = excluded.applied, targets = excluded.targets
         WHERE vmotter.edge_route_confirmation.revision < excluded.revision",
        &[&token, &generation, &applied],
    )?;
    Ok(())
}

pub(crate) fn latest(db: &mut Client) -> Result<Option<Confirmation>> {
    db.query_opt(
        "SELECT confirmation.generation, extract(epoch from confirmation.issued_at)::bigint,
                confirmation.applied, confirmation.targets
         FROM vmotter.edge_route_confirmation confirmation
         CROSS JOIN vmotter.edge_policy edge
         WHERE confirmation.id AND edge.id
           AND (edge.status IS NULL OR (edge.status ? 'route_offer'
                AND edge.reported_at >= clock_timestamp() - interval '90 seconds'))
           AND confirmation.issued_at >= clock_timestamp() - interval '90 seconds'",
        &[],
    )?
    .map(|row| {
        let targets: Vec<ResolvedTarget> = serde_json::from_value(row.get(3))?;
        Ok(Confirmation {
            generation: row.get(0),
            observed_at: u64::try_from(row.get::<_, i64>(1))?,
            applied: row.get(2),
            targets: targets
                .into_iter()
                .map(|target| (target.route, target.address))
                .collect(),
        })
    })
    .transpose()
}

pub(crate) fn state(
    target: &Target,
    addresses: Option<&HashMap<Uuid, Ipv4Addr>>,
    generation: i64,
    report: Option<&Confirmation>,
) -> &'static str {
    let Some(addresses) = addresses else {
        return "unconfirmed";
    };
    state_for_address(target, addresses.get(&target.vm).copied(), generation, report)
}

pub(crate) fn state_for_address(
    target: &Target,
    address: Option<Ipv4Addr>,
    generation: i64,
    report: Option<&Confirmation>,
) -> &'static str {
    let Some(address) = address else {
        return "waiting_for_address";
    };
    let Some(report) = report else {
        return "unconfirmed";
    };
    if report.generation != generation || report.targets.get(target) != Some(&address) {
        return "waiting_for_application";
    }
    if report.applied { "applied" } else { "failed" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_lease_changed_address_and_reused_ip_cannot_inherit_application() {
        let ip = Ipv4Addr::new(172, 30, 1, 10);
        let other = Ipv4Addr::new(172, 30, 1, 11);
        let a = Target {
            kind: "tcp".into(),
            listener: "edge-a".into(),
            vm: Uuid::new_v4(),
            port: 22,
        };
        let b = Target {
            vm: Uuid::new_v4(),
            ..a.clone()
        };
        let second_port = Target {
            port: 2222,
            ..a.clone()
        };
        let mut leases = HashMap::from([(a.vm, ip)]);
        let mut report = Confirmation {
            observed_at: 1,
            generation: 4,
            applied: true,
            targets: HashMap::from([(a.clone(), ip)]),
        };
        assert_eq!(state(&a, Some(&leases), 4, Some(&report)), "applied");
        assert_eq!(
            state(&b, Some(&leases), 4, Some(&report)),
            "waiting_for_address"
        );
        assert_eq!(state(&a, None, 4, Some(&report)), "unconfirmed");
        assert_eq!(
            state(&a, Some(&leases), 5, Some(&report)),
            "waiting_for_application"
        );
        assert_eq!(
            state(&second_port, Some(&leases), 4, Some(&report)),
            "waiting_for_application"
        );
        leases.insert(a.vm, other);
        leases.insert(b.vm, ip);
        assert_eq!(
            state(&a, Some(&leases), 4, Some(&report)),
            "waiting_for_application"
        );
        assert_eq!(
            state(&b, Some(&leases), 4, Some(&report)),
            "waiting_for_application"
        );
        leases.insert(a.vm, ip);
        report.applied = false;
        assert_eq!(state(&a, Some(&leases), 4, Some(&report)), "failed");
    }

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn delayed_and_duplicate_reports_cannot_replace_newer_evidence() -> Result<()> {
        crate::storage::initialize()?;
        assert!(offer(1, &[])?.is_none());
        let old = offer(0, &[])?.expect("current generation");
        let new = offer(0, &[])?.expect("current generation");
        let mut db = crate::storage::connect()?;
        db.execute(
            "UPDATE vmotter.edge_policy SET status = '{\"route_offer\":true}', reported_at = now()",
            &[],
        )?;
        acknowledge(&mut db, new, 0, false)?;
        acknowledge(&mut db, old, 0, true)?;
        acknowledge(&mut db, new, 0, true)?;
        assert!(!latest(&mut db)?.unwrap().applied);
        db.execute("UPDATE vmotter.edge_policy SET status = '{}'", &[])?;
        assert!(latest(&mut db)?.is_none());
        Ok(())
    }
}
