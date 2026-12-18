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
    CONSTRAINT journal_kind CHECK kind IN ('event', 'audit', 'traffic')
)
ENGINE = MergeTree
ORDER BY (installation_id, id);
