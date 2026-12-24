use anyhow::{Context, Result, ensure};
use postgres::{Client, Config, NoTls, config::Host};
use std::{env, time::Duration};
use uuid::Uuid;

pub(crate) fn connect() -> Result<Client> {
    let settings =
        env::var("VMOTTER_DATABASE_URL").context("set VMOTTER_DATABASE_URL for PostgreSQL jobs")?;
    let mut config = settings.parse::<Config>().map_err(|_| {
        anyhow::anyhow!("VMOTTER_DATABASE_URL is not a valid PostgreSQL connection string")
    })?;
    ensure!(
        !config.get_hosts().is_empty()
            && config.get_hostaddrs().is_empty()
            && config
                .get_hosts()
                .iter()
                .all(|host| matches!(host, Host::Unix(_))),
        "use a local PostgreSQL Unix socket for this release"
    );
    config
        .connect_timeout(Duration::from_secs(5))
        .connect(NoTls)
        .context("connect to the PostgreSQL job store")
}

pub fn initialize() -> Result<()> {
    let mut client = connect()?;
    let mut transaction = client.transaction()?;
    transaction.query_one("SELECT pg_advisory_xact_lock(197011, 1)", &[])?;
    transaction.batch_execute(include_str!("../migrations/schema_before_dns_backfill.sql"))?;
    backfill_dns_labels(&mut transaction)?;
    transaction.batch_execute(include_str!("../migrations/schema_after_dns_backfill.sql"))?;
    transaction.batch_execute(include_str!("../migrations/041_patch_notes.sql"))?;
    transaction.batch_execute(include_str!("../migrations/042_installation_evidence.sql"))?;
    transaction.batch_execute(include_str!("../migrations/043_edge_route_evidence.sql"))?;
    transaction.batch_execute(include_str!("../migrations/044_managed_vm_network.sql"))?;
    transaction.batch_execute(include_str!("../migrations/045_overlay_identity.sql"))?;
    transaction.batch_execute(include_str!("../migrations/046_ssh_tls.sql"))?;
    transaction.batch_execute(include_str!("../migrations/047_project_compute_quota.sql"))?;
    transaction.batch_execute(include_str!("../migrations/048_vks_managed_subnet.sql"))?;
    transaction.batch_execute(include_str!("../migrations/049_edge_withdrawal.sql"))?;
    transaction.batch_execute(include_str!("../migrations/050_gateway_retirement.sql"))?;
    transaction.batch_execute(include_str!("../migrations/051_project_accounts.sql"))?;
    transaction.batch_execute(include_str!("../migrations/052_project_ssh_keys.sql"))?;
    transaction.batch_execute(include_str!("../migrations/053_project_worker_groups.sql"))?;
    transaction.batch_execute(include_str!("../migrations/054_edge_lease_observations.sql"))?;
    transaction.batch_execute(include_str!("../migrations/055_worker_group_retirement.sql"))?;
    transaction.batch_execute(include_str!("../migrations/056_worker_group_cleanup.sql"))?;
    transaction.batch_execute(include_str!("../migrations/057_observation_project_identity.sql"))?;
    transaction.batch_execute(include_str!("../migrations/058_observation_policy.sql"))?;
    transaction.batch_execute(include_str!("../migrations/059_observation_modes.sql"))?;
    transaction.batch_execute(include_str!("../migrations/060_observation_registration.sql"))?;
    transaction.batch_execute(include_str!("../migrations/061_observation_journal.sql"))?;
    transaction.batch_execute(include_str!("../migrations/062_monitor_accounts.sql"))?;
    transaction.batch_execute(include_str!("../migrations/063_observation_logs.sql"))?;
    transaction.batch_execute(include_str!("../migrations/064_observation_balancer_modes.sql"))?;
    transaction.batch_execute(include_str!("../migrations/065_observation_transition_history.sql"))?;
    transaction.batch_execute(include_str!("../migrations/066_observation_service_roles.sql"))?;
    transaction.batch_execute(include_str!("../migrations/067_observation_direct_traffic.sql"))?;
    transaction.batch_execute(include_str!("../migrations/073_installation_metric_journal.sql"))?;
    transaction.batch_execute(include_str!("../migrations/068_observation_audit_fields.sql"))?;
    transaction.batch_execute(include_str!("../migrations/069_observation_traffic_routes.sql"))?;
    transaction.batch_execute(include_str!("../migrations/070_initial_guest_login.sql"))?;
    transaction.batch_execute(include_str!("../migrations/071_instance_worker_name.sql"))?;
    transaction.batch_execute(include_str!("../migrations/072_observation_fleet_events.sql"))?;
    transaction.commit()?;
    Ok(())
}

fn backfill_dns_labels(transaction: &mut postgres::Transaction<'_>) -> Result<()> {
    for row in transaction.query(
        "SELECT id, name, endpoint_label, public_hostname, public_http_port
         FROM vmotter.jobs WHERE private_dns_label IS NULL OR public_dns_label IS NULL",
        &[],
    )? {
        let id: Uuid = row.get("id");
        let old_label: &str = row.get("endpoint_label");
        let name: &str = row.get("name");
        let old_public: Option<&str> = row.get("public_hostname");
        let public_http_port: Option<i32> = row.get("public_http_port");
        let (private, public) = crate::dns::new_labels();
        let public_hostname = old_public.map(|old| {
            if public_http_port.is_none() {
                let zone = old
                    .strip_prefix(&format!("{old_label}.public."))
                    .or_else(|| old.strip_prefix(&format!("vm-{name}.")));
                if let Some(zone) = zone {
                    return crate::dns::public_name(&public, None, zone);
                }
            }
            old.to_owned()
        });
        transaction.execute(
            "UPDATE vmotter.jobs SET private_dns_label = $2, public_dns_label = $3,
             public_hostname = $4 WHERE id = $1",
            &[&id, &private, &public, &public_hostname],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn consolidated_schema_upgrades_existing_dns_labels() -> Result<()> {
        let mut client = connect()?;
        client.batch_execute(include_str!("../migrations/schema_before_dns_backfill.sql"))?;
        let id = Uuid::new_v4();
        client.execute(
            "INSERT INTO vmotter.jobs (id, request_id, host, name, image, public_hostname)
             VALUES ($1, $2, 'node-1', 'legacy', 'ubuntu', 'vm-legacy.example.net')",
            &[&id, &Uuid::new_v4()],
        )?;
        initialize()?;
        let query = "SELECT name, host, private_dns_label, public_dns_label, public_hostname
                     FROM vmotter.jobs WHERE id = $1";
        let row = client.query_one(query, &[&id])?;
        let private: String = row.get("private_dns_label");
        let public: String = row.get("public_dns_label");
        let hostname: String = row.get("public_hostname");
        assert_eq!(row.get::<_, String>("name"), "legacy");
        assert_eq!(row.get::<_, String>("host"), "node-1");
        assert_ne!(private, public);
        assert_eq!(hostname, format!("{public}.public.example.net"));

        initialize()?;
        let row = client.query_one(query, &[&id])?;
        assert_eq!(row.get::<_, String>("private_dns_label"), private);
        assert_eq!(row.get::<_, String>("public_dns_label"), public);
        assert_eq!(row.get::<_, String>("public_hostname"), hostname);
        Ok(())
    }
}

#[cfg(test)]
mod observation_tests {
    use super::*;

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn observation_project_identity_survives_restart_and_changes_on_recreation() -> Result<()> {
        initialize()?;
        let mut client = connect()?;
        let original: Uuid = client
            .query_one(
                "INSERT INTO vmotter.projects (id, owner) VALUES ('observation-test', 'test')
             RETURNING observation_id",
                &[],
            )?
            .get(0);
        initialize()?;
        let unchanged: Uuid = client
            .query_one(
                "UPDATE vmotter.projects SET owner = 'second' WHERE id = 'observation-test'
             RETURNING observation_id",
                &[],
            )?
            .get(0);
        assert_eq!(original, unchanged);
        let invalid = client.execute(
            "UPDATE vmotter.projects SET observation_id = gen_random_uuid() WHERE id = 'observation-test'", &[],
        ).unwrap_err();
        assert_eq!(
            invalid.code(),
            Some(&postgres::error::SqlState::CHECK_VIOLATION)
        );
        client.execute(
            "DELETE FROM vmotter.projects WHERE id = 'observation-test'",
            &[],
        )?;
        let recreated: Uuid = client
            .query_one(
                "INSERT INTO vmotter.projects (id, owner) VALUES ('observation-test', 'test')
             RETURNING observation_id",
                &[],
            )?
            .get(0);
        assert_ne!(original, recreated);
        Ok(())
    }
}
