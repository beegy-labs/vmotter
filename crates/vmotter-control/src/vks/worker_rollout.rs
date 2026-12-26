use crate::{
    jobs::{self, LaunchOptions},
    worker_releases::{self, Catalog},
};
use anyhow::{Context, Result, ensure};
use postgres::{Row, Transaction};
use serde::Serialize;
use uuid::Uuid;
use vmotter_worker::VmSize;

const WAIT_NODE_REMOVAL: &str = "Waiting for previous Kubernetes Node removal";
const WAIT_EDGE_DRAIN: &str = "Waiting for Edge to confirm Gateway connections have drained";
const WAIT_WORKER_REMOVAL: &str = "Waiting for previous worker removal";
const WAIT_WORKLOADS: &str = "Replacement is ready. Waiting to move workloads";
const WAIT_WORKER_JOIN: &str = "Waiting for replacement worker to join";
const WAIT_VM: &str = "Waiting for replacement VM provisioning";
const WAIT_CONTROL_PLANE: &str = "Waiting for the kubeadm control plane upgrade to finish";
const WAIT_APPROVAL: &str = "Waiting for VKS worker approval";
const LEGACY_WAIT_APPROVAL: &str = "Waiting for project VKS worker approval";

fn project_message(message: &str) -> &str {
    match message {
        WAIT_NODE_REMOVAL
        | WAIT_EDGE_DRAIN
        | WAIT_WORKER_REMOVAL
        | WAIT_WORKLOADS
        | WAIT_WORKER_JOIN
        | WAIT_VM
        | WAIT_CONTROL_PLANE
        | WAIT_APPROVAL
        | super::worker_cluster::DRAIN_BLOCKED => message,
        _ if message.starts_with("Waiting for Kubernetes API compatible with ") => {
            "Waiting for a compatible Kubernetes API version"
        }
        _ if message.starts_with("Waiting for Edge to route ") => {
            "Waiting for Edge to route traffic to the replacement worker"
        }
        _ if message.starts_with("Waiting for local volume data migration: ") => {
            "Waiting for local volume data migration"
        }
        _ => "Worker operation failed.",
    }
}

#[derive(Serialize)]
pub(crate) struct Rollout {
    id: Uuid,
    group_id: String,
    target_release: String,
    releases: Vec<String>,
    stage: i32,
    completed: bool,
    message: Option<String>,
}

impl Rollout {
    pub(crate) fn for_project(mut self, project: &str) -> Self {
        if self.message.as_deref() == Some(LEGACY_WAIT_APPROVAL) {
            self.message = Some(WAIT_APPROVAL.to_owned());
        } else if project != jobs::DEFAULT_PROJECT {
            self.message = self.message.as_deref().map(|message| project_message(message).to_owned());
        }
        self
    }
}

impl From<Row> for Rollout {
    fn from(row: Row) -> Self {
        Self {
            id: row.get("id"),
            group_id: row.get("group_id"),
            target_release: row.get("target_release"),
            releases: row.get("releases"),
            stage: row.get("stage"),
            completed: row.get("completed"),
            message: row.get("message"),
        }
    }
}

pub(crate) fn previous_host(
    db: &mut postgres::Client,
    replacement: Uuid,
) -> Result<Option<String>> {
    Ok(db
        .query_opt(
            "SELECT old.host FROM vmotter.worker_replacements step
         JOIN vmotter.jobs old ON old.id = step.old_job WHERE step.new_job = $1",
            &[&replacement],
        )?
        .map(|row| row.get(0)))
}

pub(crate) fn latest(project: &str, name: &str) -> Result<Option<Rollout>> {
    let group = crate::worker_group::group_id(project, name);
    Ok(crate::storage::connect()?
        .query_opt(
            "SELECT r.* FROM vmotter.worker_rollouts r JOIN vmotter.worker_group g ON g.id=r.group_id
             WHERE r.group_id=$1 AND g.project_id=$2 ORDER BY r.created_at DESC, r.id DESC LIMIT 1",
            &[&group,&project],
        )?
        .map(Rollout::from))
}

pub(crate) fn wait_for_finalized_control_plane() -> Result<()> {
    crate::storage::connect()?.execute(
        "UPDATE vmotter.worker_rollouts SET message = $1 WHERE NOT completed",
        &[&WAIT_CONTROL_PLANE],
    )?;
    Ok(())
}

pub(crate) fn active(tx: &mut Transaction<'_>) -> Result<Option<Rollout>> {
    Ok(tx
        .query_opt(
            "SELECT * FROM vmotter.worker_rollouts WHERE NOT completed",
            &[],
        )?
        .map(Rollout::from))
}

pub(crate) fn start(catalog: &Catalog, target: &str, project: &str, display: &str) -> Result<Rollout> {
    let name = crate::worker_group::group_id(project, display);
    let mut db = crate::storage::connect()?;
    let mut tx = db.transaction()?;
    tx.query_one("SELECT pg_advisory_xact_lock(197011, 5)", &[])?;
    let group = tx
        .query_opt(
            "SELECT release_id, desired_count FROM vmotter.worker_group
         WHERE id=$1 AND project_id=$2 AND template_id IS NOT NULL AND retired_at IS NULL AND retirement_requested_at IS NULL FOR UPDATE",
            &[&name,&project],
        )?
        .context("configure the worker group and VM template first")?;
    if let Some(existing) = active(&mut tx)? {
        ensure!(
            existing.group_id == name && existing.target_release == target,
            "another worker update is already active"
        );
        return Ok(existing);
    }
    let source: String = group.get(0);
    let desired: i32 = group.get(1);
    ensure!(desired > 0, "the worker group is empty");
    let row = tx.query_one(
        "SELECT count(*), coalesce(bool_and(status = 'succeeded' AND worker_node_ready
         AND worker_node_uid IS NOT NULL AND worker_release_id = $1), false)
         FROM vmotter.jobs WHERE worker_group_id=$2 AND deletion_state IS NULL",
        &[&source, &name],
    )?;
    ensure!(
        row.get::<_, i64>(0) == i64::from(desired) && row.get::<_, bool>(1),
        "all existing workers must be ready before an update"
    );
    let stages = worker_releases::rollout_stages(catalog, &source, target)?;
    ensure!(
        !stages.is_empty(),
        "the worker group already uses that release"
    );
    let run = tx.query_one(
        "INSERT INTO vmotter.worker_rollouts (id, target_release, releases, group_id, message)
         VALUES ($1, $2, $3, $4, 'Waiting for compatible Kubernetes API') RETURNING *",
        &[&Uuid::new_v4(), &target, &stages, &name],
    )?;
    tx.commit()?;
    Ok(Rollout::from(run))
}

/// Plans at most one extra VM while the group row is locked.
pub(crate) fn advance(catalog: &Catalog, server: &str, approved_vpcs: &std::collections::BTreeSet<Uuid>) -> Result<()> {
    let mut db = crate::storage::connect()?;
    let mut tx = db.transaction()?;
    let Some(group) = tx.query_opt(
        "SELECT g.template_id,g.vcpus,g.memory_mib,g.root_disk_gib,g.data_disk_gib,g.subnet_id,g.subnet_worker,g.project_id,s.vpc_id
         FROM vmotter.worker_group g LEFT JOIN vmotter.subnets s ON s.id=g.subnet_id
         WHERE g.id=(SELECT group_id FROM vmotter.worker_rollouts WHERE NOT completed) FOR UPDATE OF g",
        &[],
    )?
    else {
        return Ok(());
    };
    let Some(run) = active(&mut tx)? else {
        return Ok(());
    };
    let project: String = group.get(7);
    if project != jobs::DEFAULT_PROJECT && !group.get::<_,Option<Uuid>>(8).is_some_and(|vpc| approved_vpcs.contains(&vpc)) {
        tx.execute("UPDATE vmotter.worker_rollouts SET message=$2 WHERE id=$1", &[&run.id, &WAIT_APPROVAL])?;
        tx.commit()?;
        return Ok(());
    }
    let release_id = run
        .releases
        .get(usize::try_from(run.stage)?)
        .context("missing rollout stage release")?;
    let release = catalog
        .get(release_id)
        .context("rollout release is unavailable")?;
    let pending = tx.query_opt(
        "SELECT old.deletion_state, old.deletion_error, new.worker_node_ready, new.error,
                new.worker_node_error, step.retirement_error,
                old.network_port_id IS NOT NULL AND old.deletion_state IN ('queued','running')
                    AND NOT EXISTS (SELECT 1 FROM vmotter.ready_deletions ready WHERE ready.id=old.id)
         FROM vmotter.worker_replacements step
         JOIN vmotter.jobs old ON old.id = step.old_job
         JOIN vmotter.jobs new ON new.id = step.new_job
         WHERE step.rollout_id = $1 AND NOT step.node_removed",
        &[&run.id],
    )?;
    let message = if let Some(pending) = pending {
        if let Some(error) = pending
            .get::<_, Option<String>>(3)
            .or_else(|| pending.get::<_, Option<String>>(4))
            .or_else(|| pending.get::<_, Option<String>>(1))
            .or_else(|| pending.get::<_, Option<String>>(5))
        {
            error
        } else if pending.get::<_, Option<String>>(0).as_deref() == Some("deleted") {
            WAIT_NODE_REMOVAL.to_owned()
        } else if pending.get::<_, Option<bool>>(6) == Some(true) {
            WAIT_EDGE_DRAIN.to_owned()
        } else if pending.get::<_, Option<String>>(0).is_some() {
            WAIT_WORKER_REMOVAL.to_owned()
        } else if pending.get::<_, bool>(2) {
            WAIT_WORKLOADS.to_owned()
        } else {
            WAIT_WORKER_JOIN.to_owned()
        }
    } else {
        let old = tx.query_opt(
            "SELECT id FROM vmotter.jobs WHERE worker_group_id=$2
             AND worker_release_id <> $1 AND deletion_state IS NULL ORDER BY created_at, id LIMIT 1",
            &[release_id, &run.group_id],
        )?;
        if let Some(old) = old {
            if !release.supports_server(server) {
                format!(
                    "Waiting for Kubernetes API compatible with {}",
                    release.kubernetes
                )
            } else {
                let template_id: Option<Uuid> = group.get(0);
                let vcpus = group
                    .get::<_, Option<i32>>(1)
                    .context("missing pinned worker CPU")?
                    .try_into()?;
                let memory_mib = group
                    .get::<_, Option<i32>>(2)
                    .context("missing pinned worker RAM")?
                    .try_into()?;
                let request = Uuid::new_v4();
                let subnet_host: Option<String> = group.get(6);
                let job = jobs::queue_sized_in(
                    &mut tx,
                    request,
                    subnet_host.as_deref(),
                    &crate::worker_group::node_name(request),
                    &release.image,
                    VmSize {
                        vcpus,
                        memory_mib,
                        root_disk_gib: group.get::<_, i32>(3).try_into()?,
                        data_disk_gib: group.get::<_, i32>(4).try_into()?,
                    },
                    LaunchOptions {
                        project_id: Some(project),
                        template_id,
                        worker_release_id: Some(release_id.clone()),
                        worker_group_id: Some(run.group_id.clone()),
                        subnet_id: group.get(5),
                        ..LaunchOptions::default()
                    },
                )?;
                tx.execute(
                    "INSERT INTO vmotter.worker_replacements (rollout_id, stage, old_job, new_job)
                     VALUES ($1, $2, $3, $4)",
                    &[&run.id, &run.stage, &old.get::<_, Uuid>(0), &job.id],
                )?;
                WAIT_VM.to_owned()
            }
        } else {
            let completed = usize::try_from(run.stage)? + 1 == run.releases.len();
            tx.execute(
                "UPDATE vmotter.worker_group SET release_id = $1 WHERE id=$2",
                &[release_id, &run.group_id],
            )?;
            tx.execute(
                "UPDATE vmotter.worker_rollouts SET completed = $2,
                 stage = CASE WHEN $2 THEN stage ELSE stage + 1 END, message = NULL WHERE id = $1",
                &[&run.id, &completed],
            )?;
            tx.commit()?;
            return Ok(());
        }
    };
    tx.execute(
        "UPDATE vmotter.worker_rollouts SET message = $2 WHERE id = $1",
        &[&run.id, &message],
    )?;
    tx.commit()?;
    Ok(())
}

pub(crate) fn pending_retirement(db: &mut postgres::Client) -> Result<Option<(jobs::Job, Uuid)>> {
    Ok(db
        .query_opt(
            "SELECT old.*, new.id AS replacement_job FROM vmotter.worker_replacements step
         JOIN vmotter.worker_rollouts run ON run.id = step.rollout_id
         JOIN vmotter.jobs old ON old.id = step.old_job
         JOIN vmotter.jobs new ON new.id = step.new_job
         WHERE NOT run.completed AND NOT step.node_removed
           AND (old.deletion_state = 'deleted'
                OR (old.deletion_state IS NULL AND new.worker_node_ready
                    AND new.status = 'succeeded' AND new.deletion_state IS NULL))",
            &[],
        )?
        .map(|row| {
            let replacement = row.get("replacement_job");
            (jobs::Job::from(row), replacement)
        }))
}

pub(crate) fn active_gateway_replacement() -> Result<Option<Uuid>> {
    Ok(crate::storage::connect()?.query_opt(
        "SELECT step.new_job FROM vmotter.worker_replacements step
         JOIN vmotter.worker_rollouts run ON run.id=step.rollout_id
         WHERE NOT run.completed AND NOT step.node_removed",
        &[],
    )?.map(|row| row.get(0)))
}

pub(crate) fn queue_retirement(
    db: &mut postgres::Client,
    job: &jobs::Job,
    old: Uuid,
    new: Uuid,
    verified: &[crate::edge::LoadBalancerHandoff],
    dedicated_gateways: &std::collections::BTreeMap<Uuid, String>,
) -> Result<()> {
    let mut tx = db.transaction()?;
    if let Some(previous_port) = job.network_port_id {
        let addresses = tx.query_one(
            "SELECT host(previous.address),host(replacement.address),s.vpc_id
             FROM vmotter.worker_replacements step
             JOIN vmotter.jobs new ON new.id=step.new_job
             JOIN vmotter.network_ports previous ON previous.id=$2
             JOIN vmotter.network_ports replacement ON replacement.id=new.network_port_id
                AND replacement.subnet_id=previous.subnet_id
             JOIN vmotter.subnets s ON s.id=previous.subnet_id
             JOIN vmotter.vpcs v ON v.id=s.vpc_id AND v.project_id=new.project_id
             WHERE step.old_job=$1 AND NOT step.node_removed
                AND new.result->>'id'=$3 AND new.worker_node_ready AND new.project_id=$4
                AND new.worker_group_id IS NOT DISTINCT FROM $5::text
                AND new.status='succeeded' AND new.deletion_state IS NULL
                AND previous.withdrawn_at IS NULL AND previous.released_at IS NULL
                AND replacement.withdrawn_at IS NULL AND replacement.released_at IS NULL",
            &[&job.id, &previous_port, &new.to_string(), &job.project_id, &job.worker_group_id],
        ).context("The replacement has no current reservation in the previous worker's subnet")?;
        let generation: i64 = tx.query_one(
            "SELECT generation FROM vmotter.edge_policy
             WHERE id AND status->>'applied'='true' FOR UPDATE", &[],
        ).context("Waiting for Edge to apply the current Gateway policy")?.get(0);
        let snapshot = crate::gateway_publication::current(&mut tx, generation)?
            .context("Waiting for Edge to acknowledge the current Gateway policy")?;
        let dedicated_host = dedicated_gateways.get(&addresses.get(2)).map(String::as_str);
        let required = snapshot.replacement_hosts(
            addresses.get::<_, String>(0).parse()?,
            addresses.get::<_, String>(1).parse()?,
            dedicated_host,
            crate::clock::epoch_seconds()?,
        )?;
        tx.execute(
            "UPDATE vmotter.worker_replacements SET verified_gateway_hosts=$2
             WHERE old_job=$1 AND NOT node_removed",
            &[&job.id, &required],
        )?;
    }
    crate::edge::apply_handoffs(&mut tx, old, new, verified)?;
    // Preserve the verified routes if retirement is retried after the handoff.
    if !verified.is_empty() {
        let targets = serde_json::to_value(verified)?;
        tx.execute(
            "UPDATE vmotter.worker_replacements SET verified_handoffs = $2
             WHERE old_job = $1 AND NOT node_removed",
            &[&job.id, &targets],
        )?;
    }
    // Gateway targets come from worker state. Confirm a snapshot fetched after
    // this transaction even if the static Edge rules were already unchanged.
    let generation = crate::edge::retire_instance(&mut tx, old, job.network_port_id.is_some())?;
    let changed = tx.execute(
        "UPDATE vmotter.jobs SET deletion_state = 'queued', deletion_error = NULL, deletion_edge_generation = $2
         WHERE id = $1 AND worker_release_id IS NOT NULL AND deletion_state IS NULL",
        &[&job.id, &generation],
    )?;
    ensure!(
        changed == 1,
        "previous worker state changed before retirement"
    );
    tx.commit()?;
    Ok(())
}

pub(crate) fn replacement_for_removal(
    old: Uuid,
) -> Result<(jobs::Job, Vec<crate::edge::LoadBalancerHandoff>)> {
    let row = crate::storage::connect()?.query_one(
        "SELECT new.*, step.verified_handoffs FROM vmotter.worker_replacements step
         JOIN vmotter.worker_rollouts run ON run.id = step.rollout_id
         JOIN vmotter.jobs new ON new.id = step.new_job
         WHERE step.old_job = $1 AND NOT step.node_removed AND NOT run.completed
           AND new.status = 'succeeded' AND new.deletion_state IS NULL",
        &[&old],
    )?;
    let handoffs: serde_json::Value = row.get("verified_handoffs");
    Ok((jobs::Job::from(row), serde_json::from_value(handoffs)?))
}

pub(crate) fn record_retirement(
    db: &mut postgres::Client,
    id: Uuid,
    removed: bool,
    error: Option<&str>,
) -> Result<()> {
    db.execute(
        "UPDATE vmotter.worker_replacements SET node_removed = $2, retirement_error = $3
         WHERE old_job = $1 AND NOT node_removed",
        &[&id, &removed, &error],
    )?;
    Ok(())
}

pub(crate) fn resume(id: Uuid, project: &str) -> Result<bool> {
    let mut db = crate::storage::connect()?;
    let mut tx = db.transaction()?;
    let run = tx.query_opt(
        "SELECT r.id FROM vmotter.worker_rollouts r JOIN vmotter.worker_group g ON g.id=r.group_id
         WHERE r.id=$1 AND g.project_id=$2 AND NOT r.completed FOR UPDATE OF r",
        &[&id,&project],
    )?;
    if run.is_none() {
        return Ok(false);
    }
    tx.execute(
        "UPDATE vmotter.jobs SET status = 'queued', error = NULL
         WHERE status = 'failed' AND deletion_state IS NULL AND id IN (
            SELECT new_job FROM vmotter.worker_replacements WHERE rollout_id = $1 AND NOT node_removed
         )",
        &[&id],
    )?;
    tx.execute(
        "UPDATE vmotter.jobs SET deletion_state = 'queued', deletion_error = NULL
         WHERE deletion_state = 'failed' AND id IN (
            SELECT old_job FROM vmotter.worker_replacements WHERE rollout_id = $1 AND NOT node_removed
         )",
        &[&id],
    )?;
    tx.execute(
        "UPDATE vmotter.worker_replacements SET retirement_error = NULL
         WHERE rollout_id = $1 AND NOT node_removed",
        &[&id],
    )?;
    tx.commit()?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_status_survives_upgrades_for_all_accounts() {
        for account in [jobs::DEFAULT_PROJECT, "team"] {
            for message in [LEGACY_WAIT_APPROVAL, WAIT_APPROVAL] {
                let rollout = Rollout {
                    id: Uuid::new_v4(),
                    group_id: "workers".into(),
                    target_release: "next".into(),
                    releases: vec![],
                    stage: 0,
                    completed: false,
                    message: Some(message.into()),
                };
                assert_eq!(rollout.for_project(account).message.as_deref(), Some(WAIT_APPROVAL));
            }
        }
    }

    #[test]
    fn tenant_rollout_diagnostics_hide_infrastructure_details() {
        assert_eq!(project_message(WAIT_EDGE_DRAIN), WAIT_EDGE_DRAIN);
        let budget = crate::worker_cluster::DRAIN_BLOCKED;
        assert_eq!(project_message(budget), budget);
        assert_eq!(
            project_message("Waiting for Edge to route app.example.test to the replacement worker"),
            "Waiting for Edge to route traffic to the replacement worker"
        );
        assert_eq!(
            project_message("Waiting for local volume data migration: private-storage"),
            "Waiting for local volume data migration"
        );
        assert_eq!(
            project_message("SSH to 192.168.1.42 failed"),
            "Worker operation failed."
        );
    }
}
