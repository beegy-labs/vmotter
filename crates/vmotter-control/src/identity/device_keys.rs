use anyhow::{Context, Result};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
};
use postgres::Transaction;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

const MAX_KEYS: i64 = 32;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RegisterRequest {
    pub(crate) name: String,
    pub(crate) public_key: String,
}

#[derive(Serialize)]
pub(crate) struct Key {
    id: Uuid,
    name: String,
    fingerprint: String,
}

#[derive(Serialize)]
pub(crate) struct Settings {
    enabled: bool,
    keys: Vec<Key>,
    pending_instances: i64,
}

pub(crate) struct Snapshot {
    pub(crate) generation: i64,
    pub(crate) public_keys: Vec<String>,
}

pub(crate) struct Pending {
    pub(crate) job: Uuid,
    pub(crate) vm: Uuid,
    pub(crate) host_key: String,
}

pub(crate) enum RegisterOutcome {
    Saved,
    Duplicate,
    Full,
}

pub(crate) fn settings(project: &str, enabled: bool) -> Result<Settings> {
    let mut db = crate::storage::connect()?;
    let keys = db
        .query(
            "SELECT id, name, public_key FROM vmotter.ssh_device_keys
             WHERE project_id=$1 ORDER BY created_at, id",
            &[&project],
        )?
        .into_iter()
        .map(|row| {
            let public_key: String = row.get(2);
            let encoded = public_key
                .split_once(' ')
                .context("invalid stored SSH key")?
                .1;
            let bytes = STANDARD.decode(encoded)?;
            Ok(Key {
                id: row.get(0),
                name: row.get(1),
                fingerprint: format!("SHA256:{}", STANDARD_NO_PAD.encode(Sha256::digest(bytes))),
            })
        })
        .collect::<Result<_>>()?;
    let pending_instances = if project == crate::jobs::DEFAULT_PROJECT {
        db
        .query_one(
            "SELECT count(*) FROM vmotter.jobs j CROSS JOIN vmotter.ssh_device_key_state s
         WHERE s.id AND j.monitoring_slot IS NULL AND j.status = 'succeeded' AND j.deletion_state IS NULL
           AND j.project_id = $1 AND (j.network_port_id IS NULL OR j.worker_release_id IS NOT NULL)
           AND j.result ? 'ssh_host_key' AND j.ssh_device_keys_generation < s.generation",
            &[&project],
        )?
        .get(0)
    } else {
        0
    };
    Ok(Settings {
        enabled,
        keys,
        pending_instances,
    })
}

fn bump_generation(tx: &mut Transaction<'_>) -> Result<()> {
    tx.execute(
        "UPDATE vmotter.ssh_device_key_state SET generation = generation + 1 WHERE id",
        &[],
    )?;
    Ok(())
}

pub(crate) fn register(project: &str, name: &str, public_key: &str) -> Result<RegisterOutcome> {
    let mut db = crate::storage::connect()?;
    let mut tx = db.transaction()?;
    tx.query_one(
        "SELECT id FROM vmotter.projects WHERE id=$1 FOR UPDATE",
        &[&project],
    )?;
    let count: i64 = tx
        .query_one(
            "SELECT count(*) FROM vmotter.ssh_device_keys WHERE project_id=$1",
            &[&project],
        )?
        .get(0);
    if count >= MAX_KEYS {
        return Ok(RegisterOutcome::Full);
    }
    if tx.execute(
        "INSERT INTO vmotter.ssh_device_keys (id, name, public_key, project_id) VALUES ($1,$2,$3,$4)
         ON CONFLICT (project_id, public_key) DO NOTHING",
        &[&Uuid::new_v4(), &name, &public_key, &project],
    )? == 0
    {
        return Ok(RegisterOutcome::Duplicate);
    }
    if project == crate::jobs::DEFAULT_PROJECT {
        bump_generation(&mut tx)?;
    }
    tx.commit()?;
    Ok(RegisterOutcome::Saved)
}

pub(crate) fn remove(project: &str, id: Uuid) -> Result<bool> {
    let mut db = crate::storage::connect()?;
    let mut tx = db.transaction()?;
    tx.query_one(
        "SELECT id FROM vmotter.projects WHERE id=$1 FOR UPDATE",
        &[&project],
    )?;
    if tx.execute(
        "DELETE FROM vmotter.ssh_device_keys WHERE id=$1 AND project_id=$2",
        &[&id, &project],
    )? == 0
    {
        return Ok(false);
    }
    if project == crate::jobs::DEFAULT_PROJECT {
        bump_generation(&mut tx)?;
    }
    tx.commit()?;
    Ok(true)
}

pub(crate) fn snapshot() -> Result<Snapshot> {
    let row = crate::storage::connect()?.query_one(
        "SELECT generation, ARRAY(
           SELECT public_key FROM vmotter.ssh_device_keys WHERE project_id=$1 ORDER BY created_at, id
         ) FROM vmotter.ssh_device_key_state WHERE id",
        &[&crate::jobs::DEFAULT_PROJECT],
    )?;
    Ok(Snapshot {
        generation: row.get(0),
        public_keys: row.get(1),
    })
}

pub(crate) fn pending(generation: i64) -> Result<Vec<Pending>> {
    Ok(crate::storage::connect()?
        .query(
            "SELECT id, (result->>'id')::uuid, result->>'ssh_host_key'
         FROM vmotter.jobs
         WHERE monitoring_slot IS NULL AND status = 'succeeded' AND deletion_state IS NULL AND result ? 'ssh_host_key'
           AND ssh_device_keys_generation < $1 AND project_id = $2
           AND (network_port_id IS NULL OR worker_release_id IS NOT NULL)
         ORDER BY ssh_device_keys_attempted_at NULLS FIRST, created_at, id LIMIT 8",
            &[&generation, &crate::jobs::DEFAULT_PROJECT],
        )?
        .into_iter()
        .map(|row| Pending {
            job: row.get(0),
            vm: row.get(1),
            host_key: row.get(2),
        })
        .collect())
}

pub(crate) fn record_attempt(job: Uuid, applied: Option<i64>) -> Result<()> {
    crate::storage::connect()?.execute(
        "UPDATE vmotter.jobs SET ssh_device_keys_attempted_at = now(),
         ssh_device_keys_generation = greatest(ssh_device_keys_generation, $2)
         WHERE id = $1 AND deletion_state IS NULL AND project_id = $3",
        &[&job, &applied, &crate::jobs::DEFAULT_PROJECT],
    )?;
    Ok(())
}
