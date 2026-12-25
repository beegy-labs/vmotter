use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Settings {
    pub(super) storage_image: String,
    pub(super) gateway_image: String,
    max_vms: i32,
    pub(super) deployment: Option<Deployment>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Deployment {
    command: PathBuf,
    #[serde(default)]
    manage_logs: bool,
    pub(super) ssh_public_key: String,
}

impl Settings {
    pub(super) fn validate(&self, config: &Config) -> Result<()> {
        ensure!(self.max_vms > 0, "monitoring.max_vms must be positive");
        ensure!(config.dns.is_some(), "monitoring requires private DNS");
        ensure!(
            self.storage_image != self.gateway_image
                && [&self.storage_image, &self.gateway_image]
                    .iter()
                    .all(|image| {
                        !worker_image(config, image)
                            && config.workers.values().any(|worker| {
                                worker.network.is_some() && worker.images.contains_key(*image)
                            })
                    }),
            "configure distinct monitoring images on private-network workers"
        );
        if let Some(deployment) = &self.deployment {
            ensure!(
                deployment.command.is_absolute()
                    && deployment.command.is_file()
                    && config.ssh_user_ca.is_some(),
                "monitoring deployment requires an absolute command and managed SSH"
            );
            vmotter_worker::ed25519_key(&deployment.ssh_public_key)?;
        }
        Ok(())
    }

    pub(super) fn reserves(&self, image: &str) -> bool {
        self.storage_image == image || self.gateway_image == image
    }
}

#[derive(Deserialize)]
pub(super) struct Desired {
    vm_count: i32,
}

#[derive(Serialize)]
pub(super) struct Status {
    region: Option<String>,
    vm_count: i32,
    max_vms: i32,
    machines: Vec<Machine>,
    applied_vm_count: Option<i32>,
    deployment_error: Option<String>,
    deployment_configured: bool,
    manage_logs: bool,
    logs: LogPolicy,
    log_policy_requested: bool,
    applied_logs: Option<Value>,
}

#[derive(Serialize)]
struct Machine {
    slot: i32,
    role: &'static str,
    selected: bool,
    host: String,
    status: String,
    error: Option<String>,
    private_dns: String,
}

pub(super) async fn get_status(State(app): State<App>) -> Result<Json<Status>, ApiError> {
    task::spawn_blocking(move || status(&app.config))
        .await
        .map_err(internal)?
        .map(Json)
        .map_err(internal)
}

fn status(config: &Config) -> Result<Status> {
    let mut db = crate::storage::connect()?;
    let mut tx = db.transaction()?;
    let region = crate::networking::settings::locked_dns_region(&mut tx)?;
    let row = tx.query_opt(
        "SELECT vm_count, applied_vm_count, deployment_error, log_enabled, log_days, applied_manifest->'logs', log_policy_requested FROM vmotter.monitoring WHERE region = $1 FOR SHARE",
        &[&region],
    )?;
    let vm_count = row.as_ref().map_or(0, |row| row.get(0));
    let applied_vm_count = row.as_ref().and_then(|row| row.get(1));
    let logs = row.as_ref().map_or(
        LogPolicy {
            enabled: true,
            days: 3,
        },
        |r| LogPolicy {
            enabled: r.get(3),
            days: r.get(4),
        },
    );
    let applied_logs = row.as_ref().and_then(|r| r.get(5));
    let log_policy_requested = row.as_ref().is_some_and(|r| r.get(6));
    let deployment_error = row.and_then(|row| row.get(2));
    let mut machines = Vec::new();
    if let Some(dns) = &config.dns {
        for row in tx.query(
            "SELECT monitoring_slot, host, status, error, private_dns_label
             FROM vmotter.jobs WHERE dns_region = $1 AND monitoring_slot IS NOT NULL ORDER BY monitoring_slot",
            &[&region],
        )? {
            let slot = row.get(0);
            machines.push(Machine {
                slot,
                role: if slot == 1 { "Storage and gateway" } else { "Gateway" },
                selected: slot <= vm_count,
                host: row.get(1),
                status: row.get(2),
                error: row.get(3),
                private_dns: crate::dns::private_name(row.get(4), region.as_deref(), &dns.suffix),
            });
        }
    }
    tx.commit()?;
    Ok(Status {
        manage_logs: manages_logs(config),
        logs,
        log_policy_requested,
        applied_logs,
        region,
        vm_count,
        max_vms: config
            .monitoring
            .as_ref()
            .map_or(0, |settings| settings.max_vms),
        machines,
        applied_vm_count,
        deployment_error,
        deployment_configured: config
            .monitoring
            .as_ref()
            .is_some_and(|s| s.deployment.is_some()),
    })
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LogPolicy {
    enabled: bool,
    days: i32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LogChange {
    region: String,
    logs: LogPolicy,
}

fn manages_logs(config: &Config) -> bool {
    config
        .monitoring
        .as_ref()
        .and_then(|s| s.deployment.as_ref())
        .is_some_and(|d| d.manage_logs)
}

pub(super) async fn set_logs(
    State(app): State<App>,
    Json(change): Json<LogChange>,
) -> Result<Json<Status>, ApiError> {
    if !manages_logs(&app.config) || !(1..=30).contains(&change.logs.days) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Log management must be enabled and retention must be 1–30 days.",
        ));
    }
    if !task::spawn_blocking(move || save_logs(change))
        .await
        .map_err(internal)?
        .map_err(internal)?
    {
        return Err((
            StatusCode::CONFLICT,
            "Check the monitoring region and active gateways, then refresh and retry.",
        ));
    }
    get_status(State(app)).await
}

fn save_logs(change: LogChange) -> Result<bool> {
    let mut db = crate::storage::connect()?;
    let mut tx = db.transaction()?;
    if crate::networking::settings::locked_dns_region(&mut tx)?.as_ref() != Some(&change.region)
        || !tx
            .query_one("SELECT pg_try_advisory_xact_lock(197011, 27)", &[])?
            .get::<_, bool>(0)
    {
        return Ok(false);
    }
    let updated = tx.execute(
        "UPDATE vmotter.monitoring SET log_enabled=$2, log_days=$3, log_policy_requested=true
         WHERE region=$1 AND vm_count > 0",
        &[&change.region, &change.logs.enabled, &change.logs.days],
    )?;
    tx.commit()?;
    Ok(updated == 1)
}

pub(super) async fn set_desired(
    State(app): State<App>,
    Json(desired): Json<Desired>,
) -> Result<Json<Status>, ApiError> {
    let max = app
        .config
        .monitoring
        .as_ref()
        .map_or(0, |settings| settings.max_vms);
    if !(0..=max).contains(&desired.vm_count) {
        return Err((
            StatusCode::BAD_REQUEST,
            "Choose a monitoring VM count within the configured limit.",
        ));
    }
    let config = app.config.clone();
    let updated = task::spawn_blocking(move || save(&config, desired.vm_count))
        .await
        .map_err(internal)?
        .map_err(|error| {
            if error.is::<DeploymentInProgress>() {
                (StatusCode::CONFLICT, "A monitoring deployment is running. Refresh its status before changing the VM count.")
            } else {
                internal(error)
            }
        })?;
    if !updated {
        return Err((
            StatusCode::CONFLICT,
            "Set the default DNS region before configuring monitoring.",
        ));
    }
    get_status(State(app)).await
}

#[derive(Debug)]
struct DeploymentInProgress;

impl std::fmt::Display for DeploymentInProgress {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("monitoring deployment is running")
    }
}

impl std::error::Error for DeploymentInProgress {}

fn save(config: &Config, count: i32) -> Result<bool> {
    let mut db = crate::storage::connect()?;
    let mut tx = db.transaction()?;
    let region = crate::networking::settings::locked_dns_region(&mut tx)?;
    let Some(region) = region else {
        return Ok(count == 0);
    };
    let editable: bool = tx
        .query_one("SELECT pg_try_advisory_xact_lock_shared(197011, 27)", &[])?
        .get(0);
    if !editable {
        return Err(DeploymentInProgress.into());
    }
    tx.execute(
        "INSERT INTO vmotter.monitoring (region, vm_count) VALUES ($1, $2)
         ON CONFLICT (region) DO UPDATE SET vm_count = EXCLUDED.vm_count",
        &[&region, &count],
    )?;
    if let Some(settings) = &config.monitoring {
        for slot in 1..=count {
            if tx
                .query_opt(
                    "SELECT id FROM vmotter.jobs WHERE dns_region = $1 AND monitoring_slot = $2",
                    &[&region, &slot],
                )?
                .is_some()
            {
                continue;
            }
            let request_id = Uuid::new_v4();
            let name = format!("mon-{}", request_id.simple());
            let image = if slot == 1 {
                &settings.storage_image
            } else {
                &settings.gateway_image
            };
            jobs::queue_sized_in(
                &mut tx,
                request_id,
                None,
                &name,
                image,
                VmSize {
                    data_disk_gib: if slot == 1 { 64 } else { 4 },
                    ..VmSize::default()
                },
                jobs::LaunchOptions {
                    monitoring_slot: Some(slot),
                    ..Default::default()
                },
            )?;
        }
    }
    tx.commit()?;
    Ok(true)
}

pub(super) fn placement_counts(
    client: &mut postgres::Client,
    region: Option<&str>,
) -> Result<BTreeMap<String, i64>> {
    Ok(client
        .query(
            "SELECT host, count(*) FROM vmotter.jobs
         WHERE dns_region = $1 AND monitoring_slot IS NOT NULL
           AND host <> $2 GROUP BY host",
            &[&region, &jobs::UNASSIGNED_WORKER],
        )?
        .into_iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect())
}

pub(super) async fn reconcile(config: Arc<Config>) {
    let Some(deployment) = config
        .monitoring
        .as_ref()
        .and_then(|settings| settings.deployment.as_ref())
    else {
        return;
    };
    let command = deployment.command.clone();
    let runtime = runtime::Handle::current();
    if let Err(error) = task::spawn_blocking(move || apply(&config, &command, runtime))
        .await
        .map_err(anyhow::Error::from)
        .and_then(|result| result)
    {
        eprintln!("VMOtter monitoring deployment: {error:#}");
    }
}

fn apply(config: &Config, command: &FilePath, runtime: runtime::Handle) -> Result<()> {
    let mut db = crate::storage::connect()?;
    let region: Option<String> = db
        .query_one(
            "SELECT default_dns_region FROM vmotter.domain_settings WHERE id",
            &[],
        )?
        .get(0);
    let Some(region) = region else {
        return Ok(());
    };
    if !db
        .query_one("SELECT pg_try_advisory_lock(197011, 27)", &[])?
        .get::<_, bool>(0)
    {
        return Ok(());
    }
    let Some(state) = db.query_opt(
        "SELECT vm_count, applied_manifest, log_enabled, log_days, deployment_error IS NOT NULL, log_policy_requested FROM vmotter.monitoring WHERE region = $1",
        &[&region],
    )?
    else {
        return Ok(());
    };
    let count: i32 = state.get(0);
    let previous: Option<Value> = state.get(1);
    if count == 0 && previous.is_none() {
        return Ok(());
    }
    let dns = config
        .dns
        .as_ref()
        .context("monitoring requires private DNS")?;
    let mut machines = Vec::new();
    if count > 0 {
        let addresses = dns.active_addresses()?;
        for row in db.query(
            "SELECT monitoring_slot, private_dns_label, result FROM vmotter.jobs
             WHERE dns_region = $1 AND monitoring_slot <= $2 AND status = 'succeeded'
             ORDER BY monitoring_slot",
            &[&region, &count],
        )? {
            let guest: Value = row.get(2);
            let id = Uuid::parse_str(guest["id"].as_str().context("missing VM UUID")?)?;
            let Some(address) = addresses.get(&id) else {
                return Ok(());
            };
            let key = vmotter_worker::ed25519_key(
                guest["ssh_host_key"]
                    .as_str()
                    .context("monitoring guest has no SSH host key")?,
            )?;
            let slot: i32 = row.get(0);
            machines.push(serde_json::json!({
                "slot": slot, "id": id, "address": address, "ssh_host_key": key,
                "hostname": crate::dns::private_name(row.get(1), Some(&region), &dns.suffix),
            }));
        }
    }
    if machines.len() != count as usize {
        return Ok(());
    }
    let mut manifest = serde_json::json!({"region": region, "machines": machines});
    // Enabling the editor alone must not change an existing gateway's retention.
    // Keep policies already applied by a previous release on subsequent deploys.
    if count > 0
        && ((manages_logs(config) && state.get::<_, bool>(5))
            || previous
                .as_ref()
                .is_some_and(|old| old.get("logs").is_some()))
    {
        manifest["logs"] =
            serde_json::json!({"enabled":state.get::<_,bool>(2),"days":state.get::<_,i32>(3)});
    }
    if previous.as_ref() == Some(&manifest) && !state.get::<_, bool>(4) {
        return Ok(());
    }
    let input = tempfile::NamedTempFile::new()?;
    // A policy change on the same hosts needs no disk or package provisioning.
    let mut request = manifest.clone();
    if manifest.get("logs").is_some()
        && previous
            .as_ref()
            .is_some_and(|old| old["machines"] == manifest["machines"])
    {
        request["logs_only"] = Value::Bool(true);
        if !state.get::<_, bool>(4)
            && previous
                .as_ref()
                .is_some_and(|old| old["logs"]["days"] == manifest["logs"]["days"])
        {
            request["keep_log_ttl"] = Value::Bool(true);
        }
    }
    serde_json::to_writer(input.as_file(), &request)?;
    let result = runtime.block_on(async {
        timeout(
            Duration::from_secs(1800),
            Command::new(command)
                .arg(input.path())
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true)
                .status(),
        )
        .await
    });
    if matches!(result, Ok(Ok(status)) if status.success()) {
        db.execute(
            "UPDATE vmotter.monitoring SET applied_vm_count = $2, applied_manifest = $3,
             deployment_error = NULL WHERE region = $1",
            &[&region, &count, &manifest],
        )?;
    } else {
        db.execute(
            "UPDATE vmotter.monitoring SET deployment_error = $2 WHERE region = $1",
            &[
                &region,
                &"Deployment command failed. Check the deployment logs.",
            ],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn concurrent_updates_reuse_slots_and_preserve_storage() -> Result<()> {
        crate::storage::initialize()?;
        let mut db = crate::storage::connect()?;
        db.execute(
            "UPDATE vmotter.domain_settings SET default_dns_region = 'test-region' WHERE id",
            &[],
        )?;
        let config: Config = serde_json::from_value(serde_json::json!({
            "workers": {},
            "monitoring": { "storage_image": "monitor-storage", "gateway_image": "monitor-gateway", "max_vms": 3 },
            "dns": { "suffix": "example.net", "leases": "/tmp/leases", "hosts": "/tmp/hosts" }
        }))?;
        std::thread::scope(|scope| -> Result<()> {
            let first = scope.spawn(|| save(&config, 3));
            let second = scope.spawn(|| save(&config, 3));
            assert!(first.join().unwrap()?);
            assert!(second.join().unwrap()?);
            Ok(())
        })?;
        let initial = status(&config)?;
        assert_eq!(initial.machines.len(), 3);
        assert!(initial.logs.enabled);
        assert_eq!(initial.logs.days, 3);
        assert!(!initial.log_policy_requested);
        assert!(save_logs(LogChange {
            region: "test-region".into(),
            logs: LogPolicy {
                enabled: false,
                days: 2
            }
        })?);
        let changed = status(&config)?;
        assert!(!changed.logs.enabled);
        assert_eq!(changed.logs.days, 2);
        assert!(changed.log_policy_requested);
        assert!(changed.applied_logs.is_none());
        assert!(db.query_one(
            "SELECT bool_and(name ~ '^[a-z][a-z0-9-]{0,40}$') FROM vmotter.jobs WHERE monitoring_slot IS NOT NULL",
            &[],
        )?.get::<_, bool>(0));
        assert!(initial.machines.iter().all(|machine| machine.selected));
        let id: Uuid = db.query_one(
            "UPDATE vmotter.jobs SET status = 'succeeded', result = jsonb_build_object('id', id)
             WHERE monitoring_slot = 1 RETURNING id",
            &[],
        )?.get(0);
        assert!(!jobs::request_deletion(id, jobs::DEFAULT_PROJECT)?);
        assert!(jobs::list_instances()?.is_empty());
        assert!(jobs::dns_targets()?.is_empty());
        assert!(save(&config, 0)?);
        assert!(jobs::claim_next(false)?.is_none());
        assert!(
            status(&config)?
                .machines
                .iter()
                .all(|machine| !machine.selected)
        );
        assert!(save(&config, 2)?);
        let pending = jobs::claim_next(false)?.unwrap();
        assert_eq!(jobs::get(pending.id)?.unwrap().monitoring_slot, Some(2));
        assert_eq!(status(&config)?.machines.len(), 3);
        Ok(())
    }
}
