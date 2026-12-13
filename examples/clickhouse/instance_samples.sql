CREATE DATABASE IF NOT EXISTS vmotter;

CREATE TABLE IF NOT EXISTS vmotter.instance_samples (
    project_id String,
    vm_id UUID,
    sampled_at_ms UInt64,
    cpu_time_ns Nullable(UInt64),
    vcpus Nullable(UInt32),
    network_rx_bytes Nullable(UInt64),
    network_tx_bytes Nullable(UInt64),
    disk_read_bytes Nullable(UInt64),
    disk_write_bytes Nullable(UInt64),
    disk_read_requests Nullable(UInt64),
    disk_write_requests Nullable(UInt64)
)
ENGINE = ReplacingMergeTree
PARTITION BY toYYYYMM(fromUnixTimestamp64Milli(toInt64(sampled_at_ms)))
ORDER BY (project_id, vm_id, sampled_at_ms)
TTL toDateTime(fromUnixTimestamp64Milli(toInt64(sampled_at_ms))) + INTERVAL 2 DAY;
