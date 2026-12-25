-- Keep worker placement and control-plane capacity on separate ledgers.
LOCK TABLE vmotter.vks_clusters, vmotter.vks_control_plane_hosts,
    vmotter.vks_control_plane_reservations, vmotter.vks_quota_claims IN SHARE ROW EXCLUSIVE MODE;

DO $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM vmotter.vks_clusters c
        LEFT JOIN vmotter.vks_control_plane_reservations r ON r.cluster_id=c.id
        LEFT JOIN vmotter.vks_control_plane_hosts h ON h.id=r.host_id
        WHERE c.kind='managed' AND c.observed_state<>'absent' AND NOT EXISTS (
            SELECT 1 FROM vmotter.vks_quota_claims q
            JOIN vmotter.vks_quota_claims g ON g.cluster_id=q.cluster_id AND g.scope='global'
            JOIN vmotter.vks_quota_claims u ON u.cluster_id=q.cluster_id AND u.scope='user'
                AND u.target=c.owner_user_id::text
            JOIN vmotter.vks_cluster_placements p ON p.cluster_id=q.cluster_id AND p.zone_id=h.zone_id
            WHERE q.cluster_id=c.id AND q.scope='zone' AND q.target=h.zone_id::text
                AND q.state=g.state AND q.state=u.state AND h.region_id=c.region_id
        )
    ) THEN
        RAISE EXCEPTION 'Cannot identify VKS control plane quota for an active cluster' USING ERRCODE = '23514';
    END IF;
END;
$$;

DROP TRIGGER IF EXISTS vks_check_zone_claim ON vmotter.vks_quota_claims;

DELETE FROM vmotter.vks_quota_claims q
USING vmotter.vks_clusters c, vmotter.vks_control_plane_reservations r, vmotter.vks_control_plane_hosts h
WHERE c.kind='managed' AND c.observed_state<>'absent'
  AND q.cluster_id=c.id AND r.cluster_id=c.id AND h.id=r.host_id
  AND q.scope='zone' AND q.target<>h.zone_id::text;

CREATE UNIQUE INDEX IF NOT EXISTS vks_one_control_plane_zone
    ON vmotter.vks_quota_claims(cluster_id) WHERE scope='zone';

-- Admission creates the host reservation and claims in the same transaction.
-- Final retirement removes both. Check the resulting ledger at commit.
CREATE OR REPLACE FUNCTION vmotter.check_vks_control_plane_zone_claim()
RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    cluster uuid := CASE WHEN TG_OP='DELETE' THEN OLD.cluster_id ELSE NEW.cluster_id END;
BEGIN
    IF EXISTS (SELECT 1 FROM vmotter.vks_quota_claims q WHERE q.cluster_id=cluster)
       AND NOT EXISTS (
           SELECT 1 FROM vmotter.vks_control_plane_reservations r
           JOIN vmotter.vks_control_plane_hosts h ON h.id=r.host_id
           JOIN vmotter.vks_quota_claims q ON q.cluster_id=r.cluster_id
               AND q.scope='zone' AND q.target=h.zone_id::text
           WHERE r.cluster_id=cluster
       ) THEN
        RAISE EXCEPTION 'VKS quota needs a claim in the reserved control plane zone' USING ERRCODE='23514';
    END IF;
    RETURN NULL;
END;
$$;

CREATE CONSTRAINT TRIGGER vks_check_zone_claim
    AFTER INSERT OR UPDATE OR DELETE ON vmotter.vks_quota_claims
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION vmotter.check_vks_control_plane_zone_claim();

DROP TRIGGER IF EXISTS vks_check_reserved_zone ON vmotter.vks_control_plane_reservations;
CREATE CONSTRAINT TRIGGER vks_check_reserved_zone
    AFTER INSERT OR UPDATE OR DELETE ON vmotter.vks_control_plane_reservations
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION vmotter.check_vks_control_plane_zone_claim();

CREATE OR REPLACE FUNCTION vmotter.keep_vks_control_plane_host_location()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'VKS control plane host location is immutable' USING ERRCODE='23514';
END;
$$;
DROP TRIGGER IF EXISTS vks_keep_host_location ON vmotter.vks_control_plane_hosts;
CREATE TRIGGER vks_keep_host_location BEFORE UPDATE OF zone_id,region_id
    ON vmotter.vks_control_plane_hosts FOR EACH ROW
    WHEN ((OLD.region_id,OLD.zone_id) IS DISTINCT FROM (NEW.region_id,NEW.zone_id))
    EXECUTE FUNCTION vmotter.keep_vks_control_plane_host_location();

CREATE OR REPLACE FUNCTION vmotter.reserve_vks_control_plane_quota(cluster uuid)
RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    entry vmotter.vks_clusters%ROWTYPE;
    exceeded record;
    control_plane_zone uuid;
BEGIN
    IF current_setting('transaction_isolation') <> 'read committed' THEN
        RAISE EXCEPTION 'VKS reservations require read committed isolation' USING ERRCODE = '25000';
    END IF;
    PERFORM 1 FROM vmotter.vks_quota_policies WHERE scope='global' AND target='' FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'VKS installation quota is missing' USING ERRCODE = '55000';
    END IF;

    SELECT * INTO entry FROM vmotter.vks_clusters
    WHERE id=cluster AND kind='managed' AND desired_state='present'
      AND observed_state IN ('unknown','provisioning','ready','degraded') FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'Invalid managed VKS cluster' USING ERRCODE = '22023';
    END IF;
    SELECT h.zone_id INTO control_plane_zone
    FROM vmotter.vks_control_plane_reservations r
    JOIN vmotter.vks_control_plane_hosts h ON h.id=r.host_id
    WHERE r.cluster_id=cluster AND h.region_id=entry.region_id AND EXISTS (
        SELECT 1 FROM vmotter.subnets s
        WHERE s.zone_id=h.zone_id AND s.vpc_id=entry.vpc_id AND s.region_id=entry.region_id
    );
    IF NOT FOUND THEN
        RAISE EXCEPTION 'Invalid VKS control plane placement' USING ERRCODE = '22023';
    END IF;

    -- New claims participate together. An exception rolls back all of them.
    WITH requested(scope,target) AS (
        VALUES ('global',''), ('project',entry.project_id), ('user',entry.owner_user_id::text),
               ('region',entry.region_id::text), ('vpc',entry.vpc_id::text),
               ('zone',control_plane_zone::text)
    ), added AS (
        INSERT INTO vmotter.vks_quota_claims(cluster_id,scope,target)
        SELECT cluster,r.scope,r.target FROM requested r
        ON CONFLICT (cluster_id,scope,target) DO NOTHING
        RETURNING scope,target
    )
    SELECT a.scope,a.target INTO exceeded FROM added a
    LEFT JOIN vmotter.vks_quota_policies exact ON exact.scope=a.scope AND exact.target=a.target
    LEFT JOIN vmotter.vks_quota_policies defaults ON defaults.scope=a.scope AND defaults.target=''
    WHERE (SELECT count(*) FROM vmotter.vks_quota_claims c WHERE c.scope=a.scope AND c.target=a.target)
          >= coalesce(exact.maximum,defaults.maximum)
    ORDER BY a.scope,a.target LIMIT 1;

    IF FOUND THEN
        RAISE EXCEPTION 'VKS cluster quota exceeded for %', exceeded.scope USING ERRCODE = 'P7401', DETAIL = exceeded.scope;
    END IF;

    INSERT INTO vmotter.vks_cluster_placements(cluster_id,zone_id)
    VALUES (cluster,control_plane_zone) ON CONFLICT DO NOTHING;
END;
$$;

-- Admission for a managed control plane with zero workers. Operator verification
-- is persisted separately. This transaction never makes an infrastructure call.
CREATE OR REPLACE FUNCTION vmotter.admit_vks_cluster(
    actor uuid, project text, request_key text, cluster_name text,
    region uuid, vpc uuid, version text, fixed_zone uuid
) RETURNS TABLE (cluster_id uuid, operation_id uuid)
LANGUAGE plpgsql AS $$
DECLARE
    candidate record;
    previous record;
    digest bytea;
    selected_cluster uuid;
    selected_operation uuid;
    rejected_scope text;
BEGIN
    IF current_setting('transaction_isolation') <> 'read committed' THEN
        RAISE EXCEPTION 'VKS admission requires read committed isolation' USING ERRCODE = '25000';
    END IF;
    IF actor IS NULL OR project IS NULL OR request_key IS NULL OR cluster_name IS NULL
        OR region IS NULL OR vpc IS NULL OR version IS NULL
        OR length(request_key) NOT BETWEEN 1 AND 128 OR length(btrim(cluster_name)) NOT BETWEEN 1 AND 63
        OR version !~ '^[0-9]+\.[0-9]+\.[0-9]+$' THEN
        RAISE EXCEPTION 'Invalid VKS create request' USING ERRCODE = '22023';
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

    digest := sha256(convert_to(jsonb_build_object(
        'name',btrim(cluster_name),'region',region,'vpc',vpc,'version',version,'zone',fixed_zone
    )::text,'UTF8'));
    SELECT op.id,op.cluster_id,op.kind,op.request_hash,c.owner_user_id INTO previous
    FROM vmotter.vks_cluster_operations op JOIN vmotter.vks_clusters c ON c.id=op.cluster_id
    WHERE op.project_id=project AND op.idempotency_key=request_key;
    IF FOUND THEN
        IF previous.kind <> 'create' OR previous.owner_user_id <> actor OR previous.request_hash <> digest THEN
            RAISE EXCEPTION 'VKS idempotency key already used' USING ERRCODE = 'P7402';
        END IF;
        RETURN QUERY SELECT previous.cluster_id,previous.id;
        RETURN;
    END IF;

    PERFORM 1 FROM vmotter.vpcs v WHERE v.id=vpc AND v.project_id=project AND v.region_id=region FOR KEY SHARE;
    IF NOT FOUND OR (fixed_zone IS NOT NULL AND NOT EXISTS (
        SELECT 1 FROM vmotter.subnets s WHERE s.vpc_id=vpc AND s.region_id=region AND s.zone_id=fixed_zone
    )) THEN
        RAISE EXCEPTION 'Invalid VKS network placement' USING ERRCODE = '22023';
    END IF;

    FOR candidate IN
        SELECT h.id,h.zone_id FROM vmotter.vks_control_plane_hosts h
        WHERE h.region_id=region AND (fixed_zone IS NULL OR h.zone_id=fixed_zone)
          AND h.kubernetes_version=version AND h.state='eligible'
          AND h.verified_at > now()-interval '24 hours'
          AND EXISTS (SELECT 1 FROM vmotter.subnets s
              WHERE s.vpc_id=vpc AND s.region_id=region AND s.zone_id=h.zone_id)
          AND NOT EXISTS (SELECT 1 FROM vmotter.vks_control_plane_reservations r WHERE r.host_id=h.id)
        ORDER BY h.zone_id,h.id FOR UPDATE OF h
    LOOP
        BEGIN
            INSERT INTO vmotter.vks_clusters(kind,name,project_id,owner_user_id,region_id,vpc_id,kubernetes_version,desired_state)
            VALUES ('managed',btrim(cluster_name),project,actor,region,vpc,version,'present')
            RETURNING id INTO selected_cluster;
            INSERT INTO vmotter.vks_control_plane_reservations(cluster_id,host_id)
            VALUES (selected_cluster,candidate.id);
            PERFORM vmotter.reserve_vks_control_plane_quota(selected_cluster);
            INSERT INTO vmotter.vks_cluster_operations(cluster_id,project_id,actor_user_id,idempotency_key,request_hash,generation,kind)
            VALUES (selected_cluster,project,actor,request_key,digest,1,'create') RETURNING id INTO selected_operation;
            RETURN QUERY SELECT selected_cluster,selected_operation;
            RETURN;
        EXCEPTION WHEN SQLSTATE 'P7401' THEN
            GET STACKED DIAGNOSTICS rejected_scope = PG_EXCEPTION_DETAIL;
            -- The failed candidate's cluster and claims were rolled back with the subtransaction.
            IF rejected_scope IS DISTINCT FROM 'zone' THEN
                RAISE;
            END IF;
        END;
    END LOOP;
    IF rejected_scope IS NOT NULL THEN
        RAISE EXCEPTION 'VKS cluster quota exceeded for zone' USING ERRCODE = 'P7401', DETAIL = 'zone';
    END IF;
    IF EXISTS (
        SELECT 1 FROM vmotter.vks_control_plane_hosts h
        WHERE h.region_id=region AND (fixed_zone IS NULL OR h.zone_id=fixed_zone)
          AND h.kubernetes_version=version AND h.state IN ('registered','eligible')
          AND (h.verified_at IS NULL OR h.verified_at <= now()-interval '24 hours')
          AND EXISTS (SELECT 1 FROM vmotter.subnets s
              WHERE s.vpc_id=vpc AND s.region_id=region AND s.zone_id=h.zone_id)
          AND NOT EXISTS (SELECT 1 FROM vmotter.vks_control_plane_reservations r WHERE r.host_id=h.id)
    ) THEN
        RAISE EXCEPTION 'VKS control plane host evidence is unavailable' USING ERRCODE = '55000';
    END IF;
    RAISE EXCEPTION 'No eligible VKS control plane host available' USING ERRCODE = 'P7403';
END;
$$;

CREATE OR REPLACE FUNCTION vmotter.reserve_vks_worker_group(
    actor uuid, project text, cluster uuid, group_name text, subnet uuid,
    release text, template uuid, template_rev integer, workers integer, expected_revision bigint
) RETURNS TABLE (group_id uuid, revision bigint)
LANGUAGE plpgsql AS $$
DECLARE
    target vmotter.vks_clusters%ROWTYPE;
    sizing vmotter.instance_templates%ROWTYPE;
    current_group vmotter.vks_worker_groups%ROWTYPE;
    budget vmotter.project_compute_quotas%ROWTYPE;
    used record;
    delta integer;
    worker uuid;
    zone uuid;
    port uuid;
BEGIN
    IF current_setting('transaction_isolation') <> 'read committed' THEN
        RAISE EXCEPTION 'VKS reservations require read committed isolation' USING ERRCODE = '25000';
    END IF;
    IF workers IS NULL OR workers<0 OR group_name IS NULL
       OR group_name !~ '^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$' THEN
        RAISE EXCEPTION 'Invalid VKS worker group' USING ERRCODE = '22023';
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

    SELECT * INTO current_group FROM vmotter.vks_worker_groups g
    WHERE g.cluster_id=cluster AND g.name=group_name AND g.retired_at IS NULL FOR UPDATE;
    IF FOUND THEN
        IF current_group.retirement_requested_at IS NOT NULL THEN
            RAISE EXCEPTION 'VKS worker group is retiring' USING ERRCODE = 'P7402';
        END IF;
        IF (current_group.subnet_id,current_group.release_id,current_group.template_id,current_group.template_revision)
            IS DISTINCT FROM (subnet,release,template,template_rev) THEN
            RAISE EXCEPTION 'VKS worker group placement or release changed' USING ERRCODE = 'P7402';
        END IF;
        IF workers=current_group.desired_count THEN
            RETURN QUERY SELECT current_group.id,current_group.revision;
            RETURN;
        END IF;
        IF current_group.revision IS DISTINCT FROM expected_revision THEN
            RAISE EXCEPTION 'VKS worker group revision changed' USING ERRCODE = 'P7402';
        END IF;
        IF workers<current_group.desired_count THEN
            RAISE EXCEPTION 'VKS worker scale-in requires retirement' USING ERRCODE = 'P7402';
        END IF;
    ELSIF expected_revision IS NOT NULL THEN
        RAISE EXCEPTION 'VKS worker group no longer exists' USING ERRCODE = 'P7402';
    END IF;

    SELECT s.zone_id INTO zone FROM vmotter.subnets s
    WHERE s.id=subnet AND s.vpc_id=target.vpc_id AND s.region_id=target.region_id AND NOT s.external_dhcp FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'Invalid VKS worker subnet' USING ERRCODE = '22023';
    END IF;
    SELECT t.* INTO sizing FROM vmotter.instance_templates t
    JOIN vmotter.vks_worker_releases r ON r.image=t.image
    WHERE t.id=template AND t.revision=template_rev AND t.enabled
      AND r.id=release AND r.enabled AND (
        r.kubernetes_version=target.kubernetes_version
        OR (current_group.id IS NOT NULL
            AND split_part(r.kubernetes_version,'.',2)=split_part(target.kubernetes_version,'.',2)
            AND split_part(r.kubernetes_version,'.',3)::numeric<split_part(target.kubernetes_version,'.',3)::numeric)
      );
    IF NOT FOUND THEN
        RAISE EXCEPTION 'Invalid VKS worker release or template' USING ERRCODE = '22023';
    END IF;
    delta := workers-coalesce(current_group.desired_count,0);
    IF delta>0 THEN
        SELECT * INTO budget FROM vmotter.project_compute_quotas q WHERE q.project_id=project;
        SELECT count(*) AS workers,coalesce(sum(a.vcpus),0) AS cpu,
               coalesce(sum(a.memory_mib),0) AS memory,coalesce(sum(a.root_disk_gib::bigint+a.data_disk_gib),0) AS disk
        INTO used FROM vmotter.project_compute_allocations a WHERE a.project_id=project;
        IF used.workers+delta>budget.vm_limit OR used.cpu+delta::bigint*sizing.vcpus>budget.vcpu_limit
           OR used.memory+delta::bigint*sizing.memory_mib>budget.memory_mib_limit
           OR used.disk+delta::bigint*(sizing.root_disk_gib::bigint+sizing.data_disk_gib)>budget.storage_gib_limit THEN
            RAISE EXCEPTION 'Project compute quota exceeded' USING ERRCODE = 'P7401', DETAIL = 'compute';
        END IF;
        INSERT INTO vmotter.vks_cluster_placements(cluster_id,zone_id)
        VALUES (cluster,zone) ON CONFLICT DO NOTHING;
    END IF;

    IF current_group.id IS NULL THEN
        INSERT INTO vmotter.vks_worker_groups(cluster_id,project_id,name,subnet_id,release_id,template_id,
            template_revision,desired_count,vcpus,memory_mib,root_disk_gib,data_disk_gib)
        VALUES (cluster,project,group_name,subnet,release,template,template_rev,workers,
                sizing.vcpus,sizing.memory_mib,sizing.root_disk_gib,sizing.data_disk_gib)
        RETURNING * INTO current_group;
    ELSE
        UPDATE vmotter.vks_worker_groups g SET desired_count=workers,revision=g.revision+1
        WHERE g.id=current_group.id RETURNING * INTO current_group;
    END IF;

    FOR i IN 1..delta LOOP
        worker := gen_random_uuid();
        port := vmotter.reserve_vm_address(subnet,worker);
        IF port IS NULL THEN
            RAISE EXCEPTION 'VKS worker subnet has no available address' USING ERRCODE = 'P7403';
        END IF;
        INSERT INTO vmotter.vks_worker_reservations(id,group_id,project_id,port_id)
        VALUES (worker,current_group.id,project,port);
    END LOOP;
    RETURN QUERY SELECT current_group.id,current_group.revision;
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

    -- Remove placement history for worker-only zones after their reservations are released.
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
            AND NOT EXISTS (
                SELECT 1 FROM vmotter.dedicated_compute_reservations r
                JOIN vmotter.dedicated_compute_hosts h ON h.id=r.host_id
                WHERE r.cluster_id=c.id AND h.zone_id=p.zone_id
            )
    )
    DELETE FROM vmotter.vks_cluster_placements p USING empty_zone z
    WHERE p.cluster_id=z.cluster_id AND p.zone_id=z.zone_id;
END;
$$;

DROP FUNCTION vmotter.reserve_vks_quota(uuid, uuid[]);
