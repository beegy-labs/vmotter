CREATE UNIQUE INDEX IF NOT EXISTS vks_vpc_project_region
    ON vmotter.vpcs(id, project_id, region_id);

CREATE TABLE IF NOT EXISTS vmotter.vks_clusters (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    kind text NOT NULL CHECK (kind IN ('shared_legacy', 'managed', 'observe_only')),
    name text NOT NULL CHECK (btrim(name) <> ''),
    project_id text REFERENCES vmotter.projects(id),
    owner_user_id uuid REFERENCES vmotter.users(id),
    region_id uuid REFERENCES vmotter.network_regions(id),
    vpc_id uuid,
    kubernetes_version text,
    desired_state text NOT NULL CHECK (desired_state IN ('present', 'absent')),
    observed_state text NOT NULL DEFAULT 'unknown'
        CHECK (observed_state IN ('unknown', 'provisioning', 'ready', 'degraded', 'retiring', 'absent')),
    generation bigint NOT NULL DEFAULT 1 CHECK (generation > 0),
    created_at timestamptz NOT NULL DEFAULT now(),
    observed_at timestamptz,
    FOREIGN KEY (vpc_id, project_id, region_id) REFERENCES vmotter.vpcs(id, project_id, region_id)
        MATCH FULL,
    UNIQUE (id, project_id),
    CHECK (CASE WHEN kind = 'managed'
        THEN project_id IS NOT NULL AND owner_user_id IS NOT NULL
            AND region_id IS NOT NULL AND vpc_id IS NOT NULL AND kubernetes_version IS NOT NULL
        ELSE project_id IS NULL AND owner_user_id IS NULL AND region_id IS NULL AND vpc_id IS NULL
        END),
    CHECK ((kind = 'shared_legacy') = (id = 'a32f1272-ad57-4d88-8485-1577b774261c'::uuid))
);

INSERT INTO vmotter.vks_clusters(id, kind, name, desired_state)
VALUES ('a32f1272-ad57-4d88-8485-1577b774261c', 'shared_legacy', 'default', 'present')
ON CONFLICT (id) DO NOTHING;

CREATE OR REPLACE FUNCTION vmotter.preserve_vks_cluster_identity()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.id IS DISTINCT FROM OLD.id OR NEW.kind IS DISTINCT FROM OLD.kind THEN
        RAISE EXCEPTION 'VKS cluster identity and kind are immutable' USING ERRCODE = '23514';
    END IF;
    RETURN NEW;
END;
$$;

DROP TRIGGER IF EXISTS preserve_vks_cluster_identity ON vmotter.vks_clusters;
CREATE TRIGGER preserve_vks_cluster_identity
    BEFORE UPDATE OF id, kind ON vmotter.vks_clusters
    FOR EACH ROW EXECUTE FUNCTION vmotter.preserve_vks_cluster_identity();

CREATE TABLE IF NOT EXISTS vmotter.vks_cluster_operations (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    cluster_id uuid NOT NULL,
    project_id text NOT NULL,
    actor_user_id uuid NOT NULL REFERENCES vmotter.users(id),
    idempotency_key text NOT NULL CHECK (length(idempotency_key) BETWEEN 1 AND 128),
    request_hash bytea NOT NULL CHECK (octet_length(request_hash) = 32),
    generation bigint NOT NULL CHECK (generation > 0),
    kind text NOT NULL CHECK (kind IN ('create', 'update', 'delete', 'recover')),
    state text NOT NULL DEFAULT 'queued' CHECK (state IN ('queued', 'running', 'failed', 'succeeded')),
    created_at timestamptz NOT NULL DEFAULT now(),
    FOREIGN KEY (cluster_id, project_id) REFERENCES vmotter.vks_clusters(id, project_id),
    UNIQUE (project_id, idempotency_key),
    UNIQUE (cluster_id, generation)
);

ALTER TABLE vmotter.worker_group
    ADD COLUMN IF NOT EXISTS cluster_id uuid REFERENCES vmotter.vks_clusters(id)
        CHECK (cluster_id = 'a32f1272-ad57-4d88-8485-1577b774261c'::uuid);
UPDATE vmotter.worker_group
SET cluster_id = 'a32f1272-ad57-4d88-8485-1577b774261c'
WHERE cluster_id IS NULL;
-- Keep the old SQL safe while the shared controller still scans this table.
ALTER TABLE vmotter.worker_group
    ALTER COLUMN cluster_id SET DEFAULT 'a32f1272-ad57-4d88-8485-1577b774261c',
    ALTER COLUMN cluster_id SET NOT NULL;

ALTER TABLE vmotter.worker_rollouts
    ADD COLUMN IF NOT EXISTS cluster_id uuid REFERENCES vmotter.vks_clusters(id)
        CHECK (cluster_id = 'a32f1272-ad57-4d88-8485-1577b774261c'::uuid);
UPDATE vmotter.worker_rollouts r
SET cluster_id = g.cluster_id
FROM vmotter.worker_group g
WHERE r.group_id = g.id AND r.cluster_id IS NULL;
ALTER TABLE vmotter.worker_rollouts
    ALTER COLUMN cluster_id SET DEFAULT 'a32f1272-ad57-4d88-8485-1577b774261c',
    ALTER COLUMN cluster_id SET NOT NULL;

ALTER TABLE vmotter.jobs
    ADD COLUMN IF NOT EXISTS vks_cluster_id uuid REFERENCES vmotter.vks_clusters(id)
        CHECK (vks_cluster_id = 'a32f1272-ad57-4d88-8485-1577b774261c'::uuid);

-- Old launchers continue to write group and project. A mismatch stays unclassified.
CREATE OR REPLACE FUNCTION vmotter.assign_legacy_vks_job_cluster()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    SELECT g.cluster_id INTO NEW.vks_cluster_id FROM vmotter.worker_group g
    WHERE g.id = NEW.worker_group_id AND g.project_id = NEW.project_id;
    RETURN NEW;
END;
$$;

DROP TRIGGER IF EXISTS assign_legacy_vks_job_cluster ON vmotter.jobs;
CREATE TRIGGER assign_legacy_vks_job_cluster
    BEFORE INSERT OR UPDATE OF worker_group_id, project_id, vks_cluster_id ON vmotter.jobs
    FOR EACH ROW EXECUTE FUNCTION vmotter.assign_legacy_vks_job_cluster();

UPDATE vmotter.jobs j
SET vks_cluster_id = g.cluster_id
FROM vmotter.worker_group g
WHERE j.worker_group_id = g.id AND j.project_id = g.project_id AND j.vks_cluster_id IS NULL;
