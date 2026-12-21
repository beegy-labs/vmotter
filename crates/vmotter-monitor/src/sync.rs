use anyhow::{Context, Result, ensure};
use reqwest::Url;
use serde::Deserialize;
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::RwLock;
use uuid::Uuid;
use vmotter_monitor::client::ManagementClient;
pub use vmotter_observation::policy::Policy;

const MAX_SNAPSHOT_BYTES: usize = 16 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MasterSettings {
    origin: String,
    ca_certificate: PathBuf,
    identity: PathBuf,
    issuer: String,
    installation_id: Uuid,
}

pub struct PolicySync {
    pub issuer: String,
    installation_id: Uuid,
    endpoint: Url,
    client: ManagementClient,
    pub current: RwLock<Option<Arc<Policy>>>,
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

impl PolicySync {
    pub fn new(settings: MasterSettings) -> Result<Self> {
        let mut endpoint = Url::parse(&settings.origin).context("invalid Master origin")?;
        ensure!(
            endpoint.scheme() == "https"
                && endpoint.path() == "/"
                && endpoint.host().is_some()
                && endpoint.username().is_empty()
                && endpoint.password().is_none()
                && endpoint.fragment().is_none()
                && endpoint.query().is_none(),
            "use an HTTPS Master origin"
        );
        ensure!(
            !settings.installation_id.is_nil() && !settings.issuer.is_empty(),
            "missing Master identity"
        );
        endpoint.set_path("/api/internal/monitor/v1/state");
        let client = ManagementClient::new(settings.ca_certificate, settings.identity)?;
        Ok(Self {
            issuer: settings.issuer,
            installation_id: settings.installation_id,
            endpoint,
            client,
            current: RwLock::new(None),
        })
    }

    pub fn installation_id(&self) -> Uuid {
        self.installation_id
    }

    pub async fn approve_log_access(
        &self,
        approval: &vmotter_observation::logs::AccessApproval,
    ) -> Result<reqwest::StatusCode> {
        let mut endpoint = self.endpoint.clone();
        endpoint.set_path("/api/internal/monitor/v1/audit-access");
        Ok(self
            .client
            .current()?
            .post(endpoint)
            .json(approval)
            .send()
            .await?
            .status())
    }

    pub async fn journal(&self, after: i64) -> Result<Vec<vmotter_observation::journal::Entry>> {
        let mut endpoint = self.endpoint.clone();
        endpoint.set_path("/api/internal/monitor/v1/journal");
        endpoint
            .query_pairs_mut()
            .append_pair("after", &after.to_string());
        let mut response = self
            .client
            .current()?
            .get(endpoint)
            .send()
            .await?
            .error_for_status()?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                chunk.len() <= 256 * 1024 - bytes.len(),
                "Master journal response exceeds limit"
            );
            bytes.extend_from_slice(&chunk);
        }
        Ok(serde_json::from_slice(&bytes)?)
    }

    async fn refresh(&self) -> Result<()> {
        // Full snapshots can be swapped atomically and recover from a missed
        // revision. The endpoint supplies an explicit lifetime even at rest.
        let mut response = self
            .client
            .current()?
            .get(self.endpoint.clone())
            .send()
            .await?
            .error_for_status()?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                chunk.len() <= MAX_SNAPSHOT_BYTES - bytes.len(),
                "policy snapshot exceeds limit"
            );
            bytes.extend_from_slice(&chunk);
        }
        let policy: Policy =
            serde_json::from_slice(&bytes).context("invalid Monitor policy snapshot")?;
        ensure!(
            policy.snapshot.installation_id == self.installation_id,
            "policy installation mismatch"
        );
        ensure!(!policy.keys.is_empty(), "policy has no signing keys");
        ensure!(
            policy.snapshot.check_freshness(now_ms()).is_ok(),
            "expired policy"
        );
        let mut current = self.current.write().await;
        if let Some(old) = current.as_ref() {
            ensure!(
                policy.snapshot.revision >= old.snapshot.revision
                    && policy.snapshot.issued_at_ms >= old.snapshot.issued_at_ms,
                "policy revision went backwards"
            );
        }
        *current = Some(Arc::new(policy));
        Ok(())
    }

    pub async fn run(&self) {
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            if self.refresh().await.is_err() {
                eprintln!("Monitor policy refresh failed");
            }
        }
    }
}
