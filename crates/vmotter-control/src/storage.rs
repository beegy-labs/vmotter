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
    transaction.batch_execute(include_str!("../migrations/001_jobs.sql"))?;
    transaction.batch_execute(include_str!("../migrations/002_job_result.sql"))?;
    transaction.batch_execute(include_str!("../migrations/003_job_placement.sql"))?;
    transaction.batch_execute(include_str!("../migrations/004_edge_policy.sql"))?;
    transaction.batch_execute(include_str!("../migrations/005_instance_deletion.sql"))?;
    transaction.batch_execute(include_str!("../migrations/006_worker_cpu_allocation.sql"))?;
    transaction.batch_execute(include_str!("../migrations/007_instance_domains.sql"))?;
    transaction.batch_execute(include_str!("../migrations/008_admin_password.sql"))?;
    transaction.batch_execute(include_str!("../migrations/009_admin_sessions.sql"))?;
    transaction.batch_execute(include_str!(
        "../migrations/010_instance_endpoint_labels.sql"
    ))?;
    transaction.batch_execute(include_str!("../migrations/011_separate_dns_labels.sql"))?;
    backfill_dns_labels(&mut transaction)?;
    transaction.batch_execute(include_str!("../migrations/012_cloudflare_dns.sql"))?;
    transaction.batch_execute(include_str!("../migrations/013_dns_regions.sql"))?;
    transaction.batch_execute(include_str!("../migrations/014_device_ssh_keys.sql"))?;
    transaction.batch_execute(include_str!("../migrations/015_instance_templates.sql"))?;
    transaction.batch_execute(include_str!("../migrations/016_worker_releases.sql"))?;
    transaction.batch_execute(include_str!("../migrations/017_worker_group.sql"))?;
    transaction.batch_execute(include_str!("../migrations/018_worker_group_template.sql"))?;
    transaction.batch_execute(include_str!("../migrations/019_worker_membership.sql"))?;
    transaction.batch_execute(include_str!("../migrations/020_worker_rollout.sql"))?;
    transaction.batch_execute(include_str!("../migrations/021_worker_retirement.sql"))?;
    transaction.batch_execute(include_str!("../migrations/022_worker_handoffs.sql"))?;
    transaction.batch_execute(include_str!("../migrations/023_disk_sizes.sql"))?;
    transaction.batch_execute(include_str!("../migrations/024_named_groups.sql"))?;
    transaction.batch_execute(include_str!("../migrations/025_projects.sql"))?;
    transaction.batch_execute(include_str!("../migrations/026_load_balancer_samples.sql"))?;
    transaction.batch_execute(include_str!("../migrations/027_monitoring.sql"))?;
    transaction.batch_execute(include_str!("../migrations/028_internal_only.sql"))?;
    transaction.batch_execute(include_str!("../migrations/029_guest_network.sql"))?;
    transaction.batch_execute(include_str!("../migrations/030_internal_network.sql"))?;
    transaction.batch_execute(include_str!("../migrations/031_network_ports.sql"))?;
    transaction.batch_execute(include_str!("../migrations/032_monitoring_logs.sql"))?;
    transaction.batch_execute(include_str!("../migrations/033_fleet_registry.sql"))?;
    transaction.batch_execute(include_str!("../migrations/034_viewer_sessions.sql"))?;
    transaction.batch_execute(include_str!("../migrations/035_port_evidence.sql"))?;
    transaction.batch_execute(include_str!("../migrations/036_observation_snapshots.sql"))?;
    transaction.batch_execute(include_str!("../migrations/037_dns_sync.sql"))?;
    transaction.batch_execute(include_str!("../migrations/038_job_execution.sql"))?;
    transaction.batch_execute(include_str!("../migrations/039_explicit_log_policy.sql"))?;
    transaction.batch_execute(include_str!("../migrations/040_site_inventory.sql"))?;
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
