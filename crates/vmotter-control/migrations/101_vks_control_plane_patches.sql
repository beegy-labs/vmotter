CREATE TABLE IF NOT EXISTS vmotter.vks_control_plane_patches (
    id uuid PRIMARY KEY,
    cluster_id uuid NOT NULL REFERENCES vmotter.vks_clusters(id),
    actor_id uuid NOT NULL REFERENCES vmotter.users(id),
    generation bigint NOT NULL,
    host_id uuid NOT NULL REFERENCES vmotter.vks_control_plane_hosts(id),
    host_revision bigint NOT NULL,
    source_version text NOT NULL,
    target_version text NOT NULL,
    run_at timestamptz NOT NULL,
    state text NOT NULL DEFAULT 'queued' CHECK (state IN ('queued','backing_up','prepared','inspecting','succeeded','cancelled')),
    next_check timestamptz NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now(),
    backup jsonb
);
CREATE UNIQUE INDEX IF NOT EXISTS vks_one_control_plane_patch ON vmotter.vks_control_plane_patches(cluster_id)
WHERE state IN ('queued','backing_up','prepared','inspecting');

CREATE OR REPLACE FUNCTION vmotter.guard_vks_patch_lifecycle()
RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE target uuid;
BEGIN
    IF TG_TABLE_NAME='vks_clusters' THEN
        IF (NEW.desired_state,NEW.generation) IS NOT DISTINCT FROM (OLD.desired_state,OLD.generation) THEN
            RETURN NEW;
        END IF;
        target := NEW.id;
    ELSE
        target := NEW.cluster_id;
    END IF;
    IF EXISTS (SELECT 1 FROM vmotter.vks_control_plane_patches WHERE cluster_id=target AND state IN ('backing_up','prepared','inspecting')) THEN
        RAISE EXCEPTION 'A VKS control plane patch is active' USING ERRCODE='P7402';
    END IF;
    IF TG_TABLE_NAME='vks_clusters' THEN
        IF NEW.desired_state='absent' THEN
            UPDATE vmotter.vks_control_plane_patches SET state='cancelled',updated_at=now()
            WHERE cluster_id=target AND state='queued';
        END IF;
    END IF;
    RETURN NEW;
END;
$$;
DROP TRIGGER IF EXISTS guard_vks_patch_lifecycle ON vmotter.vks_clusters;
CREATE TRIGGER guard_vks_patch_lifecycle BEFORE UPDATE OF desired_state,generation ON vmotter.vks_clusters
FOR EACH ROW EXECUTE FUNCTION vmotter.guard_vks_patch_lifecycle();
DROP TRIGGER IF EXISTS guard_vks_patch_groups ON vmotter.vks_worker_groups;
CREATE TRIGGER guard_vks_patch_groups BEFORE INSERT OR UPDATE OF desired_count,retirement_requested_at
ON vmotter.vks_worker_groups FOR EACH ROW EXECUTE FUNCTION vmotter.guard_vks_patch_lifecycle();
