CREATE TABLE IF NOT EXISTS observation_serial_logs_v1
(
    installation_id UUID,
    project_id UUID,
    resource_id UUID,
    generation UInt64,
    event_id UUID,
    observed_at_ms UInt64,
    code LowCardinality(String),
    text Nullable(String)
)
ENGINE = MergeTree
ORDER BY (installation_id, project_id, resource_id, generation, observed_at_ms, event_id)
TTL toDateTime(intDiv(observed_at_ms, 1000)) + INTERVAL 3 DAY;
