ALTER TABLE vmotter.vks_control_plane_patches
    ADD COLUMN IF NOT EXISTS upgrade_stage text NOT NULL DEFAULT 'upgrade'
        CHECK (upgrade_stage IN ('drain','upgrade','restore','workers')),
    ADD COLUMN IF NOT EXISTS worker_plan jsonb NOT NULL DEFAULT '[]';

ALTER TABLE vmotter.vks_managed_worker_rollouts
    ADD COLUMN IF NOT EXISTS control_plane_upgrade_id uuid REFERENCES vmotter.vks_control_plane_patches(id);

-- A previous minor can continue running while its worker group rolls forward.
-- Its existing reservations must be replaced before another minor transition.
CREATE OR REPLACE FUNCTION vmotter.vks_workers_on_minor(cluster uuid, source_minor text)
RETURNS boolean LANGUAGE sql STABLE AS $$
    SELECT NOT EXISTS (
        SELECT 1
        FROM vmotter.vks_worker_groups g
        JOIN vmotter.vks_worker_reservations r ON r.group_id=g.id AND r.project_id=g.project_id
        JOIN vmotter.vks_worker_releases l ON l.id=coalesce(r.rollout_release_id,g.release_id)
        WHERE g.cluster_id=cluster AND r.state<>'released'
          AND split_part(l.kubernetes_version,'.',2) IS DISTINCT FROM source_minor
    );
$$;

CREATE OR REPLACE FUNCTION vmotter.vks_minor_worker_plan(cluster uuid, version text, worker_images jsonb)
RETURNS jsonb LANGUAGE sql STABLE AS $$
    SELECT coalesce(jsonb_agg(to_jsonb(candidate) ORDER BY candidate.group_id),'[]'::jsonb)
    FROM vmotter.vks_worker_groups g
    CROSS JOIN LATERAL (
        SELECT g.id AS group_id,l.id AS release_id,t.id AS template_id,t.revision AS template_revision
        FROM vmotter.vks_worker_releases l
        JOIN vmotter.instance_templates t ON t.image=l.image AND t.enabled
        WHERE l.enabled AND l.kubernetes_version=version AND (worker_images->g.subnet_id::text) ? l.image
          AND (t.vcpus,t.memory_mib,t.root_disk_gib,t.data_disk_gib)=(g.vcpus,g.memory_mib,g.root_disk_gib,g.data_disk_gib)
        ORDER BY (g.template_id=t.id) DESC,l.id,t.id LIMIT 1
    ) candidate
    WHERE g.cluster_id=cluster AND g.retired_at IS NULL AND g.desired_count>0;
$$;

CREATE OR REPLACE FUNCTION vmotter.vks_minor_upgrade_ready(
    cluster uuid, source_version text, target_version text, worker_images jsonb
) RETURNS boolean LANGUAGE sql STABLE AS $$
    SELECT vmotter.vks_workers_on_minor(cluster,split_part(source_version,'.',2))
      AND jsonb_array_length(vmotter.vks_minor_worker_plan(cluster,target_version,worker_images))
          =(SELECT count(*) FROM vmotter.vks_worker_groups g
            WHERE g.cluster_id=cluster AND g.retired_at IS NULL AND g.desired_count>0);
$$;

CREATE OR REPLACE FUNCTION vmotter.advance_vks_minor_worker_plan()
RETURNS void LANGUAGE plpgsql AS $$
DECLARE work record;
DECLARE group_plan record;
BEGIN
    -- Use the same lock order as worker rollout and reservations.
    PERFORM 1 FROM vmotter.vks_quota_policies policy WHERE policy.scope='global' AND policy.target='' FOR UPDATE;
    IF NOT FOUND THEN RETURN; END IF;
    SELECT p.id,p.cluster_id,p.generation,p.actor_id,p.worker_plan INTO work
    FROM vmotter.vks_control_plane_patches p
    JOIN vmotter.vks_clusters c ON c.id=p.cluster_id AND c.generation=p.generation
      AND c.kubernetes_version=p.target_version AND c.desired_state='present' AND c.observed_state='ready'
    WHERE p.state='prepared' AND p.upgrade_stage='workers'
    ORDER BY p.updated_at,p.id LIMIT 1 FOR UPDATE OF p,c SKIP LOCKED;
    IF NOT FOUND THEN RETURN; END IF;
    UPDATE vmotter.vks_control_plane_patches SET updated_at=now() WHERE id=work.id;
    IF EXISTS (SELECT 1 FROM vmotter.vks_managed_worker_rollouts r
        WHERE r.cluster_id=work.cluster_id AND r.state IN ('waiting','joining','draining','reverting')) THEN
        RETURN;
    END IF;

    SELECT plan.*,g.revision INTO group_plan
    FROM jsonb_to_recordset(work.worker_plan) AS plan(group_id uuid,release_id text,template_id uuid,template_revision integer)
    JOIN vmotter.vks_worker_groups g ON g.id=plan.group_id AND g.cluster_id=work.cluster_id
    WHERE (g.release_id,g.template_id,g.template_revision) IS DISTINCT FROM
          (plan.release_id,plan.template_id,plan.template_revision)
    ORDER BY g.id LIMIT 1 FOR UPDATE OF g;
    IF NOT FOUND THEN
        UPDATE vmotter.vks_control_plane_patches SET state='succeeded',updated_at=now() WHERE id=work.id;
        RETURN;
    END IF;

    INSERT INTO vmotter.vks_managed_worker_rollouts(
        id,cluster_id,group_id,actor_id,generation,group_revision,release_id,template_id,template_revision,control_plane_upgrade_id
    )
    SELECT gen_random_uuid(),work.cluster_id,group_plan.group_id,work.actor_id,work.generation,group_plan.revision,
           group_plan.release_id,group_plan.template_id,group_plan.template_revision,work.id
    WHERE NOT EXISTS (
        SELECT 1 FROM vmotter.vks_managed_worker_rollouts r
        WHERE r.control_plane_upgrade_id=work.id AND r.group_id=group_plan.group_id
          AND r.state IN ('failed','cancelled')
    )
    ON CONFLICT DO NOTHING;
END;
$$;
