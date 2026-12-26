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
    initialize_legacy_schema(&mut transaction)?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/074_vks_cluster_ledger.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/075_vks_quota.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/076_vks_control_plane_supply.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/077_vks_operation_execution.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/078_vks_worker_reservations.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/079_vks_worker_vm_jobs.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/080_vks_worker_join.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/081_vks_api_routes.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/082_vks_api_credentials.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/083_vks_retirement.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/084_vks_worker_drain.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/085_vks_api_drain.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/086_vks_retire_credentials.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/087_vks_retirement_backup.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/088_vks_cluster_worker_reclamation.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/089_vks_master_quarantine.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/090_vks_master_replacement.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/091_vks_worker_retirement_observation.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/092_vks_web_hostname.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/093_vks_web_targets.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/094_vks_never_joined_worker.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/095_vks_vacant_failure.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/096_vks_internal_master_vm.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/097_vks_preflight_retry.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/098_vks_legacy_retirement_scheduler.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/099_vks_node_observations.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/100_vks_credential_reconciliation.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/101_vks_control_plane_patches.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/102_managed_vks_worker_rollouts.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/103_vks_minor_upgrades.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/104_dedicated_compute_hosts.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/105_dedicated_compute_preflight.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/106_dedicated_compute_api_preflight.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/107_vks_control_plane_zone_quota.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/108_vks_web_alias_requests.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/109_vks_web_alias_dns.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/110_vks_web_alias_targets.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/111_personal_accounts.sql")))?;










    transaction.commit()?;
    Ok(())
}

fn initialize_legacy_schema(transaction: &mut postgres::Transaction<'_>) -> Result<()> {
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/schema_before_dns_backfill.sql")))?;
    backfill_dns_labels(transaction)?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/schema_after_dns_backfill.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/041_patch_notes.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/042_installation_evidence.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/043_edge_route_evidence.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/044_managed_vm_network.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/045_overlay_identity.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/046_ssh_tls.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/047_project_compute_quota.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/048_vks_managed_subnet.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/049_edge_withdrawal.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/050_gateway_retirement.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/051_project_accounts.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/052_project_ssh_keys.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/053_project_worker_groups.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/054_edge_lease_observations.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/055_worker_group_retirement.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/056_worker_group_cleanup.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/057_observation_project_identity.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/058_observation_policy.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/059_observation_modes.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/060_observation_registration.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/061_observation_journal.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/062_monitor_accounts.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/063_observation_logs.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/064_observation_balancer_modes.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/065_observation_transition_history.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/066_observation_service_roles.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/067_observation_direct_traffic.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/073_installation_metric_journal.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/068_observation_audit_fields.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/069_observation_traffic_routes.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/070_initial_guest_login.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/071_instance_worker_name.sql")))?;
    transaction.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/072_observation_fleet_events.sql")))?;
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
    fn vks_ledger_upgrades_shared_workers_without_adopting_ambiguous_jobs() -> Result<()> {
        let mut db = connect()?;
        let mut before = db.transaction()?;
        initialize_legacy_schema(&mut before)?;
        before.batch_execute(
            "INSERT INTO vmotter.projects(id,owner) VALUES ('alice','alice'),('bob','bob');
             INSERT INTO vmotter.worker_releases(id,spec) VALUES ('test','{}');
             INSERT INTO vmotter.worker_group(id,release_id,project_id,desired_count,display_name)
             VALUES ('a','test','alice',1,'web'),('b','test','bob',0,'web');
             INSERT INTO vmotter.worker_rollouts(id,target_release,releases,group_id)
             VALUES (gen_random_uuid(),'test',ARRAY['test'],'a');
             INSERT INTO vmotter.jobs(id,request_id,host,name,image,project_id,worker_group_id,private_dns_label,public_dns_label)
             SELECT gen_random_uuid(),gen_random_uuid(),'worker',n,'test',p,g,n,n
             FROM (VALUES ('correct','alice','a'),('mismatch','bob','a'),('vm','bob',NULL)) AS x(n,p,g);",
        )?;
        let group_id: Uuid = before
            .query_one(
                "SELECT resource_id FROM vmotter.worker_group WHERE id='a'",
                &[],
            )?
            .get(0);
        before.commit()?;
        initialize()?;
        initialize()?;

        let shared = db.query_one(
            "SELECT id,project_id,owner_user_id FROM vmotter.vks_clusters WHERE kind='shared_legacy'", &[],
        )?;
        let shared_id: Uuid = shared.get(0);
        assert!(shared.get::<_, Option<String>>(1).is_none());
        assert!(shared.get::<_, Option<Uuid>>(2).is_none());
        let group = db.query_one(
            "SELECT resource_id,cluster_id FROM vmotter.worker_group WHERE id='a'",
            &[],
        )?;
        assert_eq!(group.get::<_, Uuid>(0), group_id);
        assert_eq!(group.get::<_, Uuid>(1), shared_id);
        assert_eq!(
            db.query_one(
                "SELECT cluster_id FROM vmotter.worker_rollouts WHERE group_id='a'",
                &[]
            )?
            .get::<_, Uuid>(0),
            shared_id
        );
        let assignments: std::collections::BTreeMap<String, Option<Uuid>> = db
            .query("SELECT name,vks_cluster_id FROM vmotter.jobs", &[])?
            .into_iter()
            .map(|row| (row.get(0), row.get(1)))
            .collect();
        assert_eq!(assignments["correct"], Some(shared_id));
        assert_eq!(assignments["mismatch"], None);
        assert_eq!(assignments["vm"], None);

        let new_job = db.query_one(
            "INSERT INTO vmotter.jobs(id,request_id,host,name,image,project_id,worker_group_id,private_dns_label,public_dns_label)
             VALUES (gen_random_uuid(),gen_random_uuid(),'worker','new','test','bob','b','new','new')
             RETURNING vks_cluster_id", &[],
        )?;
        assert_eq!(new_job.get::<_, Uuid>(0), shared_id);

        let observed: Uuid = db
            .query_one(
                "INSERT INTO vmotter.vks_clusters(kind,name,desired_state)
             VALUES ('observe_only','external','present') RETURNING id",
                &[],
            )?
            .get(0);
        let err = db
            .execute(
                "UPDATE vmotter.vks_clusters SET id=gen_random_uuid() WHERE id=$1",
                &[&observed],
            )
            .unwrap_err();
        assert_eq!(
            err.code(),
            Some(&postgres::error::SqlState::CHECK_VIOLATION)
        );
        let err = db
            .execute(
                "UPDATE vmotter.worker_group SET cluster_id=$1 WHERE id='a'",
                &[&observed],
            )
            .unwrap_err();
        assert_eq!(
            err.code(),
            Some(&postgres::error::SqlState::CHECK_VIOLATION)
        );
        let err = db
            .execute(
                "UPDATE vmotter.worker_rollouts SET cluster_id=$1 WHERE group_id='a'",
                &[&observed],
            )
            .unwrap_err();
        assert_eq!(
            err.code(),
            Some(&postgres::error::SqlState::CHECK_VIOLATION)
        );
        Ok(())
    }

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn consolidated_schema_upgrades_existing_dns_labels() -> Result<()> {
        let mut client = connect()?;
        client.batch_execute(include_str!(concat!(env!("OUT_DIR"), "/schema_before_dns_backfill.sql")))?;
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
