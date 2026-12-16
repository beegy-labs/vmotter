use super::{App, ROLES};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path, time::Duration};
use uuid::Uuid;

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::web) struct Bindings {
    pub controller: Option<Binding>,
    pub edge: Option<Binding>,
    #[serde(default)]
    pub compute: BTreeMap<String, Binding>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::web) struct Binding {
    pub server_id: Uuid,
    pub binding_id: Uuid,
    #[serde(default)]
    pub dedicated: bool,
}

impl Bindings {
    pub(in crate::web) fn load(path: &Path) -> Result<Self> {
        Ok(serde_json::from_slice(&std::fs::read(path)?)?)
    }

    fn entries(&self) -> impl Iterator<Item = (&str, Binding, Option<&str>)> + '_ {
        self.controller
            .into_iter()
            .map(|binding| (ROLES[0], binding, None))
            .chain(
                self.edge
                    .filter(|binding| binding.dedicated)
                    .into_iter()
                    .map(|binding| (ROLES[1], binding, None)),
            )
            .chain(
                self.compute
                    .iter()
                    .map(|(name, binding)| (ROLES[2], *binding, Some(name.as_str()))),
            )
    }
}

pub(super) struct Observation {
    pub verified: Option<u64>,
    pub success: Option<u64>,
    pub failure: Option<u64>,
    pub version: Option<String>,
    pub policy_state: Option<String>,
}

impl Observation {
    pub(super) fn state(&self, now: u64, role: &str) -> &'static str {
        if self.failure.is_some() && self.failure >= self.success {
            return "failed";
        }
        match self.success {
            None => "collecting",
            Some(at) if now.saturating_sub(at) >= if role == "compute" { 120 } else { 90 } => {
                "stale"
            }
            Some(_) => "current",
        }
    }
}

pub(super) type Observations = BTreeMap<(String, String), Observation>;

pub(super) fn read(db: &mut postgres::Client, app: &App) -> Result<Observations> {
    let bindings: BTreeMap<_, _> = app
        .installation_bindings
        .entries()
        .filter(|(_, _, worker)| worker.is_none_or(|name| app.config.workers.contains_key(name)))
        .map(|(role, binding, worker)| ((binding.server_id, role), (binding.binding_id, worker)))
        .collect();
    if bindings.is_empty() {
        return Ok(BTreeMap::new());
    }
    let rows = db.query(
        "SELECT e.server_id,e.role,e.binding_id,h.worker_name,
         extract(epoch FROM e.verified_at)::bigint,extract(epoch FROM e.last_success_at)::bigint,
         extract(epoch FROM e.last_failure_at)::bigint,e.version,
         CASE WHEN e.role <> 'edge' THEN NULL WHEN e.policy_generation IS DISTINCT FROM p.generation
              THEN 'pending' WHEN p.status->>'applied'='true' THEN 'applied' ELSE 'failed' END
         FROM vmotter.installation_role_evidence e
         JOIN vmotter.physical_servers s ON s.id=e.server_id AND e.role=ANY(s.roles)
         LEFT JOIN vmotter.fleet_hosts h ON h.id=s.worker_id
         LEFT JOIN vmotter.edge_policy p ON p.id",
        &[],
    )?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let id: Uuid = row.get(0);
            let role: String = row.get(1);
            let (binding_id, worker) = bindings.get(&(id, role.as_str()))?;
            if row.get::<_, Uuid>(2) != *binding_id
                || (role == "compute" && row.get::<_, Option<&str>>(3) != *worker)
            {
                return None;
            }
            let epoch = |i| {
                row.get::<_, Option<i64>>(i)
                    .and_then(|at| u64::try_from(at).ok())
            };
            Some((
                (id.to_string(), role),
                Observation {
                    verified: epoch(4),
                    success: epoch(5),
                    failure: epoch(6),
                    version: row.get(7),
                    policy_state: row.get(8),
                },
            ))
        })
        .collect())
}

async fn record(
    binding: Binding,
    role: &'static str,
    worker: Option<String>,
    success: bool,
    generation: Option<i64>,
) {
    let result = tokio::task::spawn_blocking(move || {
        let mut db = crate::storage::connect()?;
        let version = (role == "controller").then_some(env!("CARGO_PKG_VERSION"));
        db.execute(
            "UPDATE vmotter.installation_role_evidence e SET
             verified_at=CASE WHEN $4 THEN coalesce(e.verified_at,statement_timestamp()) ELSE e.verified_at END,
             last_success_at=CASE WHEN $4 THEN statement_timestamp() ELSE e.last_success_at END,
             last_failure_at=CASE WHEN $4 THEN e.last_failure_at ELSE statement_timestamp() END,
             policy_generation=$5,version=coalesce($7,e.version)
             FROM vmotter.physical_servers s LEFT JOIN vmotter.fleet_hosts h ON h.id=s.worker_id
             WHERE e.server_id=$1 AND e.role=$2 AND e.binding_id=$3 AND s.id=e.server_id AND e.role=ANY(s.roles)
             AND ($6::text IS NULL OR h.worker_name=$6)
             AND ($5::bigint IS NULL OR EXISTS (SELECT 1 FROM vmotter.edge_policy WHERE id AND generation=$5))",
            &[&binding.server_id,&role,&binding.binding_id,&success,&generation,&worker,&version])?;
        Ok::<_, anyhow::Error>(())
    }).await;
    match result {
        Ok(Ok(())) => {}
        Ok(Err(error)) => eprintln!("Installation {role} observation: {error:#}"),
        Err(error) => eprintln!("Installation {role} observation task: {error}"),
    }
}

pub(in crate::web) async fn master_loop(app: App) {
    if let Some(binding) = app.installation_bindings.controller {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            record(binding, "controller", None, true, None).await;
        }
    }
}

pub(in crate::web) async fn record_compute(app: &App, worker: &str, success: bool) {
    if let Some(binding) = app.installation_bindings.compute.get(worker).copied() {
        record(binding, "compute", Some(worker.to_owned()), success, None).await;
    }
}

pub(in crate::web) async fn record_edge(app: &App, generation: i64) {
    if let Some(binding) = app
        .installation_bindings
        .edge
        .filter(|binding| binding.dedicated)
    {
        record(binding, "edge", None, true, Some(generation)).await;
    }
}
