use anyhow::{Context, Result, ensure};
use postgres::{Client, Transaction};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, os::unix::fs::PermissionsExt, path::PathBuf, time::Duration};
use uuid::Uuid;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
    helper: PathBuf,
    #[serde(default)]
    pub(crate) accept_requests: bool,
    #[serde(default)]
    pub(crate) approved_vpcs: std::collections::BTreeSet<Uuid>,
    #[serde(default)]
    pub(crate) worker_subnets: std::collections::BTreeSet<Uuid>,
    #[serde(default)]
    worker_releases: BTreeMap<String, WorkerRelease>,
    #[serde(default)]
    pub(crate) control_plane_patches: std::collections::BTreeSet<String>,
    pub(crate) api_suffix: Option<String>,
    pub(crate) web_suffix: Option<String>,
    #[serde(default)]
    pub(crate) web_alias_edge_addresses: std::collections::BTreeSet<std::net::IpAddr>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkerRelease {
    image: String,
    image_sha256: String,
    kubernetes_version: String,
    #[serde(default = "enabled_by_default")]
    enabled: bool,
}

fn enabled_by_default() -> bool {
    true
}

impl Settings {
    pub(crate) fn register_worker_releases(&self, image_available: impl Fn(&str) -> bool) -> Result<()> {
        if self.worker_releases.is_empty() {
            return Ok(());
        }
        let mut db = crate::storage::connect()?;
        let mut tx = db.transaction()?;
        for (id, release) in &self.worker_releases {
            ensure!(
                id.len()<=63 && id.starts_with(|c: char| c.is_ascii_alphanumeric())
                    && id.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c==b'-'),
                "invalid managed VKS worker release identifier"
            );
            ensure!(!release.enabled || image_available(&release.image),
                "managed VKS worker release {id} has no compatible configured host image");
            let registered = tx.execute(
                "INSERT INTO vmotter.vks_worker_releases(id,image,image_sha256,kubernetes_version,enabled)
                 VALUES ($1,$2,$3,$4,$5) ON CONFLICT (id) DO UPDATE SET enabled=excluded.enabled
                 WHERE (vks_worker_releases.image,vks_worker_releases.image_sha256,vks_worker_releases.kubernetes_version)
                     =(excluded.image,excluded.image_sha256,excluded.kubernetes_version)",
                &[&id,&release.image,&release.image_sha256,&release.kubernetes_version,&release.enabled],
            )?;
            ensure!(registered==1,"managed VKS worker release {id} is immutable; choose a new identifier");
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            !self.accept_requests || !self.approved_vpcs.is_empty(),
            "VKS create requires at least one approved VPC"
        );
        ensure!(
            self.helper.is_absolute(),
            "VKS requires an absolute helper path"
        );
        ensure!(
            self.api_suffix.as_ref().is_none_or(|suffix| {
                suffix == &suffix.to_ascii_lowercase()
                    && suffix.contains('.')
                    && vmotter_edge::valid_hostname(&format!(
                        "vks-00000000000000000000000000000000.{suffix}"
                    ))
            }),
            "invalid managed VKS API suffix"
        );
        ensure!(
            self.web_suffix.as_ref().is_none_or(|suffix| {
                suffix == &suffix.to_ascii_lowercase() && suffix.contains('.')
                    && vmotter_edge::valid_hostname(&format!("vks-00000000000000000000000000000000.{suffix}"))
                    && self.api_suffix.as_ref().is_some_and(|api| {
                        api != suffix && !api.ends_with(&format!(".{suffix}"))
                            && !suffix.ends_with(&format!(".{api}"))
                    })
            }),
            "managed VKS web routing requires a distinct DNS suffix and a configured API suffix"
        );
        ensure!(
            self.web_alias_edge_addresses.is_empty()
                || (self.web_suffix.is_some() && !self.worker_subnets.is_empty()
                    && PathBuf::from("/usr/bin/dig").is_file()
                    && self.web_alias_edge_addresses.iter().all(|addr| match addr {
                        std::net::IpAddr::V4(ip) => !ip.is_private() && !ip.is_loopback()
                            && !ip.is_link_local() && !ip.is_unspecified() && !ip.is_multicast()
                            && !ip.is_broadcast() && !ip.is_documentation(),
                        std::net::IpAddr::V6(_) => false,
                    })),
            "VKS web aliases require dig, approved worker subnets and public IPv4 Edge addresses",
        );
        let metadata = self
            .helper
            .metadata()
            .context("read managed VKS helper metadata")?;
        ensure!(
            metadata.is_file()
                && metadata.permissions().mode() & 0o111 != 0
                && metadata.permissions().mode() & 0o022 == 0,
            "VKS helper must be an executable that group and other users cannot modify"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Apply,
    Inspect,
}

#[derive(Serialize)]
struct Work {
    operation_id: Uuid,
    cluster_id: Uuid,
    project_id: String,
    generation: i64,
    vpc_id: Uuid,
    host_id: Uuid,
    machine_id: Uuid,
    management_address: String,
    host_key_fingerprint: String,
    kubernetes_version: String,
    host_revision: i64,
    phase: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    api_hostname: Option<String>,
    attempt: i32,
    mode: Mode,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Complete,
    Pending,
    Blocked,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    operation_id: Uuid,
    cluster_id: Uuid,
    generation: i64,
    machine_id: Uuid,
    host_key_fingerprint: String,
    phase: String,
    outcome: Outcome,
    ca_fingerprint: Option<String>,
    api_hostname: Option<String>,
}

fn is_fingerprint(value: &str) -> bool {
    value.strip_prefix("SHA256:").is_some_and(|value| {
        value.len() == 43
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"+/".contains(&b))
    })
}

fn check_receipt(work: &Work, receipt: &Receipt) -> bool {
    receipt.operation_id == work.operation_id
        && receipt.cluster_id == work.cluster_id
        && receipt.generation == work.generation
        && receipt.machine_id == work.machine_id
        && receipt.host_key_fingerprint == work.host_key_fingerprint
        && receipt.phase == work.phase
        && (work.phase != "verify"
            || receipt.outcome != Outcome::Complete
            || receipt
                .ca_fingerprint
                .as_deref()
                .is_some_and(is_fingerprint)
                && receipt.api_hostname == work.api_hostname)
}

// Keep the session advisory lock during helper execution. An expired mutation
// is only inspected. It may still be running on the remote machine.
fn claim(tx: &mut Transaction<'_>, token: Uuid) -> Result<Option<Work>> {
    let row = tx.query_opt(
        "SELECT op.id,op.cluster_id,op.project_id,op.generation,op.phase,op.state,
                h.id,h.machine_id,host(h.management_address),h.host_key_fingerprint,c.kubernetes_version,h.revision,op.attempts,c.vpc_id,c.api_hostname
         FROM vmotter.vks_cluster_operations op
         JOIN vmotter.vks_clusters c ON c.id=op.cluster_id AND c.project_id=op.project_id
         JOIN vmotter.vks_control_plane_reservations r ON r.cluster_id=c.id
         JOIN vmotter.vks_control_plane_hosts h ON h.id=r.host_id
         WHERE op.kind='create' AND c.kind='managed' AND c.generation=op.generation AND c.desired_state='present'
           AND op.retry_after<=now() AND (op.state='queued' OR (op.state='running' AND op.lease_until<=now()))
           AND h.state='eligible'
           AND (op.execution_host_revision=h.revision OR
                (op.execution_host_revision IS NULL AND h.verified_at>now()-interval '24 hours'))
         ORDER BY op.created_at,op.id LIMIT 1 FOR UPDATE OF op,c,h SKIP LOCKED",
        &[],
    )?;
    let Some(row) = row else { return Ok(None) };
    let work = Work {
        operation_id: row.get(0),
        cluster_id: row.get(1),
        project_id: row.get(2),
        generation: row.get(3),
        phase: row.get(4),
        mode: if row.get::<_, String>(5) == "running" {
            Mode::Inspect
        } else {
            Mode::Apply
        },
        host_id: row.get(6),
        machine_id: row.get(7),
        management_address: row.get(8),
        host_key_fingerprint: row.get(9),
        kubernetes_version: row.get(10),
        host_revision: row.get(11),
        vpc_id: row.get(13),
        api_hostname: row.get(14),
        attempt: row
            .get::<_, i32>(12)
            .checked_add(1)
            .context("VKS attempt counter exhausted")?,
    };
    tx.execute(
        "UPDATE vmotter.vks_cluster_operations SET state='running',lease_token=$2,
             lease_until=now()+interval '6 minutes',execution_host_revision=$3,attempts=attempts+1,updated_at=now()
         WHERE id=$1",
        &[&work.operation_id,&token,&work.host_revision],
    )?;
    tx.execute(
        "UPDATE vmotter.vks_operation_attempts SET ended_at=now(),result='lease_expired'
         WHERE operation_id=$1 AND ended_at IS NULL",
        &[&work.operation_id],
    )?;
    let mode = if work.mode == Mode::Apply {
        "apply"
    } else {
        "inspect"
    };
    tx.execute(
        "INSERT INTO vmotter.vks_operation_attempts(operation_id,attempt,phase,mode,host_revision)
         VALUES ($1,$2,$3,$4,$5)",
        &[
            &work.operation_id,
            &work.attempt,
            &work.phase,
            &mode,
            &work.host_revision,
        ],
    )?;
    tx.execute("UPDATE vmotter.vks_clusters SET observed_state='provisioning' WHERE id=$1 AND observed_state='unknown'",
        &[&work.cluster_id])?;
    Ok(Some(work))
}

fn finish(db: &mut Client, work: &Work, token: Uuid, receipt: Option<Receipt>) -> Result<bool> {
    let mut tx = db.transaction()?;
    if tx
        .query_opt(
            "SELECT op.id FROM vmotter.vks_cluster_operations op
         JOIN vmotter.vks_clusters c ON c.id=op.cluster_id AND c.project_id=op.project_id
         JOIN vmotter.vks_control_plane_reservations r ON r.cluster_id=c.id
         JOIN vmotter.vks_control_plane_hosts h ON h.id=r.host_id
         WHERE op.id=$1 AND op.phase=$2 AND op.lease_token=$3 AND op.lease_until>now()
           AND c.desired_state='present' AND c.generation=op.generation AND c.generation=$4
           AND h.id=$5 AND h.revision=$6 AND h.state='eligible'
         FOR UPDATE OF op,c,h",
            &[
                &work.operation_id,
                &work.phase,
                &token,
                &work.generation,
                &work.host_id,
                &work.host_revision,
            ],
        )?
        .is_none()
    {
        return Ok(false);
    }

    let receipt = receipt.filter(|r| check_receipt(work, r));
    let (phase, state, failure) = match receipt.as_ref().map(|r| r.outcome) {
        Some(Outcome::Complete) => match work.phase.as_str() {
            "preflight" => ("bootstrap", "queued", None),
            "bootstrap" => ("verify", "queued", None),
            "verify" => ("complete", "succeeded", None),
            _ => anyhow::bail!("invalid active VKS phase"),
        },
        Some(Outcome::Blocked) => (work.phase.as_str(), "failed", Some("helper_blocked")),
        Some(Outcome::Pending) | None => {
            (work.phase.as_str(), "running", Some("inspection_required"))
        }
    };
    tx.execute(
        "UPDATE vmotter.vks_cluster_operations SET phase=$2,state=$3,failure_code=$4,updated_at=now(),
            retry_after=CASE WHEN $3='running' THEN now()+interval '30 seconds' ELSE now() END,
            lease_until=CASE WHEN $3='running' THEN now() ELSE NULL END,lease_token=NULL
         WHERE id=$1",
        &[&work.operation_id,&phase,&state,&failure],
    )?;
    let result = match state {
        "running" => "inspection_required",
        "failed" => "blocked",
        _ => "complete",
    };
    tx.execute(
        "UPDATE vmotter.vks_operation_attempts SET ended_at=now(),result=$3
         WHERE operation_id=$1 AND attempt=$2",
        &[&work.operation_id, &work.attempt, &result],
    )?;
    if state == "succeeded" {
        let ca = receipt.and_then(|r| r.ca_fingerprint);
        tx.execute(
            "UPDATE vmotter.vks_clusters SET observed_state='ready',observed_at=now(),control_plane_ca_fingerprint=$2,
                api_tls_generation=CASE WHEN api_hostname IS NOT NULL THEN generation END
             WHERE id=$1",
            &[&work.cluster_id,&ca],
        )?;
        tx.execute("UPDATE vmotter.vks_quota_claims SET state='in_use' WHERE cluster_id=$1 AND state='reserved'",
            &[&work.cluster_id])?;
    } else if state == "failed" {
        tx.execute("UPDATE vmotter.vks_clusters SET observed_state='degraded',observed_at=now() WHERE id=$1",
            &[&work.cluster_id])?;
    }
    tx.commit()?;
    Ok(true)
}

async fn helper(settings: &Settings, work: &Work) -> Result<Receipt> {
    exchange(settings, work).await
}

pub(crate) async fn exchange<T: Serialize, R: serde::de::DeserializeOwned>(
    settings: &Settings,
    work: &T,
) -> Result<R> {
    exchange_with_timeout(settings,work,Duration::from_secs(300)).await
}

pub(crate) async fn exchange_with_timeout<T: Serialize, R: serde::de::DeserializeOwned>(
    settings: &Settings,
    work: &T,
    deadline: Duration,
) -> Result<R> {
    use std::process::Stdio;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    settings.validate()?;
    let mut child = tokio::process::Command::new(&settings.helper)
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut input = child.stdin.take().context("open VKS helper input")?;
    let mut output = child
        .stdout
        .take()
        .context("open VKS helper output")?
        .take(16385);
    let payload = serde_json::to_vec(work)?;
    tokio::time::timeout(deadline, async {
        input.write_all(&payload).await?;
        input.shutdown().await?;
        drop(input);

        let mut data = Vec::new();
        output.read_to_end(&mut data).await?;
        ensure!(
            data.len() <= 16384,
            "VKS helper receipt exceeds output limit"
        );
        ensure!(
            child.wait().await?.success(),
            "VKS helper exited unsuccessfully"
        );
        serde_json::from_slice(&data).context("invalid VKS helper receipt")
    })
    .await
    .context("VKS helper timeout")?
}

pub(crate) fn execution_tick(settings: &Settings, runtime: &tokio::runtime::Handle) -> Result<()> {
    let mut db = crate::storage::connect()?;
    if !db
        .query_one("SELECT pg_try_advisory_lock(197011, 6)", &[])?
        .get::<_, bool>(0)
    {
        return Ok(());
    }
    let mut tx = db.transaction()?;
    let token = Uuid::new_v4();
    let work = claim(&mut tx, token)?;
    tx.commit()?;
    if let Some(work) = work {
        let receipt = runtime.block_on(helper(settings, &work)).ok();
        finish(&mut db, &work, token, receipt)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn take(db: &mut Client) -> Result<(Work, Uuid)> {
        let mut tx = db.transaction()?;
        let token = Uuid::new_v4();
        let work = claim(&mut tx, token)?.context("expected VKS work")?;
        tx.commit()?;
        Ok((work, token))
    }

    fn receipt(work: &Work) -> Receipt {
        Receipt {
            operation_id: work.operation_id,
            cluster_id: work.cluster_id,
            generation: work.generation,
            machine_id: work.machine_id,
            host_key_fingerprint: work.host_key_fingerprint.clone(),
            phase: work.phase.clone(),
            outcome: Outcome::Complete,
            ca_fingerprint: (work.phase == "verify").then(|| format!("SHA256:{}", "b".repeat(43))),
            api_hostname: work.api_hostname.clone(),
        }
    }

    #[tokio::test]
    async fn executor_helper_receives_work_and_returns_a_matching_receipt() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let executable = dir.path().join("helper");
        // A local fixture implements the helper protocol without contacting a host.
        let settings = Settings {
            helper: executable,
            accept_requests: false,
            approved_vpcs: Default::default(),
            worker_releases: Default::default(),
            control_plane_patches: Default::default(),
            worker_subnets: Default::default(),
            api_suffix: None,
            web_suffix: None,
            web_alias_edge_addresses: Default::default(),
        };
        let work = Work {
            operation_id: Uuid::new_v4(),
            cluster_id: Uuid::new_v4(),
            project_id: "test".into(),
            generation: 1,
            vpc_id: Uuid::new_v4(),
            host_id: Uuid::new_v4(),
            machine_id: Uuid::new_v4(),
            management_address: "10.20.1.10".into(),
            host_key_fingerprint: format!("SHA256:{}", "a".repeat(43)),
            kubernetes_version: "1.38.0".into(),
            host_revision: 1,
            phase: "bootstrap".into(),
            api_hostname: None,
            attempt: 2,
            mode: Mode::Inspect,
        };
        std::fs::write(
            &settings.helper,
            r#"#!/bin/sh
/bin/cat > "$0.input" || exit 1
/bin/cat "$0.receipt"
"#,
        )?;
        std::fs::set_permissions(&settings.helper, std::fs::Permissions::from_mode(0o700))?;
        let fixed = serde_json::json!({
            "operation_id":work.operation_id,"cluster_id":work.cluster_id,
            "generation":work.generation,"machine_id":work.machine_id,
            "host_key_fingerprint":work.host_key_fingerprint,"phase":work.phase,
            "outcome":"complete",
        });
        std::fs::write(
            settings.helper.with_extension("receipt"),
            serde_json::to_vec(&fixed)?,
        )?;
        let parsed = helper(&settings, &work).await?;
        assert!(check_receipt(&work, &parsed));
        let output: serde_json::Value =
            serde_json::from_slice(&std::fs::read(settings.helper.with_extension("input"))?)?;
        assert_eq!(output, serde_json::to_value(&work)?);
        Ok(())
    }

    #[test]
    #[ignore = "requires an empty PostgreSQL database via VMOTTER_DATABASE_URL"]
    fn stale_vks_execution_recovers_by_inspection_without_reapplying_bootstrap() -> Result<()> {
        crate::storage::initialize()?;
        let mut db = crate::storage::connect()?;
        db.batch_execute(
            "INSERT INTO vmotter.projects(id,owner) VALUES ('alice','alice');
             INSERT INTO vmotter.users(username,password_hash) VALUES ('alice','test');
             INSERT INTO vmotter.project_members(project_id,user_id,role)
                 SELECT 'alice',id,'operator' FROM vmotter.users WHERE username='alice';
             INSERT INTO vmotter.network_regions(name) VALUES ('lab');
             INSERT INTO vmotter.network_zones(region_id,name) SELECT id,'zone' FROM vmotter.network_regions;
             INSERT INTO vmotter.vpcs(project_id,region_id,name) SELECT 'alice',id,'vpc' FROM vmotter.network_regions;
             INSERT INTO vmotter.subnets(vpc_id,zone_id,region_id,name,prefix,vni)
                 SELECT v.id,z.id,v.region_id,'subnet','172.30.1.0/24',4101
                 FROM vmotter.vpcs v JOIN vmotter.network_zones z USING (region_id);
             INSERT INTO vmotter.vks_control_plane_hosts(machine_id,management_address,host_key_fingerprint,region_id,zone_id,
                 kubernetes_version,state,registered_by,verified_by,verified_at,verification_reference)
                 SELECT gen_random_uuid(),'10.20.1.10','SHA256:'||repeat('a',43),z.region_id,z.id,
                        '1.38.0','eligible',u.id,u.id,now(),'test'
                 FROM vmotter.network_zones z CROSS JOIN vmotter.users u WHERE u.username='alice';",
        )?;
        let mut catalog: Settings = serde_json::from_value(serde_json::json!({
            "helper":"/unused-for-registration",
            "worker_releases":{
                "standard-138":{"image":"standard-138","image_sha256":"a".repeat(64),"kubernetes_version":"1.38.0"}
            }
        }))?;
        assert!(catalog.register_worker_releases(|_| false).is_err());
        catalog.register_worker_releases(|image| image=="standard-138")?;
        catalog.register_worker_releases(|image| image=="standard-138")?;
        catalog.worker_releases.get_mut("standard-138").unwrap().image_sha256 = "b".repeat(64);
        assert!(catalog.register_worker_releases(|_| true).is_err());
        let op = db.query_one(
            "SELECT admitted.cluster_id, admitted.operation_id FROM vmotter.vpcs v
             JOIN vmotter.users u ON u.username='alice'
             CROSS JOIN LATERAL vmotter.admit_vks_cluster(u.id,'alice','key','test',v.region_id,v.id,'1.38.0',NULL) admitted",
            &[],
        )?;
        let op_id: Uuid = op.get(1);
        let cluster_id: Uuid = op.get(0);
        let hostname = format!("vks-{}.api.example.net", cluster_id.simple());
        db.execute(
            "UPDATE vmotter.vks_clusters SET api_hostname=$2 WHERE id=$1",
            &[&cluster_id, &hostname],
        )?;
        let (preflight, token) = take(&mut db)?;
        assert_eq!(preflight.mode, Mode::Apply);
        assert_eq!(preflight.phase, "preflight");
        let mut alternate = crate::storage::connect()?;
        assert!(claim(&mut alternate.transaction()?, Uuid::new_v4())?.is_none());
        let mut blocked = receipt(&preflight);
        blocked.outcome = Outcome::Blocked;
        assert!(finish(&mut db,&preflight,token,Some(blocked))?);
        let actor: Uuid = db.query_one("SELECT id FROM vmotter.users WHERE username='alice'",&[])?.get(0);
        let retry = |db: &mut postgres::Client, attempt: i32| -> Result<bool> {
            Ok(db.query_one(
                "SELECT vmotter.retry_vks_preflight($1,'alice',$2,$3,1,$4)",
                &[&actor,&cluster_id,&op_id,&attempt],
            )?.get(0))
        };
        assert!(!retry(&mut db, preflight.attempt+1)?);
        assert!(retry(&mut db, preflight.attempt)?);
        assert!(retry(&mut alternate, preflight.attempt)?);
        assert_eq!(db.query_one("SELECT count(*) FROM vmotter.vks_preflight_retry_events",&[])?.get::<_,i64>(0),1);
        let (preflight, token) = take(&mut db)?;
        assert_eq!(preflight.phase,"preflight");
        assert!(finish(
            &mut db,
            &preflight,
            token,
            Some(receipt(&preflight))
        )?);

        let (bootstrap, old_token) = take(&mut db)?;
        assert_eq!(bootstrap.mode, Mode::Apply);
        assert_eq!(bootstrap.phase, "bootstrap");
        db.execute(
            "UPDATE vmotter.vks_cluster_operations SET lease_until=now()-interval '1s' WHERE id=$1",
            &[&op_id],
        )?;
        let (inspection, token) = take(&mut alternate)?;
        assert_eq!(inspection.mode, Mode::Inspect);
        assert_eq!(inspection.phase, "bootstrap");
        assert!(!finish(
            &mut db,
            &bootstrap,
            old_token,
            Some(receipt(&bootstrap))
        )?);
        let mut wrong = receipt(&inspection);
        wrong.host_key_fingerprint = format!("SHA256:{}", "c".repeat(43));
        assert!(finish(&mut db, &inspection, token, Some(wrong))?);
        assert!(claim(&mut alternate.transaction()?, Uuid::new_v4())?.is_none());
        db.execute(
            "UPDATE vmotter.vks_cluster_operations SET retry_after=now() WHERE id=$1",
            &[&op_id],
        )?;
        let (inspection, token) = take(&mut db)?;
        assert_eq!(inspection.mode, Mode::Inspect);
        assert!(finish(
            &mut db,
            &inspection,
            token,
            Some(receipt(&inspection))
        )?);

        let (verify, token) = take(&mut db)?;
        assert_eq!(verify.phase, "verify");
        let mut wrong_api = receipt(&verify);
        wrong_api.api_hostname = Some("wrong.api.example.net".into());
        assert!(!check_receipt(&verify, &wrong_api));
        assert!(finish(&mut db, &verify, token, Some(receipt(&verify)))?);
        let row = db.query_one(
            "SELECT op.state,op.phase,c.observed_state,c.control_plane_ca_fingerprint,c.api_tls_generation
             FROM vmotter.vks_cluster_operations op JOIN vmotter.vks_clusters c ON c.id=op.cluster_id
             WHERE op.id=$1", &[&op_id],
        )?;
        assert_eq!(row.get::<_, String>(0), "succeeded");
        assert_eq!(row.get::<_, String>(1), "complete");
        assert_eq!(row.get::<_, String>(2), "ready");
        assert_eq!(
            row.get::<_, String>(3),
            format!("SHA256:{}", "b".repeat(43))
        );
        assert_eq!(row.get::<_, i64>(4), 1);
        let attempts: Vec<String> = db.query(
            "SELECT result FROM vmotter.vks_operation_attempts WHERE operation_id=$1 ORDER BY attempt", &[&op_id],
        )?.into_iter().map(|row| row.get(0)).collect();
        assert_eq!(
            attempts,
            [
                "blocked",
                "complete",
                "lease_expired",
                "inspection_required",
                "complete",
                "complete"
            ]
        );
        assert_eq!(
            db.query_one(
                "SELECT count(*) FROM vmotter.vks_quota_claims WHERE state='in_use'",
                &[]
            )?
            .get::<_, i64>(0),
            6
        );
        db.execute(
            "INSERT INTO vmotter.vks_control_plane_hosts(machine_id,management_address,host_key_fingerprint,region_id,zone_id,
                kubernetes_version,state,registered_by,verified_by,verified_at,verification_reference)
             SELECT gen_random_uuid(),'10.20.1.11',host_key_fingerprint,region_id,zone_id,
                    kubernetes_version,state,registered_by,verified_by,verified_at,verification_reference
             FROM vmotter.vks_control_plane_hosts WHERE id=$1", &[&verify.host_id],
        )?;
        db.query_one(
            "SELECT admitted.cluster_id FROM vmotter.vpcs v JOIN vmotter.users u ON u.username='alice'
             CROSS JOIN LATERAL vmotter.admit_vks_cluster(u.id,'alice','second','test',v.region_id,v.id,'1.38.0',NULL) admitted",
            &[],
        )?;
        let (quarantined, token) = take(&mut db)?;
        db.execute("UPDATE vmotter.vks_control_plane_hosts SET state='quarantined',revision=revision+1 WHERE id=$1",
            &[&quarantined.host_id])?;
        assert!(!finish(
            &mut db,
            &quarantined,
            token,
            Some(receipt(&quarantined))
        )?);
        assert_eq!(db.query_one(
            "SELECT count(*) FROM vmotter.vks_quota_claims WHERE cluster_id=$1 AND state='reserved'",
            &[&quarantined.cluster_id],
        )?.get::<_,i64>(0),6);
        Ok(())
    }
}
