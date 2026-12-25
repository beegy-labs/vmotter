CREATE TABLE IF NOT EXISTS vmotter.vks_managed_worker_rollouts (
    id uuid PRIMARY KEY,
    cluster_id uuid NOT NULL REFERENCES vmotter.vks_clusters(id),
    group_id uuid NOT NULL REFERENCES vmotter.vks_worker_groups(id),
    actor_id uuid NOT NULL REFERENCES vmotter.users(id),
    generation bigint NOT NULL,
    group_revision bigint NOT NULL,
    release_id text NOT NULL REFERENCES vmotter.vks_worker_releases(id),
    template_id uuid NOT NULL REFERENCES vmotter.instance_templates(id),
    template_revision integer NOT NULL,
    victim uuid REFERENCES vmotter.vks_worker_reservations(id),
    replacement uuid REFERENCES vmotter.vks_worker_reservations(id),
    state text NOT NULL DEFAULT 'waiting' CHECK (state IN ('waiting','joining','draining','reverting','succeeded','failed','cancelled')),
    reason text,
    updated_at timestamptz NOT NULL DEFAULT now(),
    CHECK ((victim IS NULL)=(replacement IS NULL))
);
CREATE UNIQUE INDEX IF NOT EXISTS vks_one_managed_worker_rollout ON vmotter.vks_managed_worker_rollouts(cluster_id)
WHERE state IN ('waiting','joining','draining','reverting');

CREATE OR REPLACE FUNCTION vmotter.guard_managed_worker_rollout()
RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE active boolean;
BEGIN
    IF TG_TABLE_NAME='vks_clusters' THEN
        active := (NEW.desired_state,NEW.generation) IS DISTINCT FROM (OLD.desired_state,OLD.generation)
            AND EXISTS (SELECT 1 FROM vmotter.vks_managed_worker_rollouts w WHERE w.cluster_id=NEW.id
                AND w.state IN ('waiting','joining','draining','reverting'));
    ELSE
        active := EXISTS (SELECT 1 FROM vmotter.vks_managed_worker_rollouts w WHERE w.group_id=NEW.id
                AND w.state IN ('waiting','joining','draining','reverting'));
    END IF;
    IF active THEN
        RAISE EXCEPTION 'A managed VKS worker rollout is active' USING ERRCODE='P7402';
    END IF;
    RETURN NEW;
END;
$$;
DROP TRIGGER IF EXISTS vks_managed_worker_rollout_cluster_guard ON vmotter.vks_clusters;
CREATE TRIGGER vks_managed_worker_rollout_cluster_guard BEFORE UPDATE OF desired_state,generation ON vmotter.vks_clusters
FOR EACH ROW EXECUTE FUNCTION vmotter.guard_managed_worker_rollout();
DROP TRIGGER IF EXISTS vks_managed_worker_rollout_group_guard ON vmotter.vks_worker_groups;
CREATE TRIGGER vks_managed_worker_rollout_group_guard BEFORE UPDATE OF desired_count,retirement_requested_at
ON vmotter.vks_worker_groups FOR EACH ROW EXECUTE FUNCTION vmotter.guard_managed_worker_rollout();

CREATE OR REPLACE FUNCTION vmotter.advance_managed_worker_rollout(allowed_subnets uuid[])
RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    work record;
    victim_id uuid;
    replacement_id uuid;
    surge_port uuid;
    confirmed bigint;
    budget record;
BEGIN
    PERFORM 1 FROM vmotter.vks_quota_policies WHERE scope='global' AND target='' FOR UPDATE;
    IF NOT FOUND THEN RETURN; END IF;
    SELECT w.*,g.project_id,g.subnet_id,g.desired_count,g.vcpus,g.memory_mib,g.root_disk_gib,g.data_disk_gib,
           c.kubernetes_version,c.observed_state
    INTO work
    FROM vmotter.vks_managed_worker_rollouts w
    JOIN vmotter.vks_clusters c ON c.id=w.cluster_id AND c.generation=w.generation AND c.desired_state='present'
    JOIN vmotter.vks_worker_groups g ON g.id=w.group_id AND g.cluster_id=c.id AND g.revision=w.group_revision
    WHERE w.state IN ('waiting','joining','draining','reverting') AND g.subnet_id=ANY(allowed_subnets)
    ORDER BY w.updated_at,w.id LIMIT 1 FOR UPDATE OF c,g,w SKIP LOCKED;
    IF NOT FOUND THEN RETURN; END IF;
    UPDATE vmotter.vks_managed_worker_rollouts SET updated_at=clock_timestamp() WHERE id=work.id;
    IF work.observed_state<>'ready' THEN RETURN; END IF;

    IF work.state='reverting' THEN
        IF EXISTS (SELECT 1 FROM vmotter.vks_worker_retirements WHERE reservation_id=work.replacement AND phase='released') THEN
            UPDATE vmotter.vks_managed_worker_rollouts SET state='failed',reason='replacement_failed' WHERE id=work.id;
        END IF;
        RETURN;
    END IF;
    IF work.state='draining' THEN
        IF EXISTS (SELECT 1 FROM vmotter.vks_worker_retirements WHERE reservation_id=work.victim AND phase='released') THEN
            UPDATE vmotter.vks_managed_worker_rollouts SET state='waiting',victim=NULL,replacement=NULL,reason=NULL WHERE id=work.id;
        END IF;
        RETURN;
    END IF;
    SELECT count(DISTINCT r.node_uid) INTO confirmed
    FROM vmotter.vks_worker_reservations r
    JOIN vmotter.vks_node_observations o ON o.cluster_id=work.cluster_id AND o.generation=work.generation
         AND o.checked_at>now()-interval '90 seconds'
    WHERE r.group_id=work.group_id AND r.state='ready'
      AND EXISTS (
        SELECT 1 FROM jsonb_to_recordset(o.nodes) AS n(uid uuid,ready boolean,master boolean)
        WHERE n.uid=r.node_uid AND n.ready AND NOT n.master
      );

    IF work.state='joining' THEN
        IF EXISTS (SELECT 1 FROM vmotter.vks_worker_reservations WHERE id=work.replacement AND state='failed') THEN
            INSERT INTO vmotter.vks_worker_retirements(reservation_id,cluster_id,cluster_generation,requested_by,phase)
            VALUES (work.replacement,work.cluster_id,work.generation,work.actor_id,'inspect_vm') ON CONFLICT DO NOTHING;
            UPDATE vmotter.vks_worker_reservations SET state='reclaiming' WHERE id=work.replacement AND state='failed';
            UPDATE vmotter.vks_managed_worker_rollouts SET state='reverting',reason='replacement_failed' WHERE id=work.id;
            RETURN;
        END IF;
        IF confirmed < work.desired_count::bigint+1 OR NOT EXISTS (
            SELECT 1 FROM vmotter.vks_worker_reservations r
            JOIN vmotter.vks_node_observations o ON o.cluster_id=work.cluster_id AND o.generation=work.generation
              AND o.checked_at>now()-interval '90 seconds'
            WHERE r.id=work.replacement AND r.state='ready' AND EXISTS (
                SELECT 1 FROM jsonb_to_recordset(o.nodes) AS n(uid uuid,ready boolean,master boolean)
                WHERE n.uid=r.node_uid AND n.ready AND NOT n.master
            )
        ) THEN
            UPDATE vmotter.vks_managed_worker_rollouts SET reason='replacement_not_confirmed' WHERE id=work.id;
            RETURN;
        END IF;
        INSERT INTO vmotter.vks_worker_retirements(reservation_id,cluster_id,cluster_generation,requested_by,phase)
        SELECT r.id,work.cluster_id,work.generation,work.actor_id,'awaiting_drain'
        FROM vmotter.vks_worker_reservations r WHERE r.id=work.victim AND r.state='ready' AND r.node_uid IS NOT NULL
        ON CONFLICT DO NOTHING;
        IF FOUND THEN
            UPDATE vmotter.vks_managed_worker_rollouts SET state='draining',reason=NULL WHERE id=work.id;
        END IF;
        RETURN;
    END IF;

    IF NOT EXISTS (
        SELECT 1 FROM vmotter.vks_worker_releases l JOIN vmotter.instance_templates t ON t.image=l.image
        WHERE l.id=work.release_id AND l.enabled AND l.kubernetes_version=work.kubernetes_version
          AND t.id=work.template_id AND t.revision=work.template_revision AND t.enabled
          AND (t.vcpus,t.memory_mib,t.root_disk_gib,t.data_disk_gib)=
              (work.vcpus,work.memory_mib,work.root_disk_gib,work.data_disk_gib)
    ) THEN
        UPDATE vmotter.vks_managed_worker_rollouts SET reason='release_changed' WHERE id=work.id;
        RETURN;
    END IF;
    SELECT r.id INTO victim_id FROM vmotter.vks_worker_reservations r
    WHERE r.group_id=work.group_id AND r.state<>'released' AND r.rollout_release_id IS DISTINCT FROM work.release_id
    ORDER BY r.created_at,r.id LIMIT 1 FOR UPDATE;
    IF NOT FOUND THEN
        UPDATE vmotter.vks_worker_groups SET release_id=work.release_id,template_id=work.template_id,
            template_revision=work.template_revision,revision=revision+1 WHERE id=work.group_id;
        UPDATE vmotter.vks_managed_worker_rollouts SET state='succeeded',reason=NULL WHERE id=work.id;
        RETURN;
    END IF;
    IF confirmed < work.desired_count OR EXISTS (
       SELECT 1 FROM vmotter.vks_worker_reservations r WHERE r.group_id=work.group_id AND r.state NOT IN ('ready','released')
    ) THEN
        UPDATE vmotter.vks_managed_worker_rollouts SET reason='workers_not_confirmed' WHERE id=work.id;
        RETURN;
    END IF;
    PERFORM 1 FROM vmotter.projects WHERE id=work.project_id FOR UPDATE;
    SELECT q.vm_limit,q.vcpu_limit,q.memory_mib_limit,q.storage_gib_limit,
       count(a.project_id) AS workers,coalesce(sum(a.vcpus),0) AS cpu,
       coalesce(sum(a.memory_mib),0) AS memory,coalesce(sum(a.root_disk_gib::bigint+a.data_disk_gib),0) AS disk
    INTO budget FROM vmotter.project_compute_quotas q
    LEFT JOIN vmotter.project_compute_allocations a ON a.project_id=q.project_id
    WHERE q.project_id=work.project_id GROUP BY q.project_id;
    IF NOT FOUND OR budget.workers+1>budget.vm_limit OR budget.cpu+work.vcpus>budget.vcpu_limit
       OR budget.memory+work.memory_mib>budget.memory_mib_limit
       OR budget.disk+work.root_disk_gib+work.data_disk_gib>budget.storage_gib_limit THEN
        UPDATE vmotter.vks_managed_worker_rollouts SET reason='surge_budget_unavailable' WHERE id=work.id;
        RETURN;
    END IF;
    replacement_id := gen_random_uuid();
    surge_port := vmotter.reserve_vm_address(work.subnet_id,replacement_id);
    IF surge_port IS NULL THEN
        UPDATE vmotter.vks_managed_worker_rollouts SET reason='surge_address_unavailable' WHERE id=work.id;
        RETURN;
    END IF;
    INSERT INTO vmotter.vks_worker_reservations(id,group_id,project_id,port_id,rollout_release_id,rollout_template_id)
    VALUES (replacement_id,work.group_id,work.project_id,surge_port,work.release_id,work.template_id);
    UPDATE vmotter.vks_managed_worker_rollouts SET state='joining',victim=victim_id,
        replacement=replacement_id,reason=NULL WHERE id=work.id;
END;
$$;
