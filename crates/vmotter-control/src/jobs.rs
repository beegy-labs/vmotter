use anyhow::{Context, Result, ensure};
use postgres::{Client, Config, NoTls, Row, config::Host};
use serde::Serialize;
use std::{env, time::Duration};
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
    transaction.commit()?;
    Ok(())
}

pub fn list() -> Result<Vec<Job>> {
    let rows = connect()?.query(
        "SELECT id, request_id, host, name, image, status, result, vcpus, memory_mib, automatic, error, lan, dns_alias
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
    )
}

pub(crate) fn queue_sized(
    request_id: Uuid,
    worker: Option<&str>,
    name: &str,
    image: &str,
    size: VmSize,
    lan: bool,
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
    transaction.execute(
        "INSERT INTO vmotter.jobs (id, request_id, host, name, image, vcpus, memory_mib, automatic, lan)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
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
        ],
    )?;
    let job = Job::from(transaction.query_one(
        "SELECT id, request_id, host, name, image, status, result, vcpus, memory_mib, automatic, error, lan, dns_alias FROM vmotter.jobs WHERE request_id = $1",
        &[&request_id],
    )?);
    ensure!(
        job.automatic == automatic
            && (automatic || job.host == host)
            && job.name == name
            && job.image == image
            && job.size == size
            && job.lan == lan,
        "request ID already identifies a different create request"
    );
    transaction.commit()?;
    Ok(job)
}

pub(crate) fn get(id: Uuid) -> Result<Option<Job>> {
    Ok(connect()?.query_opt(
        "SELECT id, request_id, host, name, image, status, result, vcpus, memory_mib, automatic, error, lan, dns_alias FROM vmotter.jobs WHERE id = $1",
        &[&id],
    )?.map(Job::from))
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
         RETURNING id, request_id, host, name, image, status, result, vcpus, memory_mib, automatic, error, lan, dns_alias",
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
    client.execute(
        "UPDATE vmotter.jobs SET status = $2, result = $3, error = $4 WHERE id = $1",
        &[&id, &status, &result, &failure],
    )?;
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
            "SELECT id, request_id, host, name, image, status, result, vcpus, memory_mib, automatic, error, lan, dns_alias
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
        "UPDATE vmotter.jobs SET dns_alias = $2 WHERE id = $1 AND status = 'succeeded' AND result ? 'private_mac'",
        &[&id, &alias],
    )?;
    Ok(updated == 1)
}

pub(crate) fn created_instances() -> Result<Vec<serde_json::Value>> {
    Ok(connect()?
        .query(
            "SELECT result || jsonb_build_object('dns_alias', dns_alias) FROM vmotter.jobs WHERE status = 'succeeded' AND result IS NOT NULL",
            &[],
        )?
        .into_iter()
        .map(|row| row.get(0))
        .collect())
}
