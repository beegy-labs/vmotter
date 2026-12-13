use anyhow::{Context, Result, ensure};
use postgres::{Client, Config, NoTls, Row, config::Host};
use serde::Serialize;
use std::{collections::BTreeMap, env, net::IpAddr, time::Duration};
use uuid::Uuid;
use vmotter_worker::VmSize;

pub(crate) const UNASSIGNED_WORKER: &str = "auto";
const JOB_LOCK_SEED: i64 = 45170;

#[derive(Serialize)]
pub struct Job {
    pub(crate) id: Uuid,
    pub(crate) project_id: String,
    request_id: Uuid,
    pub(crate) host: String,
    pub(crate) name: String,
    pub(crate) image: String,
    pub(crate) template_id: Option<Uuid>,
    pub(crate) worker_release_id: Option<String>,
    pub(crate) worker_group_id: Option<String>,
    pub(crate) monitoring_slot: Option<i32>,
    pub(crate) worker_node_uid: Option<String>,
    pub(crate) worker_node_ready: bool,
    worker_node_error: Option<String>,
    pub(crate) status: String,
    pub(crate) automatic: bool,
    pub(crate) lan: bool,
    pub(crate) internal_only: bool,
    pub(crate) dns_alias: Option<String>,
    pub(crate) private_dns_label: String,
    pub(crate) public_dns_label: String,
    pub(crate) dns_region: Option<String>,
    pub(crate) public_hostname: Option<String>,
    pub(crate) public_http_port: Option<i32>,
    pub(crate) deletion_state: Option<String>,
    deletion_error: Option<String>,
    #[serde(flatten)]
    pub(crate) size: VmSize,
    error: Option<String>,
    pub(crate) result: Option<serde_json::Value>,
}

pub(crate) fn vm_size(row: &Row) -> VmSize {
    VmSize {
        vcpus: row.get::<_, i32>("vcpus") as u32,
        memory_mib: row.get::<_, i32>("memory_mib") as u32,
        root_disk_gib: row.get::<_, i32>("root_disk_gib") as u32,
        data_disk_gib: row.get::<_, i32>("data_disk_gib") as u32,
    }
}

impl From<Row> for Job {
    fn from(row: Row) -> Self {
        let dns_alias: Option<String> = row.get("dns_alias");
        let legacy_alias: Option<String> = row.get("launch_dns_alias");
        Self {
            id: row.get("id"),
            project_id: row.get("project_id"),
            request_id: row.get("request_id"),
            host: row.get("host"),
            name: row.get("name"),
            image: row.get("image"),
            template_id: row.get("template_id"),
            worker_release_id: row.get("worker_release_id"),
            worker_group_id: row.get("worker_group_id"),
            monitoring_slot: row.get("monitoring_slot"),
            worker_node_uid: row.get("worker_node_uid"),
            worker_node_ready: row.get("worker_node_ready"),
            worker_node_error: row.get("worker_node_error"),
            status: row.get("status"),
            automatic: row.get("automatic"),
            lan: row.get("lan"),
            internal_only: row.get("internal_only"),
            dns_alias: dns_alias.filter(|alias| Some(alias) != legacy_alias.as_ref()),
            private_dns_label: row.get("private_dns_label"),
            public_dns_label: row.get("public_dns_label"),
            dns_region: row.get("dns_region"),
            public_hostname: row.get("public_hostname"),
            public_http_port: row.get("public_http_port"),
            deletion_state: row.get("deletion_state"),
            deletion_error: row.get("deletion_error"),
            size: vm_size(&row),
            error: row.get("error"),
            result: row.get("result"),
        }
    }
}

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

pub(crate) fn domain_settings() -> Result<(bool, u16)> {
    let row = connect()?.query_one(
        "SELECT cloudflare_enabled, http_port FROM vmotter.domain_settings WHERE id",
        &[],
    )?;
    Ok((row.get(0), row.get::<_, i32>(1) as u16))
}

pub(crate) fn default_dns_region() -> Result<Option<String>> {
    Ok(connect()?
        .query_one(
            "SELECT default_dns_region FROM vmotter.domain_settings WHERE id",
            &[],
        )?
        .get(0))
}

pub(crate) fn save_dns_region(region: &str) -> Result<()> {
    let mut client = connect()?;
    let mut tx = client.transaction()?;
    tx.execute(
        "UPDATE vmotter.domain_settings SET default_dns_region = $1 WHERE id",
        &[&region],
    )?;
    tx.execute(
        "UPDATE vmotter.jobs SET dns_region = $1, public_hostname = CASE
           WHEN public_http_port IS NULL AND public_hostname LIKE public_dns_label || '.public.%'
           THEN public_dns_label || '.' || $1 || substring(public_hostname from length(public_dns_label) + 1)
           ELSE public_hostname END
         WHERE dns_region IS NULL AND deletion_state IS DISTINCT FROM 'deleted'",
        &[&region],
    )?;
    tx.commit()?;
    Ok(())
}

pub(crate) fn regional_ingress() -> Result<BTreeMap<String, IpAddr>> {
    connect()?
        .query(
            "SELECT region, address FROM vmotter.dns_region_ingress",
            &[],
        )?
        .into_iter()
        .map(|row| {
            let address: &str = row.get(1);
            Ok((
                row.get(0),
                address.parse().context("invalid stored region address")?,
            ))
        })
        .collect()
}

pub(crate) fn save_regional_ingress(region: &str, address: Option<IpAddr>) -> Result<()> {
    let mut db = connect()?;
    if let Some(address) = address {
        db.execute(
            "INSERT INTO vmotter.dns_region_ingress (region, address) VALUES ($1, $2)
             ON CONFLICT (region) DO UPDATE SET address = excluded.address",
            &[&region, &address.to_string()],
        )?;
    } else {
        db.execute(
            "DELETE FROM vmotter.dns_region_ingress WHERE region = $1",
            &[&region],
        )?;
    }
    Ok(())
}

pub(crate) fn save_domain_settings(enabled: bool, port: Option<u16>) -> Result<()> {
    connect()?.execute(
        "UPDATE vmotter.domain_settings SET cloudflare_enabled = $1, http_port = COALESCE($2, http_port) WHERE id",
        &[&enabled, &port.map(i32::from)],
    )?;
    Ok(())
}

pub(crate) fn worker_cpu_allocations() -> Result<BTreeMap<String, u16>> {
    Ok(connect()?
        .query(
            "SELECT worker, percent FROM vmotter.worker_cpu_allocation",
            &[],
        )?
        .into_iter()
        .map(|row| (row.get(0), row.get::<_, i16>(1) as u16))
        .collect())
}

pub(crate) fn worker_cpu_allocation(client: &mut Client, worker: &str) -> Result<Option<u16>> {
    Ok(client
        .query_opt(
            "SELECT percent FROM vmotter.worker_cpu_allocation WHERE worker = $1",
            &[&worker],
        )?
        .map(|row| row.get::<_, i16>(0) as u16))
}

pub(crate) fn set_worker_cpu_allocation(worker: &str, percent: u16) -> Result<()> {
    connect()?.execute(
        "INSERT INTO vmotter.worker_cpu_allocation (worker, percent) VALUES ($1, $2)
         ON CONFLICT (worker) DO UPDATE SET percent = EXCLUDED.percent",
        &[&worker, &(percent as i16)],
    )?;
    Ok(())
}

pub fn list() -> Result<Vec<Job>> {
    let rows = connect()?.query(
        "SELECT *
         FROM vmotter.jobs ORDER BY created_at DESC, id DESC LIMIT 50",
        &[],
    )?;
    Ok(rows.into_iter().map(Job::from).collect())
}

pub fn queue_create(request_id: Uuid, host: &str, name: &str, image: &str) -> Result<Job> {
    queue_sized(
        request_id,
        Some(host),
        name,
        image,
        VmSize::default(),
        LaunchOptions::default(),
    )
}

#[derive(Default)]
pub(crate) struct LaunchOptions {
    pub(crate) lan: bool,
    pub(crate) internal_only: bool,
    pub(crate) template_id: Option<Uuid>,
    pub(crate) worker_release_id: Option<String>,
    pub(crate) worker_group_id: Option<String>,
    pub(crate) monitoring_slot: Option<i32>,
    pub(crate) public_zone: Option<String>,
    pub(crate) public_http_port: Option<u16>,
}

pub(crate) fn queue_sized(
    request_id: Uuid,
    worker: Option<&str>,
    name: &str,
    image: &str,
    size: VmSize,
    options: LaunchOptions,
) -> Result<Job> {
    let mut client = connect()?;
    let mut transaction = client.transaction()?;
    let job = queue_sized_in(
        &mut transaction,
        request_id,
        worker,
        name,
        image,
        size,
        options,
    )?;
    transaction.commit()?;
    Ok(job)
}

pub(crate) fn locked_dns_region(tx: &mut postgres::Transaction<'_>) -> Result<Option<String>> {
    Ok(tx
        .query_one(
            "SELECT default_dns_region FROM vmotter.domain_settings WHERE id FOR SHARE",
            &[],
        )?
        .get(0))
}

pub(crate) fn queue_sized_in(
    transaction: &mut postgres::Transaction<'_>,
    request_id: Uuid,
    worker: Option<&str>,
    name: &str,
    image: &str,
    size: VmSize,
    options: LaunchOptions,
) -> Result<Job> {
    size.validate()?;
    let automatic = worker.is_none();
    let host = worker.unwrap_or(UNASSIGNED_WORKER);
    ensure!(
        [host, name, image]
            .iter()
            .all(|value| !value.trim().is_empty()),
        "host, name, and image must be nonempty"
    );
    let id = Uuid::new_v4();
    let (private_dns_label, public_dns_label) = crate::dns::new_labels();
    let region = locked_dns_region(transaction)?;
    let public_hostname = options
        .public_zone
        .as_ref()
        .map(|zone| crate::dns::public_name(&public_dns_label, region.as_deref(), zone));
    let public_http_port = options.public_http_port.map(i32::from);
    let inserted = transaction.execute(
        "INSERT INTO vmotter.jobs (id, request_id, host, name, image, vcpus, memory_mib, automatic, lan,
         private_dns_label, public_dns_label, public_hostname, public_http_port, dns_region, template_id, worker_release_id, root_disk_gib, data_disk_gib, worker_group_id, monitoring_slot, internal_only)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21)
         ON CONFLICT (request_id) DO NOTHING",
        &[
            &id,
            &request_id,
            &host,
            &name,
            &image,
            &(size.vcpus as i32),
            &(size.memory_mib as i32),
            &automatic,
            &options.lan,
            &private_dns_label,
            &public_dns_label,
            &public_hostname,
            &public_http_port,
            &region,
            &options.template_id,
            &options.worker_release_id,
            &(size.root_disk_gib as i32),
            &(size.data_disk_gib as i32),
            &options.worker_group_id,
            &options.monitoring_slot,
            &options.internal_only,
        ],
    )?;
    if inserted != 0
        && let Some(hostname) = &public_hostname
    {
        crate::edge::reserve_hostname(
            transaction,
            hostname,
            request_id,
            public_http_port.is_some(),
        )?;
    }
    let job = Job::from(transaction.query_one(
        "SELECT * FROM vmotter.jobs WHERE request_id = $1",
        &[&request_id],
    )?);
    ensure!(
        job.automatic == automatic
            && (automatic || job.host == host)
            && job.name == name
            && job.image == image
            && job.size == size
            && job.lan == options.lan
            && job.internal_only == options.internal_only
            && job.template_id == options.template_id
            && job.worker_release_id == options.worker_release_id
            && job.worker_group_id == options.worker_group_id
            && job.monitoring_slot == options.monitoring_slot
            && job.public_hostname.is_some() == options.public_zone.is_some()
            && job.public_http_port == public_http_port,
        "request ID already identifies a different create request"
    );
    Ok(job)
}

pub(crate) fn get_by_request(request_id: Uuid) -> Result<Option<Job>> {
    Ok(connect()?
        .query_opt(
            "SELECT * FROM vmotter.jobs WHERE request_id = $1",
            &[&request_id],
        )?
        .map(Job::from))
}

pub(crate) fn get(id: Uuid) -> Result<Option<Job>> {
    Ok(connect()?
        .query_opt("SELECT * FROM vmotter.jobs WHERE id = $1", &[&id])?
        .map(Job::from))
}

fn try_lock_job(client: &mut Client, id: Uuid) -> Result<bool> {
    Ok(client
        .query_one(
            "SELECT pg_try_advisory_lock(hashtextextended($1, $2))",
            &[&id.to_string(), &JOB_LOCK_SEED],
        )?
        .get(0))
}

/// Keep the database-session lock through dispatch. Restarting the controller releases it.
pub(crate) fn dispatch(
    id: Uuid,
    execute: impl FnOnce(&mut Client, &mut Job) -> Result<serde_json::Value>,
) -> Result<()> {
    let mut client = connect()?;
    if !try_lock_job(&mut client, id)? {
        return Ok(());
    }
    let Some(mut job) = client
        .query_opt(
            "UPDATE vmotter.jobs SET status = 'running', error = NULL WHERE id = $1 AND status <> 'succeeded'
           AND (monitoring_slot IS NULL OR EXISTS (SELECT 1 FROM vmotter.monitoring m
                WHERE m.region = jobs.dns_region AND m.vm_count >= jobs.monitoring_slot))
         RETURNING *",
            &[&id],
        )?
        .map(Job::from)
    else {
        return Ok(());
    };
    let (status, result, failure) = match execute(&mut client, &mut job) {
        Ok(output) => ("succeeded", Some(output), None),
        Err(error) => {
            eprintln!("VMOtter job {id}: {error:#}");
            let message = error.to_string().chars().take(320).collect::<String>();
            ("failed", None, Some(message))
        }
    };
    let mut transaction = client.transaction()?;
    if let (Some(result), Some(hostname), Some(port)) =
        (&result, &job.public_hostname, job.public_http_port)
    {
        let vm = Uuid::parse_str(
            result["id"]
                .as_str()
                .context("read the provisioned VM UUID")?,
        )?;
        crate::edge::publish_instance(&mut transaction, hostname, vm, port as u16)?;
    }
    transaction.execute(
        "UPDATE vmotter.jobs SET status = $2, result = $3, error = $4 WHERE id = $1",
        &[&id, &status, &result, &failure],
    )?;
    transaction.commit()?;
    Ok(())
}

pub(crate) fn assign_worker(client: &mut Client, job: &mut Job, worker: String) -> Result<()> {
    client.execute(
        "UPDATE vmotter.jobs SET host = $2 WHERE id = $1",
        &[&job.id, &worker],
    )?;
    job.host = worker;
    Ok(())
}

pub(crate) fn next_queued() -> Result<Option<Job>> {
    Ok(connect()?
        .query_opt(
            "SELECT *
         FROM vmotter.jobs WHERE status IN ('queued', 'running')
           AND (monitoring_slot IS NULL OR EXISTS (SELECT 1 FROM vmotter.monitoring m
                WHERE m.region = jobs.dns_region AND m.vm_count >= jobs.monitoring_slot))
         ORDER BY created_at, id LIMIT 1",
            &[],
        )?
        .map(Job::from))
}

pub(crate) fn retry(id: Uuid) -> Result<Option<Job>> {
    let mut client = connect()?;
    let mut transaction = client.transaction()?;
    let locked: bool = transaction
        .query_one(
            "SELECT pg_try_advisory_xact_lock(hashtextextended($1, $2))",
            &[&id.to_string(), &JOB_LOCK_SEED],
        )?
        .get(0);
    if locked {
        transaction.execute(
            "UPDATE vmotter.jobs SET status = 'queued' WHERE id = $1 AND status <> 'succeeded'",
            &[&id],
        )?;
    }
    transaction.commit()?;
    get(id)
}

pub(crate) fn set_dns_alias(id: Uuid, alias: Option<String>) -> Result<bool> {
    let updated = connect()?.execute(
        "UPDATE vmotter.jobs SET dns_alias = $2 WHERE id = $1 AND status = 'succeeded' AND deletion_state IS NULL AND result ? 'private_mac' AND monitoring_slot IS NULL",
        &[&id, &alias],
    )?;
    Ok(updated == 1)
}

pub(crate) fn list_instances() -> Result<Vec<Job>> {
    Ok(connect()?
        .query(
            "SELECT * FROM vmotter.jobs WHERE monitoring_slot IS NULL AND status = 'succeeded' AND result ? 'id'
         AND deletion_state IS DISTINCT FROM 'deleted' ORDER BY created_at DESC, id DESC",
            &[],
        )?
        .into_iter()
        .map(Job::from)
        .collect())
}

pub(crate) fn list_console_instances() -> Result<Vec<Job>> {
    Ok(connect()?
        .query(
            "SELECT * FROM vmotter.jobs
             WHERE monitoring_slot IS NULL AND worker_release_id IS NULL AND worker_group_id IS NULL AND ((status = 'succeeded' AND result ? 'id' AND deletion_state IS DISTINCT FROM 'deleted')
                OR (template_id IS NOT NULL AND status IN ('queued', 'running', 'failed')
                    AND created_at >= now() - interval '1 day'))
             ORDER BY created_at DESC, id DESC",
            &[],
        )?
        .into_iter()
        .map(Job::from)
        .collect())
}

pub(crate) fn request_deletion(id: Uuid) -> Result<bool> {
    let mut client = connect()?;
    let mut tx = client.transaction()?;
    // Edge policy and deletion always acquire locks in this order.
    tx.query_one(
        "SELECT id FROM vmotter.edge_policy WHERE id FOR UPDATE",
        &[],
    )?;
    let Some(row) = tx.query_opt(
        "SELECT result->>'id', deletion_state FROM vmotter.jobs
         WHERE id = $1 AND status = 'succeeded' AND result ? 'id'
           AND worker_release_id IS NULL AND monitoring_slot IS NULL FOR UPDATE",
        &[&id],
    )?
    else {
        return Ok(false);
    };
    let state: Option<String> = row.get(1);
    if matches!(state.as_deref(), Some("queued" | "running" | "deleted")) {
        return Ok(true);
    }
    let vm = Uuid::parse_str(row.get::<_, &str>(0))?;
    let generation = crate::edge::retire_instance(&mut tx, vm)?;
    tx.execute(
        "UPDATE vmotter.jobs SET deletion_state = 'queued', deletion_error = NULL,
         deletion_edge_generation = $2 WHERE id = $1",
        &[&id, &generation],
    )?;
    tx.commit()?;
    Ok(true)
}

pub(crate) fn next_deletion() -> Result<Option<Uuid>> {
    Ok(connect()?.query_opt(
        "SELECT jobs.id FROM vmotter.jobs jobs CROSS JOIN vmotter.edge_policy edge
         WHERE jobs.deletion_state IN ('queued', 'running')
         AND (jobs.deletion_edge_generation IS NULL
           OR (edge.generation >= jobs.deletion_edge_generation AND edge.status->>'applied' = 'true'))
         ORDER BY jobs.created_at, jobs.id LIMIT 1", &[],
    )?.map(|row| row.get(0)))
}

pub(crate) fn dispatch_deletion(id: Uuid, execute: impl FnOnce(&Job) -> Result<()>) -> Result<()> {
    let mut client = connect()?;
    if !try_lock_job(&mut client, id)? {
        return Ok(());
    }
    let Some(row) = client.query_opt(
        "UPDATE vmotter.jobs SET deletion_state = 'running' WHERE id = $1
         AND deletion_state IN ('queued', 'running') RETURNING *",
        &[&id],
    )?
    else {
        return Ok(());
    };
    let (state, error) = match execute(&Job::from(row)) {
        Ok(()) => ("deleted", None),
        Err(error) => {
            eprintln!("VMOtter deletion {id}: {error:#}");
            (
                "failed",
                Some(error.to_string().chars().take(320).collect::<String>()),
            )
        }
    };
    client.execute(
        "UPDATE vmotter.jobs SET deletion_state = $2, deletion_error = $3,
         dns_alias = CASE WHEN $2 = 'deleted' THEN NULL ELSE dns_alias END WHERE id = $1",
        &[&id, &state, &error],
    )?;
    Ok(())
}

pub(crate) fn dns_targets() -> Result<Vec<(Uuid, String, Option<String>)>> {
    Ok(connect()?
        .query(
            "SELECT (result->>'id')::uuid, public_dns_label, dns_region FROM vmotter.jobs
         WHERE monitoring_slot IS NULL AND status = 'succeeded' AND deletion_state IS NULL AND result ? 'id'",
            &[],
        )?
        .into_iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect())
}

pub(crate) fn created_instances() -> Result<Vec<serde_json::Value>> {
    Ok(connect()?
        .query(
            "SELECT result || jsonb_build_object(
              'dns_alias', CASE WHEN dns_alias IS DISTINCT FROM launch_dns_alias THEN dns_alias END,
              'private_dns_label', private_dns_label, 'dns_region', dns_region
            ) FROM vmotter.jobs WHERE status = 'succeeded' AND deletion_state IS NULL AND result IS NOT NULL",
            &[],
        )?
        .into_iter()
        .map(|row| row.get(0))
        .collect())
}
