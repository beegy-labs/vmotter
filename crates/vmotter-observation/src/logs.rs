//! Serial console diagnostics transmitted as closed codes, without guest text.

use crate::{FUTURE_TOLERANCE_MS, Invalid, VERSION};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const MAX_LOG_RECORDS: usize = 250;
pub const LOG_RETENTION_MS: u64 = 3 * 86_400_000;

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    Boot,
    KernelPanic,
    FilesystemFailure,
    ProvisioningFailure,
    ServiceFailure,
    Suppressed,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SerialRecord {
    pub event_id: Uuid,
    pub observed_at_ms: u64,
    pub code: Code,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SerialBatch {
    pub version: u16,
    pub source_id: String,
    pub resource_id: Uuid,
    pub generation: u64,
    pub records: Vec<SerialRecord>,
}

impl SerialBatch {
    pub fn validate(&self, now: u64) -> Result<(), Invalid> {
        if self.records.len() > MAX_LOG_RECORDS {
            return Err(Invalid::Limit);
        }
        if self.version != VERSION
            || self.source_id.is_empty()
            || self.source_id.len() > 128
            || self.resource_id.is_nil()
            || self.generation == 0
            || self.records.is_empty()
            || self.records.iter().any(|record| {
                record.event_id.is_nil()
                    || record.observed_at_ms < now.saturating_sub(LOG_RETENTION_MS)
                    || record.observed_at_ms > now.saturating_add(FUTURE_TOLERANCE_MS)
            })
        {
            return Err(Invalid::Metadata);
        }
        if self.records.iter().any(|record| {
            record
                .text
                .as_ref()
                .is_some_and(|text| !safe_raw_text(text))
        }) {
            return Err(Invalid::Metadata);
        }
        Ok(())
    }
}

/// Reject credential-like console lines even when raw diagnostic collection is enabled.
pub fn safe_raw_text(value: &str) -> bool {
    if value.is_empty() || value.len() > 2048 || value.chars().any(char::is_control) {
        return false;
    }
    let lower = value.to_ascii_lowercase();
    if [
        "password",
        "passwd",
        "passphrase",
        "secret",
        "token",
        "authorization",
        "bearer",
        "credential",
        "private key",
        "api_key",
        "api-key",
        "ssh-rsa",
        "ssh-ed25519",
        "-----begin",
        "-----end",
        "ghp_",
        "gho_",
        "akia",
        "://",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
    {
        return false;
    }
    !value
        .split(|ch: char| !(ch.is_ascii_alphanumeric() || "-_+/=".contains(ch)))
        .any(|word| word.len() >= 32)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AccessApproval {
    pub request_id: Uuid,
    pub actor_id: Uuid,
    pub session_id: Uuid,
    pub permission_version: u64,
    pub installation_id: Uuid,
    pub project_id: Uuid,
    pub job_id: Uuid,
    pub resource_id: Uuid,
    pub generation: u64,
    pub from_ms: u64,
    pub to_ms: u64,
    pub before_ms: u64,
    pub before_event: Uuid,
    pub export: bool,
}
