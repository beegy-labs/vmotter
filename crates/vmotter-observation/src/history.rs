//! Buckets for cumulative VM counters. Calculations retain integer precision
//! until after computing deltas and keep unavailable rates as null.

use crate::{Counter, Sample};
use serde::Serialize;

pub const MAX_BUCKETS: u64 = 3_000;
pub const MAX_RANGE_MS: u64 = 86_400_000;
const MAX_GAP_MS: u64 = 75_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    from_ms: u64,
    to_ms: u64,
    step_ms: u64,
}

impl Window {
    pub fn step_ms(&self) -> u64 {
        self.step_ms
    }

    pub fn new(
        from_ms: u64,
        to_ms: u64,
        requested_step: u64,
        collection_step: u64,
    ) -> Option<Self> {
        let length = to_ms.checked_sub(from_ms)?;
        if length == 0 || length > MAX_RANGE_MS || collection_step == 0 {
            return None;
        }
        Some(Self {
            from_ms,
            to_ms,
            step_ms: requested_step
                .max(collection_step)
                .max(length.div_ceil(MAX_BUCKETS)),
        })
    }
}

#[derive(Clone, Copy, Default)]
struct WeightedRate {
    sum: f64,
    valid_ms: u64,
}

impl WeightedRate {
    fn add(&mut self, rate: Option<f64>, duration_ms: u64) {
        if let Some(rate) = rate {
            self.sum += rate * duration_ms as f64;
            self.valid_ms += duration_ms;
        }
    }

    fn average(self) -> Option<f64> {
        (self.valid_ms != 0).then(|| self.sum / self.valid_ms as f64)
    }
}

#[derive(Serialize)]
pub struct Point {
    pub time_ms: u64,
    pub cpu_percent: Option<f64>,
    pub network_rx_bytes_per_s: Option<f64>,
    pub network_tx_bytes_per_s: Option<f64>,
    pub disk_read_bytes_per_s: Option<f64>,
    pub disk_write_bytes_per_s: Option<f64>,
    pub disk_read_iops: Option<f64>,
    pub disk_write_iops: Option<f64>,
    pub coverage_ms: u64,
}

#[derive(Default, Clone, Copy)]
struct Bucket {
    rates: [WeightedRate; 7],
    coverage_ms: u64,
}

fn rate(before: Option<Counter>, after: Option<Counter>, duration_ms: u64) -> Option<f64> {
    let delta = after?.0.checked_sub(before?.0)?;
    Some(delta as f64 * 1000.0 / duration_ms as f64)
}

/// Samples must be deduplicated and sorted in ascending timestamp order.
/// A sample immediately before the window may supply the initial baseline.
pub fn bucket(window: Window, samples: &[(u64, Sample)]) -> Vec<Point> {
    let count = (window.to_ms - window.from_ms).div_ceil(window.step_ms) as usize;
    let mut buckets = vec![Bucket::default(); count];
    for pair in samples.windows(2) {
        let [(previous_generation, previous), (generation, current)] = pair else {
            unreachable!()
        };
        let Some(elapsed) = current
            .sampled_at_ms
            .checked_sub(previous.sampled_at_ms)
            .filter(|elapsed| (1..=MAX_GAP_MS).contains(elapsed))
        else {
            continue;
        };
        if generation != previous_generation || current.sampled_at_ms >= window.to_ms {
            continue;
        }
        let before = &previous.counters;
        let after = &current.counters;
        if before.vcpus != after.vcpus {
            continue;
        }
        let cpu_percent = after.vcpus.filter(|count| *count != 0).and_then(|count| {
            rate(before.cpu_time_ns, after.cpu_time_ns, elapsed)
                .map(|rate| rate / (10_000_000.0 * f64::from(count)))
        });
        let rates = [
            cpu_percent,
            rate(before.network_rx_bytes, after.network_rx_bytes, elapsed),
            rate(before.network_tx_bytes, after.network_tx_bytes, elapsed),
            rate(before.disk_read_bytes, after.disk_read_bytes, elapsed),
            rate(before.disk_write_bytes, after.disk_write_bytes, elapsed),
            rate(before.disk_read_requests, after.disk_read_requests, elapsed),
            rate(
                before.disk_write_requests,
                after.disk_write_requests,
                elapsed,
            ),
        ];
        if rates.iter().all(Option::is_none) {
            continue;
        }
        let mut start = previous.sampled_at_ms.max(window.from_ms);
        while start < current.sampled_at_ms {
            let index = (start - window.from_ms) / window.step_ms;
            let end = window
                .from_ms
                .saturating_add((index + 1).saturating_mul(window.step_ms))
                .min(current.sampled_at_ms);
            let duration = end - start;
            let bucket = &mut buckets[index as usize];
            bucket.coverage_ms += duration;
            for (total, rate) in bucket.rates.iter_mut().zip(rates) {
                total.add(rate, duration);
            }
            start = end;
        }
    }
    buckets
        .into_iter()
        .enumerate()
        .map(|(index, bucket)| {
            let [
                cpu_percent,
                network_rx_bytes_per_s,
                network_tx_bytes_per_s,
                disk_read_bytes_per_s,
                disk_write_bytes_per_s,
                disk_read_iops,
                disk_write_iops,
            ] = bucket.rates.map(WeightedRate::average);
            Point {
                time_ms: window.from_ms + index as u64 * window.step_ms,
                cpu_percent,
                network_rx_bytes_per_s,
                network_tx_bytes_per_s,
                disk_read_bytes_per_s,
                disk_write_bytes_per_s,
                disk_read_iops,
                disk_write_iops,
                coverage_ms: bucket.coverage_ms,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Counters;
    use uuid::Uuid;

    #[test]
    fn keeps_precision_trims_and_breaks_generation() {
        let sample = |generation, time, counter| {
            (
                generation,
                Sample {
                    event_id: Uuid::nil(),
                    sampled_at_ms: time,
                    counters: Counters {
                        network_rx_bytes: Some(Counter(counter)),
                        ..Default::default()
                    },
                },
            )
        };
        let base = 1_u64 << 53;
        let samples = [
            sample(1, 500, base),
            sample(1, 1_500, base + 1),
            sample(2, 2_000, base + 2),
            sample(2, 2_501, base + 3),
        ];
        let points = bucket(Window::new(1000, 2501, 500, 500).unwrap(), &samples);
        assert_eq!(points.len(), 4);
        assert_eq!(points[0].network_rx_bytes_per_s, Some(1.0));
        assert_eq!(points[0].coverage_ms, 500);
        assert_eq!(points[1].coverage_ms, 0);
        assert_eq!(points[3].time_ms, 2_500);
        let day = Window::new(0, MAX_RANGE_MS, 5_000, 5_000).unwrap();
        assert_eq!(bucket(day, &[]).len(), 3000);
    }
}
