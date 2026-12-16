CREATE SEQUENCE IF NOT EXISTS vmotter.observation_revision AS bigint;

CREATE TABLE IF NOT EXISTS vmotter.observation_snapshots (
    kind text NOT NULL,
    source text NOT NULL,
    revision bigint NOT NULL DEFAULT nextval('vmotter.observation_revision'),
    last_attempt_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    observed_at timestamptz,
    failed_at timestamptz,
    sample jsonb,
    PRIMARY KEY (kind, source)
);
