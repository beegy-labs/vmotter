CREATE TABLE IF NOT EXISTS observation_metrics_v1
(
    installation_id UUID,
    project_id UUID,
    resource_id UUID,
    generation UInt64,
    kind Enum8('instance_metrics' = 1, 'host_metrics' = 2, 'service_metrics' = 3),
    source_id LowCardinality(String),
    event_id UUID,
    sampled_at_ms UInt64,
    received_at_ms UInt64,
    cpu_time_ns Nullable(UInt64),
    vcpus Nullable(UInt32),
    network_rx_bytes Nullable(UInt64),
    network_tx_bytes Nullable(UInt64),
    disk_read_bytes Nullable(UInt64),
    disk_write_bytes Nullable(UInt64),
    disk_read_requests Nullable(UInt64),
    disk_write_requests Nullable(UInt64),
    host_memory_total_bytes Nullable(UInt64),
    host_memory_available_bytes Nullable(UInt64),
    guest_memory_bytes Nullable(UInt64),
    service_requests Nullable(UInt64),
    service_errors Nullable(UInt64)
)
ENGINE = MergeTree
PARTITION BY toDate(fromUnixTimestamp64Milli(toInt64(sampled_at_ms), 'UTC'))
ORDER BY (installation_id, project_id, kind, resource_id, generation, sampled_at_ms, event_id)
TTL fromUnixTimestamp64Milli(toInt64(sampled_at_ms), 'UTC') + INTERVAL 2 DAY DELETE
