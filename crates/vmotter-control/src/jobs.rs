use anyhow::{Context, Result, ensure};
use postgres::{Client, Config, NoTls, Row, config::Host};
use serde::Serialize;
use std::{collections::BTreeMap, env, time::Duration};
use uuid::Uuid;
use vmotter_worker::VmSize;

pub(crate) const UNASSIGNED_WORKER: &str = "auto";

#[derive(Serialize)]
pub struct Job {
    pub(crate) id: Uuid,
    request_id: Uuid,
    pub(crate) host: String,
    pub(crate) name: String,
    pub(crate) image: String,
    pub(crate) status: String,
    pub(crate) automatic: bool,
    pub(crate) lan: bool,
    pub(crate) dns_alias: Option<String>,
    launch_dns_alias: Option<String>,
    pub(crate) public_hostname: Option<String>,
    public_http_port: Option<i32>,
    pub(crate) deletion_state: Option<String>,
    deletion_error: Option<String>,
    #[serde(flatten)]
    pub(crate) size: VmSize,
    error: Option<String>,
    pub(crate) result: Option<serde_json::Value>,
}

impl From<Row> for Job {
    fn from(row: Row) -> Self {
        Self {
            id: row.get("id"),
            request_id: row.get("request_id"),
            host: row.get("host"),
            name: row.get("name"),
            image: row.get("image"),
            status: row.get("status"),
            automatic: row.get("automatic"),
            lan: row.get("lan"),
            dns_alias: row.get("dns_alias"),
            launch_dns_alias: row.get("launch_dns_alias"),
            public_hostname: row.get("public_hostname"),
            public_http_port: row.get("public_http_port"),
            deletion_state: row.get("deletion_state"),
            deletion_error: row.get("deletion_error"),
            size: VmSize {
                vcpus: row.get::<_, i32>("vcpus") as u32,
                memory_mib: row.get::<_, i32>("memory_mib") as u32,
            },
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
    transaction.commit()?;
    Ok(())
}

pub(crate) fn domain_settings() -> Result<(bool, u16)> {
    let row = connect()?.query_one(
        "SELECT cloudflare_enabled, http_port FROM vmotter.domain_settings WHERE id",
        &[],
    )?;
    Ok((row.get(0), row.get::<_, i32>(1) as u16))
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
        false,
        LaunchDomains::default(),
    )
}

#[derive(Default)]
pub(crate) struct LaunchDomains {
    pub(crate) private_alias: Option<String>,
    pub(crate) public_hostname: Option<String>,
    pub(crate) public_http_port: Option<u16>,
}

pub(crate) fn queue_sized(
    request_id: Uuid,
    worker: Option<&str>,
    name: &str,
    image: &str,
    size: VmSize,
    lan: bool,
    domains: LaunchDomains,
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
    let mut client = connect()?;
    let mut transaction = client.transaction()?;
    if let Some(hostname) = &domains.public_hostname {
        crate::edge::reserve_hostname(
            &mut transaction,
            hostname,
            request_id,
            domains.public_http_port.is_some(),
        )?;
    }
    let public_http_port = domains.public_http_port.map(i32::from);
    transaction.execute(
        "INSERT INTO vmotter.jobs (id, request_id, host, name, image, vcpus, memory_mib, automatic, lan,
         dns_alias, launch_dns_alias, public_hostname, public_http_port)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $10, $11, $12)
         ON CONFLICT (request_id) DO NOTHING",
        &[
            &Uuid::new_v4(),
            &request_id,
            &host,
            &name,
            &image,
            &(size.vcpus as i32),
            &(size.memory_mib as i32),
            &automatic,
            &lan,
            &domains.private_alias,
            &domains.public_hostname,
            &public_http_port,
        ],
    )?;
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
            && job.lan == lan
            && job.launch_dns_alias == domains.private_alias
            && job.public_hostname == domains.public_hostname
            && job.public_http_port == public_http_port,
        "request ID already identifies a different create request"
    );
    transaction.commit()?;
    Ok(job)
}

pub(crate) fn get(id: Uuid) -> Result<Option<Job>> {
    Ok(connect()?
        .query_opt("SELECT * FROM vmotter.jobs WHERE id = $1", &[&id])?
        .map(Job::from))
}

/// Keep the database-session lock through dispatch. Restarting the controller releases it.
pub(crate) fn dispatch(
    id: Uuid,
    execute: impl FnOnce(&mut Client, &mut Job) -> Result<serde_json::Value>,
) -> Result<()> {
    let mut client = connect()?;
    let locked: bool = client
        .query_one(
            "SELECT pg_try_advisory_lock(hashtextextended($1, 45170))",
            &[&id.to_string()],
        )?
        .get(0);
    if !locked {
        return Ok(());
    }
    let Some(mut job) = client
        .query_opt(
            "UPDATE vmotter.jobs SET status = 'running', error = NULL WHERE id = $1 AND status <> 'succeeded'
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
         FROM vmotter.jobs WHERE status = 'queued' ORDER BY created_at, id LIMIT 1",
            &[],
        )?
        .map(Job::from))
}

pub(crate) fn retry(id: Uuid) -> Result<Option<Job>> {
    let mut client = connect()?;
    let mut transaction = client.transaction()?;
    let locked: bool = transaction
        .query_one(
            "SELECT pg_try_advisory_xact_lock(hashtextextended($1, 45170))",
            &[&id.to_string()],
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
        "UPDATE vmotter.jobs SET dns_alias = $2 WHERE id = $1 AND status = 'succeeded' AND deletion_state IS NULL AND result ? 'private_mac'",
        &[&id, &alias],
    )?;
    Ok(updated == 1)
}

pub(crate) fn list_instances() -> Result<Vec<Job>> {
    Ok(connect()?
        .query(
            "SELECT * FROM vmotter.jobs WHERE status = 'succeeded' AND result ? 'id'
         AND deletion_state IS DISTINCT FROM 'deleted' ORDER BY created_at DESC, id DESC",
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
         WHERE id = $1 AND status = 'succeeded' AND result ? 'id' FOR UPDATE",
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
    let locked: bool = client
        .query_one(
            "SELECT pg_try_advisory_lock(hashtextextended($1, 45170))",
            &[&id.to_string()],
        )?
        .get(0);
    if !locked {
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

pub(crate) fn created_instances() -> Result<Vec<serde_json::Value>> {
    Ok(connect()?
        .query(
            "SELECT result || jsonb_build_object('dns_alias', dns_alias) FROM vmotter.jobs WHERE status = 'succeeded' AND deletion_state IS NULL AND result IS NOT NULL",
            &[],
        )?
        .into_iter()
        .map(|row| row.get(0))
        .collect())
}
