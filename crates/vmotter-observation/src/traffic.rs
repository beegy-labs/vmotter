use crate::{Counter, Invalid, METRICS_RETENTION_MS, VERSION};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use uuid::Uuid;

#[derive(Clone, Copy, Deserialize, Serialize)]
pub struct TrafficRoute {
    pub from_minute_ms: u64,
    pub until_minute_ms: Option<u64>,
}

impl TrafficRoute {
    pub fn contains(&self, minute: u64) -> bool {
        self.from_minute_ms <= minute && self.until_minute_ms.is_none_or(|end| minute < end)
    }
}

#[derive(Serialize, Deserialize)]
pub struct TrafficTarget {
    pub project_id: Uuid,
    pub endpoints: Vec<String>,
    pub from_minute_ms: u64,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct TrafficFragment {
    pub event_id: Uuid,
    pub balancer_id: Uuid,
    pub hostname: String,
    pub minute_ms: u64,
    pub requests: Counter,
    pub errors_5xx: Counter,
    pub received_bytes: Counter,
    pub sent_bytes: Counter,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrafficBatch {
    pub version: u16,
    pub source_id: String,
    pub records: Vec<TrafficFragment>,
}

impl TrafficBatch {
    pub fn validate(&self, now: u64) -> Result<(), Invalid> {
        if self.records.len() > 250 {
            return Err(Invalid::Limit);
        }
        if self.version != VERSION
            || self.records.is_empty()
            || self.source_id.is_empty()
            || self.source_id.len() > 128
        {
            return Err(Invalid::Metadata);
        }
        let mut events = HashSet::new();
        for record in &self.records {
            if record.event_id.is_nil()
                || record.balancer_id.is_nil()
                || record.hostname.is_empty()
                || record.hostname.len() > 253
                || record.requests.0 == 0
                || record.errors_5xx.0 > record.requests.0
            {
                return Err(Invalid::Metadata);
            }
            if !record.minute_ms.is_multiple_of(60_000)
                || record.minute_ms.saturating_add(60_000) > now
                || record.minute_ms <= now.saturating_sub(METRICS_RETENTION_MS)
            {
                return Err(Invalid::Timestamp);
            }
            if !events.insert(record.event_id) {
                return Err(Invalid::Duplicate);
            }
        }
        Ok(())
    }
}
