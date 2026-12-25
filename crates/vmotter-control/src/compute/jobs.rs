use crate::storage::connect;
use anyhow::{Context, Result, ensure};
use postgres::{Client, Row};
use serde::{Deserialize, Serialize};
use std::{
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;
use vmotter_worker::VmSize;

pub(crate) const UNASSIGNED_WORKER: &str = "auto";
pub(crate) const DEFAULT_PROJECT: &str = "default";
const JOB_LOCK_SEED: i64 = 45170;

#[derive(Deserialize, Serialize)]
pub(crate) struct InitialGuestLogin {
    pub(crate) key_id: Option<Uuid>,
    pub(crate) seed: vmotter_worker::InitialSsh,
}

impl std::fmt::Debug for InitialGuestLogin {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("InitialGuestLogin").finish_non_exhaustive()
    }
}

#[derive(Serialize)]
pub struct Job {
    pub(crate) id: Uuid,
    pub(crate) project_id: String,
    request_id: Uuid,
    pub(crate) host: String,
    pub(crate) name: String,
    #[serde(skip)]
    worker_name: Option<String>,
    pub(crate) image: String,
    pub(crate) template_id: Option<Uuid>,
    pub(crate) worker_release_id: Option<String>,
    pub(crate) worker_group_id: Option<String>,
    pub(crate) managed_vks_worker_id: Option<Uuid>,
    pub(crate) monitoring_slot: Option<i32>,
    pub(crate) network_port_id: Option<Uuid>,
    pub(crate) ssh_tls_enabled: bool,
    #[serde(skip)]
    pub(crate) initial_guest_login: Option<InitialGuestLogin>,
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
    creation_attempts: i32,
    deletion_attempts: i32,
    last_started_at: Option<u64>,
    last_finished_at: Option<u64>,
    #[serde(flatten)]
    pub(crate) size: VmSize,
    error: Option<String>,
    pub(crate) result: Option<serde_json::Value>,
}

impl Job {
    pub(crate) fn worker_vm_name(&self) -> std::borrow::Cow<'_, str> {
        if let Some(name) = &self.worker_name {
            name.into()
        } else if self.project_id == DEFAULT_PROJECT || self.worker_group_id.is_some() {
            (&self.name).into()
        } else {
            format!("p-{}", self.id.simple()).into()
        }
    }
}

pub(crate) fn vm_size(row: &Row) -> VmSize {
    VmSize {
        vcpus: row.get::<_, i32>("vcpus") as u32,
        memory_mib: row.get::<_, i32>("memory_mib") as u32,
        root_disk_gib: row.get::<_, i32>("root_disk_gib") as u32,
        data_disk_gib: row.get::<_, i32>("data_disk_gib") as u32,
    }
}

fn epoch_seconds(time: Option<SystemTime>) -> Option<u64> {
    time?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|elapsed| elapsed.as_secs())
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
            worker_name: row.get("worker_name"),
            image: row.get("image"),
            template_id: row.get("template_id"),
            worker_release_id: row.get("worker_release_id"),
            worker_group_id: row.get("worker_group_id"),
            managed_vks_worker_id: row.get("managed_vks_worker_id"),
            monitoring_slot: row.get("monitoring_slot"),
            network_port_id: row.get("network_port_id"),
            ssh_tls_enabled: row.get("ssh_tls_enabled"),
            initial_guest_login: row.get::<_, Option<postgres::types::Json<_>>>("initial_guest_login").map(|value| value.0),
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
            creation_attempts: row.get("creation_attempts"),
            deletion_attempts: row.get("deletion_attempts"),
            last_started_at: epoch_seconds(row.get("last_started_at")),
            last_finished_at: epoch_seconds(row.get("last_finished_at")),
            size: vm_size(&row),
            error: row.get("error"),
            result: row.get("result"),
        }
    }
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
    pub(crate) project_id: Option<String>,
    pub(crate) subnet_id: Option<Uuid>,
    pub(crate) lan: bool,
    pub(crate) internal_only: bool,
    pub(crate) template_id: Option<Uuid>,
    pub(crate) worker_release_id: Option<String>,
    pub(crate) worker_group_id: Option<String>,
    pub(crate) monitoring_slot: Option<i32>,
    pub(crate) public_zone: Option<String>,
    pub(crate) gateway_hostnames: std::collections::BTreeSet<String>,
    pub(crate) initial_guest_login: Option<InitialGuestLogin>,
    pub(crate) unique_worker_name: bool,
    pub(crate) publish_ssh: bool,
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
    let project = options.project_id.as_deref().unwrap_or(DEFAULT_PROJECT);
    if let Some(group) = &options.worker_group_id {
        ensure!(
            transaction.query_opt(
                "SELECT id FROM vmotter.worker_group
                 WHERE id=$1 AND project_id=$2 AND subnet_id IS NOT DISTINCT FROM $3
                   AND retired_at IS NULL AND retirement_requested_at IS NULL FOR SHARE",
                &[group, &project, &options.subnet_id],
            )?.is_some(),
            "worker group and subnet must belong to the job project"
        );
    }
    if options.monitoring_slot.is_none() {
        super::quota::reserve(transaction, project, request_id, size)?;
    }
    let automatic = worker.is_none();
    let host = worker.unwrap_or(UNASSIGNED_WORKER);
    ensure!(
        [host, name, image]
            .iter()
            .all(|value| !value.trim().is_empty()),
        "host, name, and image must be nonempty"
    );
    let id = Uuid::new_v4();
    let region = crate::networking::settings::locked_dns_region(transaction)?;
    let (private_dns_label, public_dns_label, public_hostname) = (0..3)
        .find_map(|_| {
            let (private, public) = crate::dns::new_labels();
            let hostname = options.public_zone.as_ref()
                .map(|zone| crate::dns::public_name(&public, region.as_deref(), zone));
            if hostname.as_ref().is_some_and(|hostname| options.gateway_hostnames.contains(hostname)) {
                return None;
            }
            Some((private, public, hostname))
        })
        .context("could not allocate a public hostname outside the configured VKS Gateways")?;
    let public_http_port = options.public_http_port.map(i32::from);
    let initial_guest_login = options.initial_guest_login.as_ref().map(postgres::types::Json);
    let worker_name = options.unique_worker_name.then(|| format!("vm-{}", id.simple()));
    let publish_ssh = options.publish_ssh
        && project == DEFAULT_PROJECT
        && !options.internal_only
        && options.subnet_id.is_none()
        && public_hostname.is_some()
        && region.is_some();
    let inserted = transaction.execute(
        "INSERT INTO vmotter.jobs (id, request_id, host, name, image, vcpus, memory_mib, automatic, lan,
         private_dns_label, public_dns_label, public_hostname, public_http_port, dns_region, template_id, worker_release_id, root_disk_gib, data_disk_gib, worker_group_id, monitoring_slot, internal_only, project_id, initial_guest_login, worker_name, ssh_tls_enabled)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21, $22, $23, $24, $25)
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
            &project,
            &initial_guest_login,
            &worker_name,
            &publish_ssh,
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
    let mut job = Job::from(transaction.query_one(
        "SELECT * FROM vmotter.jobs WHERE request_id = $1",
        &[&request_id],
    )?);
    ensure!(
        job.managed_vks_worker_id.is_none() && job.project_id == project && job.automatic == automatic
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
    if let Some(subnet) = options.subnet_id {
        ensure!(!job.automatic, "managed ports require an assigned Worker");
        crate::networking::ipam::allocate_vm_port(transaction,job.id,project,subnet,request_id,host)?;
        job = Job::from(transaction.query_one("SELECT * FROM vmotter.jobs WHERE id=$1", &[&job.id])?);
    }
    Ok(job)
}

pub(crate) fn get_by_request(request_id: Uuid) -> Result<Option<Job>> {
    Ok(connect()?
        .query_opt(
            "SELECT * FROM vmotter.jobs WHERE request_id = $1 AND managed_vks_worker_id IS NULL",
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

pub(crate) struct JobClaim {
    pub(crate) id: Uuid,
    pub(crate) deletion: bool,
    client: Client,
}

pub(crate) fn get_in_project(id: Uuid, project: &str) -> Result<Option<Job>> {
    Ok(connect()?
        .query_opt(
            "SELECT * FROM vmotter.jobs WHERE id=$1 AND project_id=$2 AND managed_vks_worker_id IS NULL
             AND NOT EXISTS (SELECT 1 FROM vmotter.vks_internal_master_vms vm WHERE vm.job_id=jobs.id)",
            &[&id, &project],
        )?
        .map(Job::from))
}

pub(crate) fn get_legacy_observation(id: Uuid, project: &str, history: bool) -> Result<Option<Job>> {
    Ok(connect()?.query_opt(
        "SELECT j.* FROM vmotter.jobs j LEFT JOIN vmotter.observation_instance_policy p ON p.job_id=j.id
         WHERE j.id=$1 AND j.project_id=$2
           AND coalesce(CASE WHEN $3 THEN p.history_mode ELSE p.metrics_mode END, 'legacy') IN ('legacy','shadow')",
        &[&id, &project, &history],
    )?.map(Job::from))
}

pub(crate) fn list_legacy_history_instances() -> Result<Vec<Job>> {
    Ok(connect()?.query(
        "SELECT j.* FROM vmotter.jobs j LEFT JOIN vmotter.observation_instance_policy p ON p.job_id=j.id
         WHERE j.monitoring_slot IS NULL AND j.status='succeeded' AND j.result ? 'id' AND j.deletion_state IS NULL
           AND coalesce(p.history_mode,'legacy') IN ('legacy','shadow')
         ORDER BY j.created_at DESC, j.id DESC", &[],
    )?.into_iter().map(Job::from).collect())
}

pub(crate) fn claim_creation(id: Uuid) -> Result<Option<JobClaim>> {
    let mut client = connect()?;
    Ok(try_lock_job(&mut client, id)?.then_some(JobClaim {
        id,
        deletion: false,
        client,
    }))
}

/// Return the oldest available job, giving eligible deletions precedence.
/// The session used to claim the job stays alive until dispatch finishes.
pub(crate) fn claim_next(allow_managed: bool) -> Result<Option<JobClaim>> {
    let mut client = connect()?;
    let mut cursor: Option<(i32, SystemTime, Uuid)> = None;
    loop {
        let (priority, created, id) = match cursor {
            Some((priority, created, id)) => (Some(priority), Some(created), Some(id)),
            None => (None, None, None),
        };
        let pending = client.query(
            "SELECT priority,created_at,id FROM (
                 SELECT 0 AS priority,ready.created_at,ready.id FROM vmotter.ready_deletions ready
                 JOIN vmotter.jobs j ON j.id=ready.id WHERE j.managed_vks_worker_id IS NULL
                   AND NOT EXISTS (SELECT 1 FROM vmotter.vks_internal_master_vms vm WHERE vm.job_id=j.id)
                 UNION ALL
                 SELECT 0 AS priority,created_at,id FROM vmotter.ready_vks_internal_master_deletions
                 UNION ALL
                 SELECT 0 AS priority,created_at,id FROM vmotter.ready_vks_worker_deletions WHERE $4
                 UNION ALL
                 SELECT 1 AS priority,j.created_at,j.id FROM vmotter.jobs j
                 WHERE j.status IN ('queued','running') AND ($4 OR j.managed_vks_worker_id IS NULL)
                   AND (j.monitoring_slot IS NULL OR EXISTS (
                        SELECT 1 FROM vmotter.monitoring m WHERE m.region=j.dns_region AND m.vm_count>=j.monitoring_slot))
             ) work WHERE $1::integer IS NULL OR (priority,created_at,id)>($1,$2,$3)
             ORDER BY priority,created_at,id LIMIT 32",
            &[&priority, &created, &id, &allow_managed],
        )?;
        if pending.is_empty() {
            return Ok(None);
        }
        for row in pending {
            let priority: i32 = row.get(0);
            let id: Uuid = row.get(2);
            if try_lock_job(&mut client, id)? {
                return Ok(Some(JobClaim {
                    id,
                    deletion: priority == 0,
                    client,
                }));
            }
            cursor = Some((priority, row.get(1), id));
        }
    }
}

pub(crate) fn dispatch(
    claim: JobClaim,
    execute: impl FnOnce(&mut Client, &mut Job) -> Result<serde_json::Value>,
) -> Result<()> {
    let JobClaim {
        id,
        deletion,
        mut client,
    } = claim;
    ensure!(!deletion, "wrong operation for the provisioning queue");
    client.query_one(
        "SELECT set_config('vmotter.vks_vm_dispatch',$1,false)",
        &[&id.to_string()],
    )?;
    let Some(mut job) = client
        .query_opt(
            "UPDATE vmotter.jobs SET status='running',error=NULL,creation_attempts=creation_attempts+1,
                last_started_at=clock_timestamp(),last_finished_at=NULL
         WHERE id=$1 AND status IN ('queued','running')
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
        "UPDATE vmotter.jobs SET status=$2,result=$3,error=$4,last_finished_at=clock_timestamp() WHERE id=$1",
        &[&id, &status, &result, &failure],
    )?;
    if let Some(reservation) = job.managed_vks_worker_id {
        let next = if result.is_some() { "joining" } else { "failed" };
        transaction.execute(
            "UPDATE vmotter.vks_worker_reservations SET state=$2 WHERE id=$1 AND state='provisioning'",
            &[&reservation, &next],
        )?;
    }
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
            "UPDATE vmotter.jobs SET status = 'queued' WHERE id = $1 AND status <> 'succeeded' AND managed_vks_worker_id IS NULL",
            &[&id],
        )?;
    }
    transaction.commit()?;
    get(id)
}

pub(crate) fn set_dns_alias(id: Uuid, project: &str, alias: Option<String>) -> Result<bool> {
    let updated = connect()?.execute(
        "UPDATE vmotter.jobs SET dns_alias = $2 WHERE id = $1 AND status = 'succeeded' AND deletion_state IS NULL AND result ? 'private_mac' AND monitoring_slot IS NULL AND project_id=$3
         AND managed_vks_worker_id IS NULL AND worker_release_id IS NULL AND worker_group_id IS NULL",
        &[&id, &alias, &project],
    )?;
    Ok(updated == 1)
}

pub(crate) fn list_instances() -> Result<Vec<Job>> {
    Ok(connect()?
        .query(
            "SELECT * FROM vmotter.jobs WHERE monitoring_slot IS NULL AND managed_vks_worker_id IS NULL AND status = 'succeeded' AND result ? 'id'
         AND deletion_state IS DISTINCT FROM 'deleted' ORDER BY created_at DESC, id DESC",
            &[],
        )?
        .into_iter()
        .map(Job::from)
        .collect())
}

pub(crate) fn list_project_instances(project: &str, include_launches: bool) -> Result<Vec<Job>> {
    Ok(connect()?
        .query(
            "SELECT * FROM vmotter.jobs
             WHERE project_id=$1 AND monitoring_slot IS NULL AND managed_vks_worker_id IS NULL AND worker_release_id IS NULL AND worker_group_id IS NULL
                AND NOT EXISTS (SELECT 1 FROM vmotter.vks_internal_master_vms vm WHERE vm.job_id=jobs.id)
                AND ((status = 'succeeded' AND result ? 'id' AND deletion_state IS DISTINCT FROM 'deleted')
                OR ($2 AND template_id IS NOT NULL AND status IN ('queued', 'running')
                    AND created_at >= now() - interval '1 day'))
             ORDER BY created_at DESC, id DESC",
            &[&project, &include_launches],
        )?
        .into_iter()
        .map(Job::from)
        .collect())
}

pub(crate) fn request_deletion(id: Uuid, project: &str) -> Result<bool> {
    let mut client = connect()?;
    let mut tx = client.transaction()?;
    // Edge policy and deletion always acquire locks in this order.
    tx.query_one(
        "SELECT id FROM vmotter.edge_policy WHERE id FOR UPDATE",
        &[],
    )?;
    let Some(row) = tx.query_opt(
        "SELECT result->>'id', deletion_state, ssh_tls_enabled FROM vmotter.jobs
         WHERE id = $1 AND project_id=$2 AND status = 'succeeded' AND result ? 'id'
           AND managed_vks_worker_id IS NULL AND worker_release_id IS NULL AND worker_group_id IS NULL AND monitoring_slot IS NULL
           AND NOT EXISTS (SELECT 1 FROM vmotter.vks_internal_master_vms vm WHERE vm.job_id=jobs.id) FOR UPDATE",
        &[&id, &project],
    )?
    else {
        return Ok(false);
    };
    let state: Option<String> = row.get(1);
    if matches!(state.as_deref(), Some("queued" | "running" | "deleted")) {
        return Ok(true);
    }
    let vm = Uuid::parse_str(row.get::<_, &str>(0))?;
    // Wait for the Edge to withdraw an SSH route before releasing its VM address.
    let generation = crate::edge::retire_instance(&mut tx, vm, row.get(2))?;
    tx.execute(
        "UPDATE vmotter.jobs SET deletion_state = 'queued', deletion_error = NULL,
         deletion_edge_generation = $2 WHERE id = $1",
        &[&id, &generation],
    )?;
    tx.commit()?;
    Ok(true)
}

#[derive(Debug)]
struct DeletionDeferred;

impl std::fmt::Display for DeletionDeferred {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Waiting for current Edge Gateway retirement evidence")
    }
}

impl std::error::Error for DeletionDeferred {}

pub(crate) fn verify_ready_deletion(id: Uuid) -> Result<()> {
    let ready: bool = connect()?.query_one(
        "SELECT EXISTS (
            SELECT 1 FROM vmotter.ready_deletions ready JOIN vmotter.jobs j ON j.id=ready.id
            WHERE ready.id=$1 AND j.managed_vks_worker_id IS NULL
               AND NOT EXISTS (SELECT 1 FROM vmotter.vks_internal_master_vms vm WHERE vm.job_id=j.id)
            UNION ALL SELECT 1 FROM vmotter.ready_vks_internal_master_deletions WHERE id=$1
            UNION ALL SELECT 1 FROM vmotter.ready_vks_worker_deletions WHERE id=$1
        )", &[&id],
    )?.get(0);
    if !ready {
        return Err(DeletionDeferred.into());
    }
    Ok(())
}

pub(crate) fn dispatch_deletion(
    claim: JobClaim,
    execute: impl FnOnce(&Job) -> Result<()>,
) -> Result<()> {
    let JobClaim {
        id,
        deletion,
        mut client,
    } = claim;
    ensure!(deletion, "wrong operation for the deletion queue");
    client.query_one("SELECT set_config('vmotter.vks_vm_dispatch',$1,false)", &[&id.to_string()])?;
    let Some(row) = client.query_opt(
        "UPDATE vmotter.jobs j SET deletion_state='running',deletion_attempts=deletion_attempts+1,
           last_started_at=clock_timestamp(),last_finished_at=NULL WHERE id=$1
         AND EXISTS (
             SELECT 1 FROM vmotter.ready_deletions ready WHERE ready.id=j.id AND j.managed_vks_worker_id IS NULL
               AND NOT EXISTS (SELECT 1 FROM vmotter.vks_internal_master_vms vm WHERE vm.job_id=j.id)
             UNION ALL SELECT 1 FROM vmotter.ready_vks_internal_master_deletions WHERE ready_vks_internal_master_deletions.id=j.id
             UNION ALL SELECT 1 FROM vmotter.ready_vks_worker_deletions ready WHERE ready.id=j.id
         ) RETURNING j.*",
        &[&id],
    )?
    else {
        return Ok(());
    };
    let job = Job::from(row);
    let (state, error) = match execute(&job) {
        Ok(()) => ("deleted", None),
        Err(error) if error.is::<DeletionDeferred>() => ("queued", None),
        Err(error) => {
            eprintln!("VMOtter deletion {id}: {error:#}");
            (
                "failed",
                Some(error.to_string().chars().take(320).collect::<String>()),
            )
        }
    };
    let mut transaction = client.transaction()?;
    transaction.execute(
        "UPDATE vmotter.jobs SET deletion_state=$2,deletion_error=$3,last_finished_at=clock_timestamp(),
         dns_alias = CASE WHEN $2 = 'deleted' THEN NULL ELSE dns_alias END WHERE id = $1",
        &[&id, &state, &error],
    )?;
    if state=="deleted" && let Some(reservation) = job.managed_vks_worker_id {
        ensure!(transaction.execute("UPDATE vmotter.vks_worker_retirements SET phase='awaiting_port',updated_at=now()
               WHERE reservation_id=$1 AND node_drained_at IS NOT NULL AND vm_removed_at IS NOT NULL
                 AND node_removed_at IS NOT NULL AND phase='awaiting_drain'", &[&reservation])?==1,
               "managed worker removal evidence is incomplete");
        transaction.execute("UPDATE vmotter.vks_worker_reservations SET state='reclaiming' WHERE id=$1", &[&reservation])?;
    }
    transaction.commit()?;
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
            ) FROM vmotter.jobs WHERE status = 'succeeded' AND deletion_state IS NULL AND result IS NOT NULL AND network_port_id IS NULL",
            &[],
        )?
        .into_iter()
        .map(|row| row.get(0))
        .collect())
}

#[cfg(test)]
mod queue_tests {
    use super::*;

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn skips_locked_pages_and_rechecks_edge_before_deletion() -> Result<()> {
        crate::storage::initialize()?;
        let mut holder = connect()?;
        let mut queued = Vec::new();
        for index in 0..34 {
            queued.push(queue_create(
                Uuid::new_v4(),
                "fixture",
                &format!("job-{index}"),
                "fixture",
            )?);
        }
        for job in &queued[..33] {
            assert!(try_lock_job(&mut holder, job.id)?);
        }
        let claim = claim_next(false)?.expect("unlocked work after the first page");
        assert_eq!(claim.id, queued[33].id);
        assert!(claim_next(false)?.is_none());
        let id = claim.id;
        dispatch(claim, |_, _| Ok(serde_json::json!({"id":Uuid::new_v4()})))?;
        holder.execute(
            "UPDATE vmotter.edge_policy SET status='{\"applied\":true}'::jsonb",
            &[],
        )?;
        holder.execute(
            "UPDATE vmotter.jobs SET deletion_state='queued',
                 deletion_edge_generation=(SELECT generation FROM vmotter.edge_policy) WHERE id=$1",
            &[&id],
        )?;
        let claim = claim_next(false)?.expect("eligible deletion");
        assert!(claim.deletion);
        holder.execute("UPDATE vmotter.edge_policy SET status=NULL", &[])?;
        dispatch_deletion(claim, |_| {
            panic!("an unacknowledged edge policy reached the worker")
        })?;
        let result = get(id)?.expect("preserved job");
        assert_eq!(result.deletion_state.as_deref(), Some("queued"));
        assert_eq!(result.creation_attempts, 1);
        assert_eq!(result.deletion_attempts, 0);
        Ok(())
    }

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn project_instance_reads_and_mutations_cannot_use_another_projects_ids() -> Result<()> {
        crate::storage::initialize()?;
        let mut db = connect()?;
        db.execute("INSERT INTO vmotter.projects (id, owner) VALUES ('other','operator')", &[])?;
        let request = Uuid::new_v4();
        let job = queue_sized(
            request,
            Some("worker"),
            "other-vm",
            "ubuntu",
            VmSize::default(),
            LaunchOptions { project_id: Some("other".into()), ..Default::default() },
        )?;
        db.execute(
            "UPDATE vmotter.jobs SET status='succeeded', result=$2 WHERE id=$1",
            &[&job.id, &serde_json::json!({"id":Uuid::new_v4(), "private_mac":"02:00:00:00:00:21", "ssh_host_key":"fixture"})],
        )?;
        assert!(get_in_project(job.id, DEFAULT_PROJECT)?.is_none());
        assert!(list_project_instances(DEFAULT_PROJECT, true)?.is_empty());
        assert!(!set_dns_alias(job.id, DEFAULT_PROJECT, Some("wrong".into()))?);
        assert!(!request_deletion(job.id, DEFAULT_PROJECT)?);
        assert!(get(job.id)?.is_some(), "an infrastructure-wide lookup can still see the VM");
        assert!(crate::device_keys::pending(i64::MAX)?.is_empty(),
            "default account device keys cannot be queued for another project");

        db.execute("INSERT INTO vmotter.worker_releases (id, spec) VALUES ('fixture', '{}')", &[])?;
        db.execute(
            "INSERT INTO vmotter.worker_group (id, project_id, release_id, desired_count)
             VALUES ('other-group','other','fixture',1)",
            &[],
        )?;
        let cross_project_group = queue_sized(
            Uuid::new_v4(), Some("worker"), "foreign-group-job", "ubuntu", VmSize::default(),
            LaunchOptions {
                worker_group_id: Some("other-group".into()),
                worker_release_id: Some("fixture".into()),
                ..Default::default()
            },
        );
        assert!(cross_project_group.is_err_and(|error| error.to_string().contains("job project")));

        assert_eq!(list_project_instances("other", false)?[0].id, job.id);
        assert!(set_dns_alias(job.id, "other", Some("owned".into()))?);
        assert!(request_deletion(job.id, "other")?);
        assert_eq!(get_in_project(job.id, "other")?.unwrap().deletion_state.as_deref(), Some("queued"));
        Ok(())
    }

}
