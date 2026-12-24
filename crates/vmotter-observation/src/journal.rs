//! Closed, structured events copied from the Master transaction journal.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const MAX_PAGE_BYTES: usize = 256 * 1024;
pub const MAX_PAGE_ENTRIES: i64 = 250;

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Event,
    Audit,
    Traffic,
    InstallationMetric,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Event => "event",
            Self::Audit => "audit",
            Self::Traffic => "traffic",
            Self::InstallationMetric => "installation_metric",
        }
    }
}

#[derive(Deserialize, Serialize)]
pub struct Entry {
    pub id: i64,
    pub kind: Kind,
    pub project_id: Option<Uuid>,
    pub resource_id: Uuid,
    pub action: String,
    pub occurred_at_ms: i64,
    pub data: Option<String>,
}
