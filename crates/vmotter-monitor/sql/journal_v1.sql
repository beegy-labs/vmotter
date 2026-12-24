CREATE TABLE IF NOT EXISTS observation_journal_v1
(
    installation_id UUID,
    id Int64,
    kind LowCardinality(String),
    project_id Nullable(UUID),
    resource_id UUID,
    action LowCardinality(String),
    occurred_at_ms Int64,
    data Nullable(String),
    CONSTRAINT journal_kind CHECK kind IN ('event', 'audit', 'traffic', 'installation_metric')
)
ENGINE = MergeTree
ORDER BY (installation_id, id)
TTL fromUnixTimestamp64Milli(occurred_at_ms, 'UTC')
    + toIntervalDay(if(kind = 'audit', 365, 30)) DELETE;

CREATE TABLE IF NOT EXISTS observation_journal_checkpoint_v1
(
    installation_id UUID,
    checkpoint SimpleAggregateFunction(max, Int64)
)
ENGINE = AggregatingMergeTree
ORDER BY installation_id;

CREATE TABLE IF NOT EXISTS observation_traffic_fragments_v1
(
    installation_id UUID,
    project_id UUID,
    source_id LowCardinality(String),
    event_id UUID,
    balancer_id UUID,
    hostname LowCardinality(String),
    minute_ms UInt64,
    requests UInt64,
    errors_5xx UInt64,
    received_bytes UInt64,
    sent_bytes UInt64
)
ENGINE = MergeTree
ORDER BY (installation_id, project_id, balancer_id, minute_ms, source_id, event_id)
TTL fromUnixTimestamp64Milli(toInt64(minute_ms), 'UTC') + INTERVAL 2 DAY DELETE;
