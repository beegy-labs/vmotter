ALTER TABLE vmotter.observation_instance_policy
    ADD COLUMN IF NOT EXISTS store_serial boolean NOT NULL DEFAULT false;

DROP TRIGGER IF EXISTS observation_log_policy_changed ON vmotter.observation_instance_policy;
CREATE TRIGGER observation_log_policy_changed
    AFTER UPDATE OF store_serial ON vmotter.observation_instance_policy
    FOR EACH ROW WHEN (OLD.store_serial IS DISTINCT FROM NEW.store_serial)
    EXECUTE FUNCTION vmotter.close_observation_placement('job_id');

ALTER TABLE vmotter.observation_placements
    ADD COLUMN IF NOT EXISTS store_metrics boolean NOT NULL DEFAULT true;

ALTER TABLE vmotter.observation_instance_policy
    ADD COLUMN IF NOT EXISTS store_raw_serial boolean NOT NULL DEFAULT false;

ALTER TABLE vmotter.observation_instance_policy
    DROP CONSTRAINT IF EXISTS raw_requires_serial;
ALTER TABLE vmotter.observation_instance_policy
    ADD CONSTRAINT raw_requires_serial CHECK (NOT store_raw_serial OR store_serial);

DROP TRIGGER IF EXISTS observation_raw_log_policy_changed ON vmotter.observation_instance_policy;
CREATE TRIGGER observation_raw_log_policy_changed
    AFTER UPDATE OF store_raw_serial ON vmotter.observation_instance_policy
    FOR EACH ROW WHEN (OLD.store_raw_serial IS DISTINCT FROM NEW.store_raw_serial)
    EXECUTE FUNCTION vmotter.close_observation_placement('job_id');

CREATE TABLE IF NOT EXISTS vmotter.observation_audit_access (
    request_id uuid PRIMARY KEY,
    actor_id uuid NOT NULL,
    session_id uuid NOT NULL,
    project_id uuid NOT NULL,
    resource_id uuid NOT NULL,
    approval jsonb NOT NULL
);
