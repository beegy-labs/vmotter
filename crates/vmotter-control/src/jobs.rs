use anyhow::{Context, Result, ensure};
use postgres::{Client, Config, NoTls, Row, config::Host};
use serde::Serialize;
use std::{env, time::Duration};
use uuid::Uuid;

#[derive(Serialize)]
pub struct Job {
    pub(crate) id: Uuid,
    request_id: Uuid,
    pub(crate) host: String,
    pub(crate) name: String,
    pub(crate) image: String,
    pub(crate) status: String,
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
            result: row.get("result"),
        }
    }
}

fn connect() -> Result<Client> {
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
    transaction.commit()?;
    Ok(())
}

pub fn list() -> Result<Vec<Job>> {
    let rows = connect()?.query(
        "SELECT id, request_id, host, name, image, status, result
         FROM vmotter.jobs ORDER BY created_at DESC, id DESC LIMIT 50",
        &[],
    )?;
    Ok(rows.into_iter().map(Job::from).collect())
}

pub fn queue_create(request_id: Uuid, host: &str, name: &str, image: &str) -> Result<Job> {
    ensure!(
        [host, name, image]
            .iter()
            .all(|value| !value.trim().is_empty()),
        "host, name, and image must be nonempty"
    );
    let mut client = connect()?;
    let mut transaction = client.transaction()?;
    transaction.execute(
        "INSERT INTO vmotter.jobs (id, request_id, host, name, image) VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (request_id) DO NOTHING",
        &[&Uuid::new_v4(), &request_id, &host, &name, &image],
    )?;
    let job = Job::from(transaction.query_one(
        "SELECT id, request_id, host, name, image, status, result FROM vmotter.jobs WHERE request_id = $1",
        &[&request_id],
    )?);
    ensure!(
        job.host == host && job.name == name && job.image == image,
        "request ID already identifies a different create request"
    );
    transaction.commit()?;
    Ok(job)
}

pub(crate) fn get(id: Uuid) -> Result<Option<Job>> {
    Ok(connect()?.query_opt(
        "SELECT id, request_id, host, name, image, status, result FROM vmotter.jobs WHERE id = $1",
        &[&id],
    )?.map(Job::from))
}

/// Keep the database-session lock through dispatch. Restarting the controller releases it.
pub(crate) fn dispatch(
    id: Uuid,
    execute: impl FnOnce(&Job) -> Result<serde_json::Value>,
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
    let Some(job) = client
        .query_opt(
            "UPDATE vmotter.jobs SET status = 'running' WHERE id = $1 AND status <> 'succeeded'
         RETURNING id, request_id, host, name, image, status, result",
            &[&id],
        )?
        .map(Job::from)
    else {
        return Ok(());
    };
    let (status, result) = match execute(&job) {
        Ok(output) => ("succeeded", Some(output)),
        Err(error) => {
            eprintln!("VMOtter job {id}: {error:#}");
            ("failed", None)
        }
    };
    client.execute(
        "UPDATE vmotter.jobs SET status = $2, result = $3 WHERE id = $1",
        &[&id, &status, &result],
    )?;
    Ok(())
}

pub(crate) fn next_queued() -> Result<Option<Job>> {
    Ok(connect()?
        .query_opt(
            "SELECT id, request_id, host, name, image, status, result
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

pub(crate) fn created_instances() -> Result<Vec<serde_json::Value>> {
    Ok(connect()?
        .query(
            "SELECT result FROM vmotter.jobs WHERE status = 'succeeded' AND result IS NOT NULL",
            &[],
        )?
        .into_iter()
        .map(|row| row.get(0))
        .collect())
}
