CREATE TABLE IF NOT EXISTS vmotter.projects (
    id text PRIMARY KEY,
    owner text NOT NULL
);

-- Existing installations serve a single authenticated operator.
INSERT INTO vmotter.projects (id, owner) VALUES ('default', 'admin')
ON CONFLICT (id) DO NOTHING;

ALTER TABLE vmotter.jobs
    ADD COLUMN IF NOT EXISTS project_id text NOT NULL DEFAULT 'default'
    REFERENCES vmotter.projects (id);
ALTER TABLE vmotter.worker_group
    ADD COLUMN IF NOT EXISTS project_id text NOT NULL DEFAULT 'default'
    REFERENCES vmotter.projects (id);
ALTER TABLE vmotter.worker_group
    ADD COLUMN IF NOT EXISTS resource_id uuid NOT NULL DEFAULT gen_random_uuid() UNIQUE;

CREATE TABLE IF NOT EXISTS vmotter.load_balancer_identities (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    hostname text NOT NULL UNIQUE,
    project_id text NOT NULL DEFAULT 'default' REFERENCES vmotter.projects (id)
);

CREATE TABLE IF NOT EXISTS vmotter.resource_events (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    project_id text NOT NULL REFERENCES vmotter.projects (id),
    resource_type text NOT NULL,
    resource_id uuid NOT NULL,
    action text NOT NULL,
    recorded_at timestamptz NOT NULL DEFAULT clock_timestamp()
);

-- Record identities for legacy pools without inventing creation timestamps.
INSERT INTO vmotter.load_balancer_identities (hostname)
SELECT pool->>'hostname'
FROM vmotter.edge_policy
CROSS JOIN LATERAL jsonb_array_elements(COALESCE(policy->'load_balancers', '[]'::jsonb)) AS pool
ON CONFLICT (hostname) DO NOTHING;

CREATE OR REPLACE FUNCTION vmotter.sync_load_balancer_identities()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.policy->'load_balancers' IS NOT DISTINCT FROM NEW.policy->'load_balancers' THEN
        RETURN NEW;
    END IF;

    WITH removed AS (
        DELETE FROM vmotter.load_balancer_identities AS identity
        WHERE NOT EXISTS (
            SELECT 1
            FROM jsonb_array_elements(COALESCE(NEW.policy->'load_balancers', '[]'::jsonb)) AS pool
            WHERE pool->>'hostname' = identity.hostname
        )
        RETURNING id, project_id
    )
    INSERT INTO vmotter.resource_events (project_id, resource_type, resource_id, action)
    SELECT project_id, 'load_balancer', id, 'removed' FROM removed;

    WITH added AS (
        INSERT INTO vmotter.load_balancer_identities (hostname)
        SELECT pool->>'hostname'
        FROM jsonb_array_elements(COALESCE(NEW.policy->'load_balancers', '[]'::jsonb)) AS pool
        ON CONFLICT (hostname) DO NOTHING
        RETURNING id, project_id
    )
    INSERT INTO vmotter.resource_events (project_id, resource_type, resource_id, action)
    SELECT project_id, 'load_balancer', id, 'created' FROM added;

    RETURN NEW;
END
$$;

CREATE OR REPLACE TRIGGER load_balancer_identities
AFTER UPDATE OF policy ON vmotter.edge_policy
FOR EACH ROW EXECUTE FUNCTION vmotter.sync_load_balancer_identities();
