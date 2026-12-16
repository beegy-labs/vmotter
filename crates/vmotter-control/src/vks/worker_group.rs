use crate::{
    jobs::{self, LaunchOptions},
    worker_releases::{Catalog, Release},
    worker_rollout,
};
use anyhow::Result;
use postgres::Client;
use serde::Serialize;
use std::collections::BTreeMap;
use uuid::Uuid;
use vmotter_worker::VmSize;

pub(crate) fn node_name(request: Uuid) -> String {
    // OpenYurt matches this name against the conversion Job's generated pod name.
    // Kubernetes keeps only 58 bytes of the prefix before adding a pod suffix.
    format!("w-{}", request.simple())
}

#[derive(Serialize)]
pub(crate) struct Group {
    pub(crate) release_id: String,
    desired_count: i32,
    template_id: Option<Uuid>,
    template_revision: Option<i32>,
    vcpus: Option<i32>,
    memory_mib: Option<i32>,
    root_disk_gib: i32,
    data_disk_gib: i32,
}

#[derive(Serialize)]
pub(crate) struct Status {
    pub(crate) group: Option<Group>,
    nodes: Vec<jobs::Job>,
}

pub(crate) fn status(name: &str) -> Result<Status> {
    let mut db = crate::storage::connect()?;
    let mut tx = db
        .build_transaction()
        .isolation_level(postgres::IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()?;
    let group = tx
        .query_opt(
            "SELECT release_id, desired_count, template_id, template_revision, vcpus, memory_mib, root_disk_gib, data_disk_gib FROM vmotter.worker_group WHERE id = $1",
            &[&name],
        )?
        .map(|row| Group {
            release_id: row.get(0),
            desired_count: row.get(1),
            template_id: row.get(2),
            template_revision: row.get(3),
            vcpus: row.get(4),
            memory_mib: row.get(5),
            root_disk_gib: row.get(6),
            data_disk_gib: row.get(7),
        });
    let nodes = tx
        .query(
            "SELECT * FROM vmotter.jobs WHERE worker_group_id = $1
         AND deletion_state IS DISTINCT FROM 'deleted' ORDER BY created_at, id",
            &[&name],
        )?
        .into_iter()
        .map(jobs::Job::from)
        .collect();
    tx.commit()?;
    Ok(Status { group, nodes })
}

pub(crate) fn list() -> Result<Vec<serde_json::Value>> {
    Ok(crate::storage::connect()?.query(
        "SELECT jsonb_build_object('name', g.id, 'id', g.resource_id, 'project_id', g.project_id, 'release_id', g.release_id, 'desired', g.desired_count,
          'ready', count(j.id) FILTER (WHERE j.worker_node_ready AND j.deletion_state IS NULL),
          'vcpus', g.vcpus, 'memory_mib', g.memory_mib)
         FROM vmotter.worker_group g LEFT JOIN vmotter.jobs j ON j.worker_group_id=g.id
         GROUP BY g.id ORDER BY g.id", &[])?.into_iter().map(|row| row.get(0)).collect())
}

pub(crate) fn set_desired(
    name: &str,
    create: bool,
    release_id: &str,
    image: &str,
    template_id: Uuid,
    template_revision: i32,
    desired_count: i32,
) -> Result<bool> {
    let mut db = crate::storage::connect()?;
    let mut tx = db.transaction()?;
    tx.query_one("SELECT pg_advisory_xact_lock(197011, 5)", &[])?;
    let existing = tx.query_opt(
        "SELECT id FROM vmotter.worker_group WHERE id = $1 FOR UPDATE",
        &[&name],
    )?;
    if create && existing.is_some() {
        return Ok(false);
    }
    if worker_rollout::active(&mut tx)?.is_some() {
        return Ok(false);
    }
    let changed = tx.execute(
        "UPDATE vmotter.worker_group SET desired_count = $4
         WHERE id = $5 AND release_id = $1 AND template_id = $2 AND template_revision = $3
           AND desired_count <= $4",
        &[
            &release_id,
            &template_id,
            &template_revision,
            &desired_count,
            &name,
        ],
    )?;
    if changed == 1 {
        tx.commit()?;
        return Ok(true);
    }
    let initialized = tx.execute(
        "INSERT INTO vmotter.worker_group (id, release_id, desired_count, template_id,
                                          template_revision, vcpus, memory_mib, root_disk_gib, data_disk_gib)
         SELECT $6, $1, $4, $2, $3, vcpus, memory_mib, root_disk_gib, data_disk_gib FROM vmotter.instance_templates
         WHERE id = $2 AND revision = $3 AND enabled AND image = $5
         ON CONFLICT (id) DO UPDATE SET
           desired_count = EXCLUDED.desired_count,
           template_id = EXCLUDED.template_id,
           template_revision = EXCLUDED.template_revision,
           vcpus = EXCLUDED.vcpus,
           memory_mib = EXCLUDED.memory_mib,
           root_disk_gib = EXCLUDED.root_disk_gib,
           data_disk_gib = EXCLUDED.data_disk_gib
         WHERE worker_group.release_id = EXCLUDED.release_id
           AND worker_group.desired_count <= EXCLUDED.desired_count
           AND worker_group.template_id IS NULL",
        &[
            &release_id,
            &template_id,
            &template_revision,
            &desired_count,
            &image,
            &name,
        ],
    )?;
    tx.commit()?;
    Ok(initialized == 1)
}

/// Queue one member while holding the group row lock. The job itself is the durable reservation.
pub(crate) fn reconcile(releases: &Catalog, supported: impl Fn(&Release) -> bool) -> Result<()> {
    let mut db = crate::storage::connect()?;
    let mut tx = db.transaction()?;
    if worker_rollout::active(&mut tx)?.is_some() {
        return Ok(());
    }
    let groups = tx.query(
        "SELECT release_id, desired_count, template_id, template_revision, vcpus, memory_mib,
                root_disk_gib, data_disk_gib, id FROM vmotter.worker_group ORDER BY id FOR UPDATE",
        &[],
    )?;
    for group in groups {
        let name: String = group.get(8);
        let release_id: String = group.get(0);
        let Some(release) = releases.get(&release_id) else {
            continue;
        };
        if !supported(release) {
            continue;
        }
        let row = tx.query_one(
            "SELECT count(*), coalesce(bool_or(status <> 'succeeded' OR NOT worker_node_ready), false)
             FROM vmotter.jobs WHERE worker_group_id = $1 AND deletion_state IS DISTINCT FROM 'deleted'",
            &[&name],
        )?;
        if row.get::<_, i64>(0) >= i64::from(group.get::<_, i32>(1)) || row.get::<_, bool>(1) {
            continue;
        }
        let (Some(template_id), Some(vcpus), Some(memory_mib)) = (
            group.get::<_, Option<Uuid>>(2),
            group.get::<_, Option<i32>>(4),
            group.get::<_, Option<i32>>(5),
        ) else {
            continue;
        };
        let request = Uuid::new_v4();
        jobs::queue_sized_in(
            &mut tx,
            request,
            None,
            &node_name(request),
            &release.image,
            VmSize {
                vcpus: vcpus.try_into()?,
                memory_mib: memory_mib.try_into()?,
                root_disk_gib: group.get::<_, i32>(6).try_into()?,
                data_disk_gib: group.get::<_, i32>(7).try_into()?,
            },
            LaunchOptions {
                worker_release_id: Some(release_id),
                worker_group_id: Some(name),
                template_id: Some(template_id),
                ..LaunchOptions::default()
            },
        )?;
        break;
    }
    tx.commit()?;
    Ok(())
}

pub(crate) fn placement_counts(db: &mut Client, job: Uuid) -> Result<BTreeMap<String, i64>> {
    Ok(db
        .query(
            "SELECT host, count(*) FROM vmotter.jobs
             WHERE worker_release_id IS NOT NULL AND status IN ('queued', 'running', 'succeeded')
               AND deletion_state IS NULL AND host <> $2
               AND id IS DISTINCT FROM (
                   SELECT old_job FROM vmotter.worker_replacements WHERE new_job = $1
               )
             GROUP BY host",
            &[&job, &jobs::UNASSIGNED_WORKER],
        )?
        .into_iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect())
}

pub(crate) fn provisioned() -> Result<Vec<jobs::Job>> {
    Ok(crate::storage::connect()?
        .query(
            "SELECT * FROM vmotter.jobs WHERE worker_release_id IS NOT NULL
         AND status = 'succeeded' AND deletion_state IS NULL ORDER BY created_at, id",
            &[],
        )?
        .into_iter()
        .map(jobs::Job::from)
        .collect())
}

pub(crate) fn record_membership(
    db: &mut postgres::Client,
    job: Uuid,
    uid: Option<&str>,
    ready: bool,
    error: Option<&str>,
) -> Result<()> {
    db.execute(
        "UPDATE vmotter.jobs SET worker_node_uid = coalesce(worker_node_uid, $2),
         worker_node_ready = $3, worker_node_error = $4 WHERE id = $1",
        &[&job, &uid, &ready, &error],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openyurt_conversion_pod_keeps_the_full_node_name() {
        let request = Uuid::new_v4();
        let name = node_name(request);
        let pod_prefix = format!("node-servant-conversion-{name}");
        assert!(pod_prefix.len() <= 58);
        assert_eq!(
            Uuid::parse_str(name.trim_start_matches("w-")).unwrap(),
            request
        );
    }
}
