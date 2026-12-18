use crate::inventory::virsh;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct InstanceMetrics {
    pub sampled_at_ms: Option<u64>,
    pub cpu_time_ns: Option<u64>,
    pub vcpus: Option<u32>,
    pub network_rx_bytes: Option<u64>,
    pub network_tx_bytes: Option<u64>,
    pub disk_read_bytes: Option<u64>,
    pub disk_write_bytes: Option<u64>,
    pub disk_read_requests: Option<u64>,
    pub disk_write_requests: Option<u64>,
}

pub fn instance_metrics(id: Uuid) -> Result<InstanceMetrics> {
    let id = id.to_string();
    let output = virsh(&[
        "domstats",
        "--cpu-total",
        "--vcpu",
        "--interface",
        "--block",
        "--raw",
        "--",
        &id,
    ])
    .context("read VM statistics")?;
    let mut sample = parse(&output);
    sample.sampled_at_ms = Some(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)?
            .as_millis()
            .try_into()?,
    );
    Ok(sample)
}

fn parse(output: &str) -> InstanceMetrics {
    let mut metrics = InstanceMetrics::default();
    for (key, value) in output
        .lines()
        .filter_map(|line| line.trim().split_once('='))
    {
        match key {
            "cpu.time" => {
                metrics.cpu_time_ns = value.parse().ok();
                continue;
            }
            "vcpu.current" => {
                metrics.vcpus = value.parse().ok().filter(|count| *count > 0);
                continue;
            }
            _ => {}
        }
        let Some((group, rest)) = key.split_once('.') else {
            continue;
        };
        let Some((index, field)) = rest.split_once('.') else {
            continue;
        };
        if index.parse::<u32>().is_err() {
            continue;
        }
        let Ok(bytes) = value.parse::<u64>() else {
            continue;
        };
        let total = match (group, field) {
            ("net", "rx.bytes") => &mut metrics.network_rx_bytes,
            ("net", "tx.bytes") => &mut metrics.network_tx_bytes,
            ("block", "rd.bytes") => &mut metrics.disk_read_bytes,
            ("block", "wr.bytes") => &mut metrics.disk_write_bytes,
            ("block", "rd.reqs") => &mut metrics.disk_read_requests,
            ("block", "wr.reqs") => &mut metrics.disk_write_requests,
            _ => continue,
        };
        *total = Some(total.unwrap_or_default().saturating_add(bytes));
    }
    metrics
}

#[cfg(test)]
mod tests {
    use super::{InstanceMetrics, parse};

    #[test]
    fn sums_interfaces_and_disks_and_leaves_missing_counters_unknown() {
        assert_eq!(
            parse(
                "Domain: 'vm'\n  cpu.time=12000000000\n  vcpu.current=2\n  net.count=2\n  net.0.rx.bytes=12\n  net.1.rx.bytes=4\n  net.1.tx.bytes=0\n  block.0.rd.bytes=1024\n  block.1.rd.bytes=512\n  block.1.wr.reqs=3"
            ),
            InstanceMetrics {
                cpu_time_ns: Some(12_000_000_000),
                vcpus: Some(2),
                network_rx_bytes: Some(16),
                network_tx_bytes: Some(0),
                disk_read_bytes: Some(1536),
                disk_write_requests: Some(3),
                ..InstanceMetrics::default()
            }
        );
    }
}
