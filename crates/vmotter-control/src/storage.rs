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
    let (before_dns, after_dns) = schema_parts()?;
    transaction.batch_execute(before_dns)?;
    backfill_dns_labels(&mut transaction)?;
    transaction.batch_execute(after_dns)?;
    transaction.commit()?;
    Ok(())
}

const SCHEMA: &str = include_str!(concat!(env!("OUT_DIR"), "/schema.sql"));

fn schema_parts() -> Result<(&'static str, &'static str)> {
    SCHEMA
        .split_once("-- vmotter-backfill: dns-labels\n")
        .context("missing DNS backfill boundary in PostgreSQL schema")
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
        let (legacy, _) = SCHEMA
            .split_once("-- vmotter-upgrade: vks-ledger\n")
            .context("missing legacy schema boundary")?;
        before.batch_execute(legacy)?;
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
        client.batch_execute(schema_parts()?.0)?;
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
