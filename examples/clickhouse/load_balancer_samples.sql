CREATE DATABASE IF NOT EXISTS vmotter;

CREATE TABLE IF NOT EXISTS vmotter.load_balancer_samples (
    project_id String,
    load_balancer_id UUID,
    hostname String,
    window_start UInt64,
    requests UInt64,
    received_bytes UInt64,
    sent_bytes UInt64,
    errors_5xx UInt64
)
ENGINE = ReplacingMergeTree
PARTITION BY toYYYYMM(toDateTime(window_start))
ORDER BY (project_id, load_balancer_id, hostname, window_start)
TTL toDateTime(window_start) + INTERVAL 2 DAY;
