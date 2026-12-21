//! Versioned observation wire types shared by senders and Monitor.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use uuid::Uuid;

pub mod journal;
pub mod logs;
pub mod policy;
#[cfg(feature = "management-tls")]
pub mod tls;
pub mod token;
pub mod traffic;

pub const VERSION: u16 = 1;
pub const MAX_BODY_BYTES: usize = 1024 * 1024;
pub const MAX_RECORDS: usize = 1_000;
pub const FUTURE_TOLERANCE_MS: u64 = 30_000;
pub const METRICS_RETENTION_MS: u64 = 2 * 24 * 60 * 60 * 1_000;

/// A decimal string preserves the complete counter in JavaScript clients.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Counter(pub u64);

impl TryFrom<String> for Counter {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err("expected an unsigned decimal counter");
        }
        value.parse().map(Self).map_err(|_| "counter exceeds u64")
    }
}

impl From<Counter> for String {
    fn from(counter: Counter) -> Self {
        counter.0.to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    InstanceMetrics,
    HostMetrics,
    ServiceMetrics,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Counters {
    pub cpu_time_ns: Option<Counter>,
    pub vcpus: Option<u32>,
    pub network_rx_bytes: Option<Counter>,
    pub network_tx_bytes: Option<Counter>,
    pub disk_read_bytes: Option<Counter>,
    pub disk_write_bytes: Option<Counter>,
    pub disk_read_requests: Option<Counter>,
    pub disk_write_requests: Option<Counter>,
    pub host_memory_total_bytes: Option<Counter>,
    pub host_memory_available_bytes: Option<Counter>,
    pub guest_memory_bytes: Option<Counter>,
    pub service_requests: Option<Counter>,
    pub service_errors: Option<Counter>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Sample {
    pub event_id: Uuid,
    pub sampled_at_ms: u64,
    #[serde(flatten)]
    pub counters: Counters,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Batch {
    pub batch_id: Uuid,
    pub source_id: String,
    pub kind: Kind,
    pub resource_id: Uuid,
    pub generation: u64,
    pub records: Vec<Sample>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Ingest {
    pub version: u16,
    pub batches: Vec<Batch>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Accepted {
    pub accepted: Vec<Uuid>,
}

impl Accepted {
    pub fn confirms(&self, request: &Ingest) -> bool {
        let ids: HashSet<_> = self.accepted.iter().copied().collect();
        ids.len() == self.accepted.len()
            && ids.len() == request.batches.len()
            && request
                .batches
                .iter()
                .all(|batch| ids.contains(&batch.batch_id))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Invalid {
    Version,
    Limit,
    Metadata,
    Timestamp,
    Duplicate,
}

impl Ingest {
    pub fn validate(&self, now_ms: u64) -> Result<(), Invalid> {
        if self.version != VERSION {
            return Err(Invalid::Version);
        }
        if self.batches.is_empty() {
            return Err(Invalid::Metadata);
        }
        let mut batch_ids = HashSet::new();
        let mut events = HashSet::new();
        let mut timestamps = HashSet::new();
        let mut count = 0;
        for batch in &self.batches {
            count += batch.records.len();
            if count > MAX_RECORDS {
                return Err(Invalid::Limit);
            }
            if batch.batch_id.is_nil()
                || batch.resource_id.is_nil()
                || batch.generation == 0
                || batch.source_id.is_empty()
                || batch.source_id.len() > 128
                || !batch
                    .source_id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
                || batch.records.is_empty()
            {
                return Err(Invalid::Metadata);
            }
            if !batch_ids.insert(batch.batch_id) {
                return Err(Invalid::Duplicate);
            }
            for record in &batch.records {
                if record.event_id.is_nil() || record.counters.vcpus == Some(0) {
                    return Err(Invalid::Metadata);
                }
                if record.sampled_at_ms == 0
                    || record.sampled_at_ms > now_ms.saturating_add(FUTURE_TOLERANCE_MS)
                    || record.sampled_at_ms <= now_ms.saturating_sub(METRICS_RETENTION_MS)
                {
                    return Err(Invalid::Timestamp);
                }
                if !events.insert(record.event_id)
                    || !timestamps.insert((
                        batch.kind,
                        batch.resource_id,
                        batch.generation,
                        record.sampled_at_ms,
                    ))
                {
                    return Err(Invalid::Duplicate);
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_counters_preserve_precision_and_null() {
        let counters: Counters = serde_json::from_str(
            r#"{"cpu_time_ns":"18446744073709551615","disk_read_bytes":null}"#,
        )
        .unwrap();
        assert_eq!(counters.cpu_time_ns, Some(Counter(u64::MAX)));
        assert_eq!(counters.disk_read_bytes, None);
        assert_eq!(
            serde_json::to_value(counters).unwrap()["cpu_time_ns"],
            u64::MAX.to_string()
        );
        for invalid in [r#""-1""#, r#""+1""#, r#""18446744073709551616""#, "123"] {
            assert!(serde_json::from_str::<Counter>(invalid).is_err());
        }
    }

    #[test]
    fn validates_batches_before_any_storage() {
        let timestamp = 1_800_000_000_000;
        let mut request = Ingest {
            version: VERSION,
            batches: vec![Batch {
                batch_id: Uuid::from_u128(1),
                source_id: "node-a".into(),
                resource_id: Uuid::from_u128(2),
                kind: Kind::InstanceMetrics,
                generation: 1,
                records: vec![Sample {
                    event_id: Uuid::from_u128(3),
                    sampled_at_ms: timestamp,
                    counters: Counters::default(),
                }],
            }],
        };
        assert_eq!(request.validate(timestamp), Ok(()));
        let ack = Accepted {
            accepted: vec![request.batches[0].batch_id],
        };
        assert!(ack.confirms(&request));
        assert!(
            !Accepted {
                accepted: vec![ack.accepted[0]; 2]
            }
            .confirms(&request)
        );
        request.version += 1;
        assert_eq!(request.validate(timestamp), Err(Invalid::Version));
        request.version = VERSION;
        assert_eq!(
            request.validate(timestamp - FUTURE_TOLERANCE_MS - 1),
            Err(Invalid::Timestamp)
        );
        let sample = request.batches[0].records[0].clone();
        request.batches[0].records = vec![sample.clone(); MAX_RECORDS + 1];
        assert_eq!(request.validate(timestamp), Err(Invalid::Limit));
        request.batches[0].records = vec![sample; 2];
        assert_eq!(request.validate(timestamp), Err(Invalid::Duplicate));
    }
}
pub mod history;
pub mod queue;
