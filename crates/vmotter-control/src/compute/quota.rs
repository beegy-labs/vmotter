use anyhow::{Result, ensure};
use postgres::{GenericClient, Transaction};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use vmotter_worker::VmSize;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Limits {
    pub vm_limit: Option<i64>,
    pub vcpu_limit: Option<i64>,
    pub memory_mib_limit: Option<i64>,
    pub storage_gib_limit: Option<i64>,
}

#[derive(Serialize)]
pub(crate) struct Usage {
    instances: i64,
    vcpus: i64,
    memory_mib: i64,
    storage_gib: i64,
}

#[derive(Debug)]
pub(crate) struct Exceeded;

impl std::fmt::Display for Exceeded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "project compute quota exceeded")
    }
}

impl std::error::Error for Exceeded {}

pub(crate) fn usage(db: &mut impl GenericClient, project: &str) -> Result<Usage> {
    let row = db.query_one(
        "SELECT instances,vcpus,memory_mib,storage_gib FROM vmotter.project_compute_usage($1)",
        &[&project],
    )?;
    Ok(Usage {
        instances: row.get(0),
        vcpus: row.get(1),
        memory_mib: row.get(2),
        storage_gib: row.get(3),
    })
}

pub(crate) fn limits(db: &mut impl GenericClient, project: &str) -> Result<Limits> {
    let row = db.query_opt(
        "SELECT vm_limit,vcpu_limit,memory_mib_limit,storage_gib_limit FROM vmotter.project_compute_quotas WHERE project_id=$1",
        &[&project],
    )?;
    Ok(Limits {
        vm_limit: row.as_ref().and_then(|row| row.get(0)),
        vcpu_limit: row.as_ref().and_then(|row| row.get(1)),
        memory_mib_limit: row.as_ref().and_then(|row| row.get(2)),
        storage_gib_limit: row.as_ref().and_then(|row| row.get(3)),
    })
}

fn lock(tx: &mut Transaction<'_>, project: &str) -> Result<()> {
    ensure!(
        tx.query_opt(
            "SELECT id FROM vmotter.projects WHERE id=$1 FOR UPDATE",
            &[&project]
        )?
        .is_some(),
        "project does not exist"
    );
    Ok(())
}

pub(crate) fn reserve(
    tx: &mut Transaction<'_>,
    project: &str,
    request: Uuid,
    size: VmSize,
) -> Result<()> {
    lock(tx, project)?;
    let allowed: bool = tx
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM vmotter.jobs WHERE request_id=$1 AND project_id=$2)
                OR vmotter.compute_quota_allows($2,1,$3,$4,$5) IS NOT FALSE",
            &[
                &request,
                &project,
                &i64::from(size.vcpus),
                &i64::from(size.memory_mib),
                &(i64::from(size.root_disk_gib) + i64::from(size.data_disk_gib)),
            ],
        )?
        .get(0);
    if !allowed {
        return Err(Exceeded.into());
    }
    Ok(())
}

pub(crate) fn set(tx: &mut Transaction<'_>, project: &str, limits: Limits) -> Result<()> {
    lock(tx, project)?;
    ensure!(
        [
            limits.vm_limit,
            limits.vcpu_limit,
            limits.memory_mib_limit,
            limits.storage_gib_limit
        ]
        .into_iter()
        .flatten()
        .all(|limit| limit >= 0),
        "project limits must be nonnegative"
    );
    tx.execute(
        "INSERT INTO vmotter.project_compute_quotas
            (project_id,vm_limit,vcpu_limit,memory_mib_limit,storage_gib_limit)
         VALUES ($1,$2,$3,$4,$5)
         ON CONFLICT (project_id) DO UPDATE SET vm_limit=excluded.vm_limit,
            vcpu_limit=excluded.vcpu_limit,memory_mib_limit=excluded.memory_mib_limit,storage_gib_limit=excluded.storage_gib_limit",
        &[&project,&limits.vm_limit,&limits.vcpu_limit,&limits.memory_mib_limit,&limits.storage_gib_limit],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::{LaunchOptions, queue_sized_in};

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn compute_budget_distinguishes_no_policy_and_checks_every_dimension() -> Result<()> {
        crate::storage::initialize()?;
        let mut db = crate::storage::connect()?;
        fn check(
            db: &mut postgres::Client,
            count: i32,
            cpu: i64,
            ram: i64,
            disk: i64,
        ) -> Result<Option<bool>> {
            Ok(db
                .query_one(
                    "SELECT vmotter.compute_quota_allows('default',$1,$2,$3,$4)",
                    &[&count, &cpu, &ram, &disk],
                )?
                .get(0))
        }
        assert_eq!(check(&mut db, 1, 1, 1024, 24)?, None);
        db.execute(
            "INSERT INTO vmotter.project_compute_quotas(project_id,vm_limit,vcpu_limit,memory_mib_limit,storage_gib_limit)
             VALUES ('default',2,8,8192,248)",
            &[],
        )?;
        assert_eq!(check(&mut db, 2, 4, 4096, 124)?, Some(true));
        assert_eq!(check(&mut db, 3, 1, 1024, 24)?, Some(false));
        assert_eq!(check(&mut db, 2, 5, 4096, 124)?, Some(false));
        assert_eq!(check(&mut db, 2, 4, 5120, 124)?, Some(false));
        assert_eq!(check(&mut db, 2, 4, 4096, 125)?, Some(false));
        db.execute(
            "UPDATE vmotter.project_compute_quotas SET vm_limit=0 WHERE project_id='default'",
            &[],
        )?;
        assert_eq!(check(&mut db, 1, 1, 1024, 24)?, Some(false));
        Ok(())
    }

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn serializes_project_quota_and_allows_idempotent_requests() -> Result<()> {
        crate::storage::initialize()?;
        let mut db = crate::storage::connect()?;
        db.execute(
            "INSERT INTO vmotter.projects (id,owner) VALUES ('test','test-admin')",
            &[],
        )?;
        let mut tx = db.transaction()?;
        set(
            &mut tx,
            "test",
            Limits {
                vm_limit: Some(1),
                vcpu_limit: None,
                memory_mib_limit: None,
                storage_gib_limit: None,
            },
        )?;
        tx.commit()?;
        let requests = [Uuid::new_v4(), Uuid::new_v4()];
        let workers = requests.map(|request| {
            std::thread::spawn(move || -> Result<_> {
                let mut db = crate::storage::connect()?;
                let mut tx = db.transaction()?;
                queue_sized_in(
                    &mut tx,
                    request,
                    Some("node"),
                    "vm",
                    "ubuntu",
                    VmSize::default(),
                    LaunchOptions {
                        project_id: Some("test".into()),
                        ..Default::default()
                    },
                )?;
                tx.commit()?;
                Ok(request)
            })
        });
        let results = workers.map(|worker| worker.join().expect("quota transaction completed"));
        assert_eq!(
            results
                .iter()
                .filter(|result| result.as_ref().is_err_and(|error| error.is::<Exceeded>()))
                .count(),
            1
        );
        let request = results
            .into_iter()
            .find_map(Result::ok)
            .expect("one accepted request");
        let mut tx = db.transaction()?;
        let existing = queue_sized_in(
            &mut tx,
            request,
            Some("node"),
            "vm",
            "ubuntu",
            VmSize::default(),
            LaunchOptions {
                project_id: Some("test".into()),
                ..Default::default()
            },
        )?;
        tx.commit()?;
        assert_eq!(existing.project_id, "test");
        assert_eq!(usage(&mut db, "default")?.instances, 0);
        assert_eq!(usage(&mut db, "test")?.instances, 1);
        Ok(())
    }
}
