ALTER TABLE vmotter.vks_worker_groups
    ADD COLUMN IF NOT EXISTS retirement_requested_at timestamptz;
ALTER TABLE vmotter.vks_cluster_operations
    ADD COLUMN IF NOT EXISTS preserve_data boolean;

CREATE TABLE IF NOT EXISTS vmotter.vks_worker_retirements (
    reservation_id uuid PRIMARY KEY REFERENCES vmotter.vks_worker_reservations(id),
    cluster_id uuid NOT NULL REFERENCES vmotter.vks_clusters(id),
    cluster_generation bigint NOT NULL CHECK (cluster_generation>0),
    requested_by uuid NOT NULL REFERENCES vmotter.users(id),
    phase text NOT NULL CHECK (phase IN ('awaiting_provisioning','awaiting_drain','inspect_vm','awaiting_port','released')),
    requested_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);

-- A reserved address must be marked before it is included in an Edge DHCP offer.
-- Accept the existing authenticated withdrawal acknowledgement for a retiring
-- worker. Unrelated deletions and early IPAM releases still fail closed.
CREATE OR REPLACE FUNCTION vmotter.protect_vks_worker_port()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.released_at IS DISTINCT FROM OLD.released_at
        AND EXISTS (
            SELECT 1 FROM vmotter.vks_worker_reservations r
            LEFT JOIN vmotter.vks_worker_retirements t ON t.reservation_id=r.id
            WHERE r.port_id=OLD.id AND r.state<>'released'
              AND NOT (r.state='reclaiming' AND coalesce(t.phase='awaiting_port',false)
                AND OLD.edge_withdrawal_required AND OLD.edge_withdrawn_at IS NULL
                AND OLD.edge_withdrawal_offer IS NOT NULL AND NEW.edge_withdrawn_at IS NOT NULL
                AND NEW.released_at IS NOT NULL AND OLD.withdrawn_at<now()-interval '1 hour')
        ) THEN
        RAISE EXCEPTION 'VKS worker reservation still holds this port' USING ERRCODE = '23514';
    END IF;
    RETURN NEW;
END;
$$;

-- All callers lock the cluster and the group before selecting victims.
CREATE OR REPLACE FUNCTION vmotter.plan_vks_worker_retirement(
    actor uuid, group_ref uuid, cluster_ref uuid, epoch bigint, amount integer
) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    target record;
    selected integer := 0;
    phase text;
BEGIN
    FOR target IN
        SELECT r.id,r.port_id,r.state,j.id AS job_id,p.edge_withdrawal_required,
               EXISTS (SELECT 1 FROM vmotter.network_port_bindings b WHERE b.port_id=p.id) AS has_binding
        FROM vmotter.vks_worker_reservations r
        JOIN vmotter.network_ports p ON p.id=r.port_id
        LEFT JOIN vmotter.jobs j ON j.managed_vks_worker_id=r.id
        LEFT JOIN vmotter.vks_worker_retirements retired ON retired.reservation_id=r.id
        WHERE r.group_id=group_ref AND r.state<>'released' AND retired.reservation_id IS NULL
        ORDER BY CASE r.state WHEN 'awaiting_host' THEN 0 WHEN 'failed' THEN 1 WHEN 'provisioning' THEN 2
                 WHEN 'joining' THEN 3 ELSE 4 END,r.created_at DESC,r.id
        LIMIT amount FOR UPDATE OF r,p
    LOOP
        selected := selected+1;
        phase := CASE
            WHEN target.state='awaiting_host' AND target.job_id IS NULL AND NOT target.has_binding
                THEN CASE WHEN target.edge_withdrawal_required THEN 'awaiting_port' ELSE 'released' END
            WHEN target.state='provisioning' THEN 'awaiting_provisioning'
            WHEN target.state='failed' OR target.job_id IS NULL THEN 'inspect_vm'
            ELSE 'awaiting_drain' END;
        INSERT INTO vmotter.vks_worker_retirements(reservation_id,cluster_id,cluster_generation,requested_by,phase)
        VALUES (target.id,cluster_ref,epoch,actor,phase);
        IF phase='released' THEN
            UPDATE vmotter.vks_worker_reservations SET state='released' WHERE id=target.id;
            UPDATE vmotter.network_ports SET withdrawn_at=now(),released_at=now() WHERE id=target.port_id;
        ELSIF phase='awaiting_port' THEN
            UPDATE vmotter.vks_worker_reservations SET state='reclaiming' WHERE id=target.id;
            UPDATE vmotter.network_ports SET withdrawn_at=coalesce(withdrawn_at,now()) WHERE id=target.port_id;
        ELSIF phase NOT IN ('awaiting_provisioning','awaiting_drain') THEN
            UPDATE vmotter.vks_worker_reservations SET state='reclaiming' WHERE id=target.id;
        END IF;
        -- Keep live worker state for diagnostics and permit the VM execution
        -- to finish. A retirement record fences out new placement and joins.
    END LOOP;
    IF selected<>amount THEN
        RAISE EXCEPTION 'VKS worker inventory changed before retirement' USING ERRCODE = 'P7402';
    END IF;
END;
$$;

CREATE OR REPLACE FUNCTION vmotter.request_vks_worker_scale_in(
    actor uuid, project text, cluster uuid, group_name text, expected_group uuid, workers integer,
    expected_revision bigint, remove_group boolean
) RETURNS TABLE (group_id uuid, revision bigint)
LANGUAGE plpgsql AS $$
DECLARE
    target vmotter.vks_clusters%ROWTYPE;
    grp vmotter.vks_worker_groups%ROWTYPE;
BEGIN
    IF workers IS NULL OR workers<0 OR expected_revision IS NULL OR expected_group IS NULL
       OR remove_group IS NULL OR (remove_group AND workers<>0) THEN
        RAISE EXCEPTION 'Invalid VKS retirement scope' USING ERRCODE = '22023';
    END IF;
    PERFORM 1 FROM vmotter.vks_quota_policies p WHERE p.scope='global' AND p.target='' FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'VKS installation quota is missing' USING ERRCODE = '55000';
    END IF;
    PERFORM 1 FROM vmotter.users u JOIN vmotter.project_members m ON m.user_id=u.id
    WHERE u.id=actor AND u.enabled AND m.project_id=project AND m.role='operator' FOR SHARE OF u,m;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'VKS requires an active project operator' USING ERRCODE = '42501';
    END IF;
    PERFORM 1 FROM vmotter.projects p WHERE p.id=project FOR UPDATE;
    SELECT * INTO target FROM vmotter.vks_clusters c
    WHERE c.id=cluster AND c.project_id=project AND c.kind='managed'
      AND c.desired_state='present' AND c.observed_state='ready' FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'Managed VKS cluster is unavailable' USING ERRCODE = 'P7403';
    END IF;
    SELECT * INTO grp FROM vmotter.vks_worker_groups g
    WHERE g.cluster_id=cluster AND g.project_id=project AND g.name=group_name
      AND g.id=expected_group AND g.retired_at IS NULL FOR UPDATE;
    IF NOT FOUND OR workers>grp.desired_count OR (grp.retirement_requested_at IS NOT NULL AND NOT remove_group) THEN
        RAISE EXCEPTION 'VKS worker retirement scope changed' USING ERRCODE = 'P7402';
    END IF;
    IF workers=grp.desired_count AND (NOT remove_group OR grp.retirement_requested_at IS NOT NULL) THEN
        RETURN QUERY SELECT grp.id,grp.revision;
        RETURN;
    END IF;
    IF grp.revision<>expected_revision THEN
        RAISE EXCEPTION 'VKS worker group revision changed' USING ERRCODE = 'P7402';
    END IF;
    PERFORM vmotter.plan_vks_worker_retirement(actor,grp.id,cluster,target.generation,grp.desired_count-workers);
    UPDATE vmotter.vks_worker_groups g SET desired_count=workers,revision=g.revision+1,
        retirement_requested_at=CASE WHEN remove_group THEN now() END
    WHERE g.id=grp.id RETURNING * INTO grp;
    RETURN QUERY SELECT grp.id,grp.revision;
END;
$$;

CREATE OR REPLACE FUNCTION vmotter.request_vks_cluster_deletion(
    actor uuid, project text, cluster uuid, expected_generation bigint,
    request_key text, confirmation uuid, retain boolean
) RETURNS uuid LANGUAGE plpgsql AS $$
DECLARE
    target vmotter.vks_clusters%ROWTYPE;
    grp record;
    previous record;
    op_id uuid;
    digest bytea;
    next_generation bigint;
BEGIN
    IF cluster IS NULL OR confirmation IS DISTINCT FROM cluster OR retain IS NULL
       OR expected_generation IS NULL OR request_key IS NULL OR length(request_key) NOT BETWEEN 1 AND 128 THEN
        RAISE EXCEPTION 'Invalid VKS deletion scope' USING ERRCODE = '22023';
    END IF;
    PERFORM 1 FROM vmotter.vks_quota_policies p WHERE p.scope='global' AND p.target='' FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'VKS installation quota is missing' USING ERRCODE = '55000';
    END IF;
    PERFORM 1 FROM vmotter.users u JOIN vmotter.project_members m ON m.user_id=u.id
    WHERE u.id=actor AND u.enabled AND m.project_id=project AND m.role='operator' FOR SHARE OF u,m;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'VKS requires an active project operator' USING ERRCODE = '42501';
    END IF;
    PERFORM 1 FROM vmotter.projects p WHERE p.id=project FOR UPDATE;
    SELECT * INTO target FROM vmotter.vks_clusters c
    WHERE c.id=cluster AND c.project_id=project AND c.kind='managed' AND c.owner_user_id=actor FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'Only the managed cluster owner may request deletion' USING ERRCODE = '42501';
    END IF;
    digest := sha256(convert_to(jsonb_build_object('cluster',cluster,'generation',expected_generation,'retain',retain)::text,'UTF8'));
    SELECT op.id,op.actor_user_id,op.kind,op.request_hash INTO previous
    FROM vmotter.vks_cluster_operations op WHERE op.project_id=project AND op.idempotency_key=request_key;
    IF FOUND THEN
        IF previous.actor_user_id<>actor OR previous.kind<>'delete' OR previous.request_hash<>digest THEN
            RAISE EXCEPTION 'VKS idempotency key already used' USING ERRCODE = 'P7402';
        END IF;
        RETURN previous.id;
    END IF;
    IF target.generation<>expected_generation OR target.desired_state<>'present'
        OR EXISTS (SELECT 1 FROM vmotter.vks_cluster_operations op
            WHERE op.cluster_id=cluster AND op.state IN ('queued','running'))
        OR EXISTS (SELECT 1 FROM vmotter.vks_worker_retirements t
            JOIN vmotter.jobs j ON j.managed_vks_worker_id=t.reservation_id
            WHERE t.cluster_id=cluster AND j.deletion_state='running') THEN
        RAISE EXCEPTION 'VKS cluster changed or has a running operation' USING ERRCODE = 'P7402';
    END IF;

    next_generation := target.generation+1;
    UPDATE vmotter.vks_clusters SET desired_state='absent',observed_state='retiring',generation=next_generation
    WHERE id=cluster;
    UPDATE vmotter.vks_quota_claims SET state='reclaiming' WHERE cluster_id=cluster;
    UPDATE vmotter.vks_worker_retirements SET cluster_generation=next_generation,updated_at=now()
    WHERE cluster_id=cluster AND phase<>'released';

    FOR grp IN SELECT id,desired_count FROM vmotter.vks_worker_groups
        WHERE cluster_id=cluster AND retired_at IS NULL ORDER BY id FOR UPDATE
    LOOP
        PERFORM vmotter.plan_vks_worker_retirement(actor,grp.id,cluster,next_generation,grp.desired_count);
        UPDATE vmotter.vks_worker_groups SET desired_count=0,revision=revision+1,
            retirement_requested_at=coalesce(retirement_requested_at,now()) WHERE id=grp.id;
    END LOOP;

    INSERT INTO vmotter.vks_cluster_operations(cluster_id,project_id,actor_user_id,idempotency_key,
        request_hash,generation,kind,preserve_data)
    VALUES (cluster,project,actor,request_key,digest,next_generation,'delete',retain)
    RETURNING id INTO op_id;
    RETURN op_id;
END;
$$;

CREATE OR REPLACE FUNCTION vmotter.advance_vks_retirement_ledger()
RETURNS void LANGUAGE plpgsql AS $$
BEGIN
    PERFORM 1 FROM vmotter.vks_quota_policies p WHERE p.scope='global' AND p.target='' FOR UPDATE;
    IF NOT FOUND THEN RETURN; END IF;

    UPDATE vmotter.vks_worker_retirements t
    SET phase=CASE WHEN j.status='failed' THEN 'inspect_vm' ELSE 'awaiting_drain' END,updated_at=now()
    FROM vmotter.jobs j, vmotter.vks_clusters c
    WHERE t.phase='awaiting_provisioning' AND t.reservation_id=j.managed_vks_worker_id
      AND c.id=t.cluster_id AND c.generation=t.cluster_generation
      AND j.status IN ('succeeded','failed');

    WITH proven AS (
        SELECT t.reservation_id
        FROM vmotter.vks_worker_retirements t
        JOIN vmotter.vks_clusters c ON c.id=t.cluster_id AND c.generation=t.cluster_generation
        JOIN vmotter.vks_worker_reservations r ON r.id=t.reservation_id AND r.state='reclaiming'
        JOIN vmotter.network_ports p ON p.id=r.port_id
        WHERE t.phase='awaiting_port' AND p.released_at IS NOT NULL
          AND (NOT p.edge_withdrawal_required OR p.edge_withdrawn_at >= p.withdrawn_at)
          AND NOT EXISTS (SELECT 1 FROM vmotter.network_port_bindings b WHERE b.port_id=p.id)
          AND NOT EXISTS (SELECT 1 FROM vmotter.jobs j WHERE j.network_port_id=p.id AND j.deletion_state IS DISTINCT FROM 'deleted')
        FOR UPDATE OF t,r,p
    ), released AS (
        UPDATE vmotter.vks_worker_reservations r SET state='released' FROM proven
        WHERE r.id=proven.reservation_id RETURNING r.id
    )
    UPDATE vmotter.vks_worker_retirements t SET phase='released',updated_at=now()
    FROM released WHERE t.reservation_id=released.id;

    UPDATE vmotter.vks_worker_groups g SET retired_at=now()
    WHERE g.retired_at IS NULL AND g.retirement_requested_at IS NOT NULL
      AND NOT EXISTS (SELECT 1 FROM vmotter.vks_worker_reservations r WHERE r.group_id=g.id AND r.state<>'released');

    -- Retain all cluster claims during full teardown. For a live cluster,
    -- return only worker-only zones whose last reservation was recovered.
    WITH empty_zone AS (
        SELECT p.cluster_id,p.zone_id
        FROM vmotter.vks_cluster_placements p JOIN vmotter.vks_clusters c ON c.id=p.cluster_id
        JOIN vmotter.vks_control_plane_reservations master ON master.cluster_id=c.id
        JOIN vmotter.vks_control_plane_hosts h ON h.id=master.host_id
        WHERE c.desired_state='present' AND p.zone_id<>h.zone_id
            AND NOT EXISTS (
                SELECT 1 FROM vmotter.vks_worker_groups g
                JOIN vmotter.subnets s ON s.id=g.subnet_id
                JOIN vmotter.vks_worker_reservations r ON r.group_id=g.id
                WHERE g.cluster_id=c.id AND s.zone_id=p.zone_id AND r.state<>'released'
            )
    ), withdrawn AS (
        DELETE FROM vmotter.vks_cluster_placements p USING empty_zone z
        WHERE p.cluster_id=z.cluster_id AND p.zone_id=z.zone_id RETURNING p.cluster_id,p.zone_id
    )
    DELETE FROM vmotter.vks_quota_claims q USING withdrawn w
    WHERE q.cluster_id=w.cluster_id AND q.scope='zone' AND q.target=w.zone_id::text;
END;
$$;
