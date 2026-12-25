CREATE TABLE IF NOT EXISTS vmotter.vks_control_plane_hosts (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    machine_id uuid NOT NULL UNIQUE,
    management_address inet NOT NULL UNIQUE CHECK (
        family(management_address)=4 AND masklen(management_address)=32 AND
        (management_address <<= '10.0.0.0/8'::inet OR
         management_address <<= '172.16.0.0/12'::inet OR
         management_address <<= '192.168.0.0/16'::inet)
    ),
    host_key_fingerprint text NOT NULL CHECK (host_key_fingerprint ~ '^SHA256:[A-Za-z0-9+/]{43}$'),
    region_id uuid NOT NULL REFERENCES vmotter.network_regions(id),
    zone_id uuid NOT NULL,
    kubernetes_version text NOT NULL CHECK (kubernetes_version ~ '^[0-9]+\.[0-9]+\.[0-9]+$'),
    state text NOT NULL DEFAULT 'registered' CHECK (state IN ('registered','eligible','quarantined')),
    revision bigint NOT NULL DEFAULT 1 CHECK (revision > 0),
    registered_by uuid NOT NULL,
    registered_at timestamptz NOT NULL DEFAULT now(),
    verified_by uuid,
    verified_at timestamptz,
    verification_reference text CHECK (length(btrim(verification_reference)) BETWEEN 1 AND 512),
    FOREIGN KEY (zone_id,region_id) REFERENCES vmotter.network_zones(id,region_id),
    CHECK (state <> 'eligible' OR
        (verified_by IS NOT NULL AND verified_at IS NOT NULL AND verification_reference IS NOT NULL))
);

CREATE TABLE IF NOT EXISTS vmotter.vks_control_plane_host_events (
    host_id uuid NOT NULL REFERENCES vmotter.vks_control_plane_hosts(id),
    revision bigint NOT NULL,
    state text NOT NULL CHECK (state IN ('registered','eligible','quarantined')),
    actor_id uuid NOT NULL,
    reference text,
    occurred_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (host_id,revision)
);

CREATE TABLE IF NOT EXISTS vmotter.vks_control_plane_reservations (
    cluster_id uuid PRIMARY KEY REFERENCES vmotter.vks_clusters(id),
    host_id uuid NOT NULL UNIQUE REFERENCES vmotter.vks_control_plane_hosts(id),
    reserved_at timestamptz NOT NULL DEFAULT now()
);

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
            PERFORM vmotter.reserve_vks_quota(selected_cluster,ARRAY[candidate.zone_id]);
            INSERT INTO vmotter.vks_control_plane_reservations(cluster_id,host_id)
            VALUES (selected_cluster,candidate.id);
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
