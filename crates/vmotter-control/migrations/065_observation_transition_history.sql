ALTER TABLE vmotter.observation_instance_policy
    ADD COLUMN IF NOT EXISTS legacy_history_allowed boolean NOT NULL DEFAULT false;

CREATE TABLE IF NOT EXISTS vmotter.observation_history_routes (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    job_id uuid NOT NULL,
    resource_id uuid NOT NULL,
    project_id uuid NOT NULL,
    legacy_project text NOT NULL,
    legacy boolean NOT NULL,
    from_ms bigint NOT NULL,
    until_ms bigint,
    CHECK (until_ms >= from_ms)
);

CREATE UNIQUE INDEX IF NOT EXISTS observation_active_history_route
    ON vmotter.observation_history_routes (job_id) WHERE until_ms IS NULL;

CREATE INDEX IF NOT EXISTS observation_history_route_lookup
    ON vmotter.observation_history_routes (job_id,project_id,from_ms);

CREATE OR REPLACE FUNCTION vmotter.close_observation_history_route()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE vmotter.observation_history_routes
    SET until_ms=greatest(from_ms,floor(extract(epoch FROM clock_timestamp())*1000)::bigint)
    WHERE until_ms IS NULL AND job_id=(to_jsonb(OLD)->>TG_ARGV[0])::uuid;
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS observation_history_owner_changed ON vmotter.jobs;
CREATE TRIGGER observation_history_owner_changed
    AFTER UPDATE OF project_id, result, deletion_state, status ON vmotter.jobs
    FOR EACH ROW WHEN (OLD.project_id IS DISTINCT FROM NEW.project_id
        OR OLD.result->>'id' IS DISTINCT FROM NEW.result->>'id'
        OR OLD.deletion_state IS DISTINCT FROM NEW.deletion_state
        OR OLD.status IS DISTINCT FROM NEW.status)
    EXECUTE FUNCTION vmotter.close_observation_history_route('id');

DROP TRIGGER IF EXISTS observation_history_policy_deleted ON vmotter.observation_instance_policy;
CREATE TRIGGER observation_history_policy_deleted AFTER DELETE ON vmotter.observation_instance_policy
    FOR EACH ROW EXECUTE FUNCTION vmotter.close_observation_history_route('job_id');

CREATE OR REPLACE FUNCTION vmotter.update_observation_history_route()
RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE route vmotter.observation_history_routes%ROWTYPE;
DECLARE begin_at bigint;
DECLARE use_legacy boolean;
DECLARE vm uuid;
DECLARE project uuid;
DECLARE slug text;
BEGIN
    IF coalesce(NEW.history_mode,'legacy')='monitor' THEN
        use_legacy := false;
    ELSIF coalesce(NEW.history_mode,'legacy') IN ('legacy','shadow') AND NEW.legacy_history_allowed THEN
        use_legacy := true;
    END IF;

    SELECT
        CASE WHEN j.result->>'id' ~* '^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$'
             THEN (j.result->>'id')::uuid END,
        p.observation_id,p.id INTO vm,project,slug
    FROM vmotter.jobs j JOIN vmotter.projects p ON p.id=j.project_id
    WHERE j.id=NEW.job_id AND j.status='succeeded' AND j.deletion_state IS NULL AND j.monitoring_slot IS NULL;

    SELECT * INTO route FROM vmotter.observation_history_routes
    WHERE job_id=NEW.job_id AND until_ms IS NULL FOR UPDATE;
    IF FOUND AND route.legacy=use_legacy AND route.resource_id=vm AND route.project_id=project THEN
        RETURN NULL;
    END IF;
    begin_at := floor(extract(epoch FROM clock_timestamp())*1000)::bigint;
    IF route.id IS NOT NULL THEN
        begin_at := greatest(begin_at,route.from_ms);
        UPDATE vmotter.observation_history_routes SET until_ms=begin_at WHERE id=route.id;
    END IF;
    IF use_legacy IS NOT NULL AND vm IS NOT NULL AND project IS NOT NULL THEN
        INSERT INTO vmotter.observation_history_routes(job_id,resource_id,project_id,legacy_project,legacy,from_ms)
        VALUES(NEW.job_id,vm,project,slug,use_legacy,begin_at);
    END IF;
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS observation_history_route ON vmotter.observation_instance_policy;
CREATE TRIGGER observation_history_route AFTER INSERT OR UPDATE OF history_mode, legacy_history_allowed
    ON vmotter.observation_instance_policy FOR EACH ROW
    EXECUTE FUNCTION vmotter.update_observation_history_route();

ALTER TABLE vmotter.observation_history_routes
    ADD COLUMN IF NOT EXISTS revoked boolean NOT NULL DEFAULT false;

CREATE OR REPLACE FUNCTION vmotter.revoke_observation_history_routes()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE vmotter.observation_history_routes
    SET revoked=true,until_ms=coalesce(until_ms,greatest(from_ms,floor(extract(epoch FROM clock_timestamp())*1000)::bigint))
    WHERE job_id=OLD.job_id AND NOT revoked;
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS observation_history_storage_revoked ON vmotter.observation_instance_policy;
CREATE TRIGGER observation_history_storage_revoked AFTER UPDATE OF store_metrics ON vmotter.observation_instance_policy
    FOR EACH ROW WHEN (OLD.store_metrics AND NOT NEW.store_metrics)
    EXECUTE FUNCTION vmotter.revoke_observation_history_routes();
