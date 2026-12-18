-- Keep the legacy project key for existing APIs. Observation records use an
-- independent identity so recreating a project key cannot reveal old records.
ALTER TABLE vmotter.projects
    ADD COLUMN IF NOT EXISTS observation_id uuid NOT NULL DEFAULT gen_random_uuid();

CREATE UNIQUE INDEX IF NOT EXISTS projects_observation_id
    ON vmotter.projects (observation_id);

CREATE OR REPLACE FUNCTION vmotter.keep_observation_project_identity()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.observation_id IS DISTINCT FROM OLD.observation_id THEN
        RAISE EXCEPTION 'observation project identity is immutable' USING ERRCODE = '23514';
    END IF;
    RETURN NEW;
END;
$$;

DROP TRIGGER IF EXISTS keep_observation_project_identity ON vmotter.projects;
CREATE TRIGGER keep_observation_project_identity
    BEFORE UPDATE OF observation_id ON vmotter.projects
    FOR EACH ROW EXECUTE FUNCTION vmotter.keep_observation_project_identity();
