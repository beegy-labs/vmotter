CREATE TABLE IF NOT EXISTS vmotter.observation_policy_revision (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    revision bigint NOT NULL DEFAULT 0 CHECK (revision >= 0),
    body_sha256 bytea
);

INSERT INTO vmotter.observation_policy_revision (singleton) VALUES (true)
ON CONFLICT DO NOTHING;

CREATE TABLE IF NOT EXISTS vmotter.observation_instance_policy (
    job_id uuid PRIMARY KEY REFERENCES vmotter.jobs(id) ON DELETE CASCADE,
    store_metrics boolean NOT NULL DEFAULT false,
    metrics boolean NOT NULL DEFAULT false,
    history boolean NOT NULL DEFAULT false,
    CHECK (store_metrics OR NOT (metrics OR history))
);

CREATE TABLE IF NOT EXISTS vmotter.observation_placements (
    resource_id uuid NOT NULL,
    generation bigint GENERATED ALWAYS AS IDENTITY,
    job_id uuid NOT NULL,
    project_id uuid NOT NULL,
    source_id text NOT NULL,
    from_ms bigint NOT NULL,
    until_ms bigint,
    PRIMARY KEY (resource_id, generation),
    CHECK (until_ms >= from_ms)
);

CREATE UNIQUE INDEX IF NOT EXISTS observation_one_active_placement
    ON vmotter.observation_placements (resource_id) WHERE until_ms IS NULL;

CREATE OR REPLACE FUNCTION vmotter.close_observation_placement()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE vmotter.observation_placements
    SET until_ms = greatest(from_ms, floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint)
    WHERE job_id = (to_jsonb(OLD)->>TG_ARGV[0])::uuid AND until_ms IS NULL;
    RETURN NULL;
END;
$$;

CREATE INDEX IF NOT EXISTS observation_placements_active_job
    ON vmotter.observation_placements (job_id) WHERE until_ms IS NULL;

DROP TRIGGER IF EXISTS observation_job_moved ON vmotter.jobs;
CREATE TRIGGER observation_job_moved
    AFTER UPDATE OF host, project_id, result, status, deletion_state, monitoring_slot ON vmotter.jobs
    FOR EACH ROW
    WHEN (OLD.host IS DISTINCT FROM NEW.host OR OLD.project_id IS DISTINCT FROM NEW.project_id
        OR (OLD.result->>'id') IS DISTINCT FROM (NEW.result->>'id') OR OLD.status IS DISTINCT FROM NEW.status
        OR OLD.deletion_state IS DISTINCT FROM NEW.deletion_state
        OR OLD.monitoring_slot IS DISTINCT FROM NEW.monitoring_slot)
    EXECUTE FUNCTION vmotter.close_observation_placement('id');

DROP TRIGGER IF EXISTS observation_job_deleted ON vmotter.jobs;
CREATE TRIGGER observation_job_deleted AFTER DELETE ON vmotter.jobs
    FOR EACH ROW EXECUTE FUNCTION vmotter.close_observation_placement('id');

CREATE OR REPLACE FUNCTION vmotter.revoke_observation_placement()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM vmotter.observation_placements WHERE job_id = OLD.job_id;
    RETURN NULL;
END;
$$;

CREATE INDEX IF NOT EXISTS observation_placements_job
    ON vmotter.observation_placements (job_id);

DROP TRIGGER IF EXISTS observation_policy_revoked ON vmotter.observation_instance_policy;
CREATE TRIGGER observation_policy_revoked
    AFTER UPDATE OF store_metrics ON vmotter.observation_instance_policy
    FOR EACH ROW WHEN (OLD.store_metrics AND NOT NEW.store_metrics)
    EXECUTE FUNCTION vmotter.revoke_observation_placement();

DROP TRIGGER IF EXISTS observation_policy_deleted ON vmotter.observation_instance_policy;
CREATE TRIGGER observation_policy_deleted AFTER DELETE ON vmotter.observation_instance_policy
    FOR EACH ROW EXECUTE FUNCTION vmotter.revoke_observation_placement();
