-- Separate catalog and queue for standard kubeadm workers.
CREATE TABLE IF NOT EXISTS vmotter.vks_worker_releases (
    id text PRIMARY KEY CHECK (btrim(id)<>''),
    image text NOT NULL CHECK (btrim(image)<>''),
    image_sha256 text NOT NULL CHECK (image_sha256 ~ '^[a-f0-9]{64}$'),
    kubernetes_version text NOT NULL CHECK (kubernetes_version ~ '^1\.[0-9]+\.[0-9]+$'),
    enabled boolean NOT NULL DEFAULT true
);

CREATE OR REPLACE FUNCTION vmotter.preserve_vks_worker_release()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF (NEW.id,NEW.image,NEW.image_sha256,NEW.kubernetes_version)
       IS DISTINCT FROM (OLD.id,OLD.image,OLD.image_sha256,OLD.kubernetes_version) THEN
        RAISE EXCEPTION 'Publish a new VKS worker release to change the image or version' USING ERRCODE = '23514';
    END IF;
    RETURN NEW;
END;
$$;
DROP TRIGGER IF EXISTS preserve_vks_worker_release ON vmotter.vks_worker_releases;
CREATE TRIGGER preserve_vks_worker_release
    BEFORE UPDATE ON vmotter.vks_worker_releases
    FOR EACH ROW EXECUTE FUNCTION vmotter.preserve_vks_worker_release();

CREATE TABLE IF NOT EXISTS vmotter.vks_worker_groups (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    cluster_id uuid NOT NULL,
    project_id text NOT NULL,
    name text NOT NULL CHECK (name ~ '^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$'),
    subnet_id uuid NOT NULL REFERENCES vmotter.subnets(id),
    release_id text NOT NULL REFERENCES vmotter.vks_worker_releases(id),
    template_id uuid NOT NULL REFERENCES vmotter.instance_templates(id),
    template_revision integer NOT NULL,
    desired_count integer NOT NULL DEFAULT 0 CHECK (desired_count>=0),
    vcpus integer NOT NULL CHECK (vcpus>0),
    memory_mib integer NOT NULL CHECK (memory_mib>0),
    root_disk_gib integer NOT NULL CHECK (root_disk_gib>0),
    data_disk_gib integer NOT NULL CHECK (data_disk_gib>=0),
    revision bigint NOT NULL DEFAULT 1 CHECK (revision>0),
    retired_at timestamptz,
    FOREIGN KEY (cluster_id,project_id) REFERENCES vmotter.vks_clusters(id,project_id),
    UNIQUE (id,project_id)
);
CREATE UNIQUE INDEX IF NOT EXISTS vks_active_worker_group_name
    ON vmotter.vks_worker_groups(cluster_id,name) WHERE retired_at IS NULL;

CREATE TABLE IF NOT EXISTS vmotter.vks_worker_reservations (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    group_id uuid NOT NULL,
    project_id text NOT NULL,
    port_id uuid NOT NULL UNIQUE REFERENCES vmotter.network_ports(id),
    state text NOT NULL DEFAULT 'awaiting_host'
        CHECK (state IN ('awaiting_host','provisioning','joining','ready','reclaiming','released','failed')),
    created_at timestamptz NOT NULL DEFAULT now(),
    FOREIGN KEY (group_id,project_id) REFERENCES vmotter.vks_worker_groups(id,project_id)
);
CREATE INDEX IF NOT EXISTS vks_worker_reservation_budget
    ON vmotter.vks_worker_reservations(project_id,group_id) WHERE state<>'released';

-- Both VM paths consume the existing project quota. Standard workers stay out
-- of the shared executor while their port and compute budget remain reserved.
CREATE OR REPLACE VIEW vmotter.project_compute_allocations AS
    SELECT j.project_id,j.vcpus,j.memory_mib,j.root_disk_gib,j.data_disk_gib
    FROM vmotter.jobs j WHERE j.monitoring_slot IS NULL AND j.deletion_state IS DISTINCT FROM 'deleted'
    UNION ALL
    SELECT r.project_id,g.vcpus,g.memory_mib,g.root_disk_gib,g.data_disk_gib
    FROM vmotter.vks_worker_reservations r
    JOIN vmotter.vks_worker_groups g ON g.id=r.group_id AND g.project_id=r.project_id
    WHERE r.state<>'released';

-- The calling transaction locks the subnet row before allocating its addresses.
CREATE OR REPLACE FUNCTION vmotter.reserve_vm_address(subnet uuid, request uuid)
RETURNS uuid LANGUAGE plpgsql AS $$
DECLARE port uuid;
BEGIN
    PERFORM 1 FROM vmotter.subnets s WHERE s.id=subnet FOR UPDATE;
    WITH candidates AS (
                SELECT network(prefix)::inet + 2 AS address FROM vmotter.subnets WHERE id = subnet
                UNION ALL
                SELECT address + 1 FROM vmotter.network_ports WHERE subnet_id = subnet AND released_at IS NULL
            ), free AS (
                SELECT set_masklen(c.address, 32) AS address
                FROM candidates c JOIN vmotter.subnets s ON s.id = subnet
                WHERE set_masklen(c.address, 32) < set_masklen(broadcast(s.prefix), 32)
                  AND NOT EXISTS (
                    SELECT 1 FROM vmotter.network_ports p
                    WHERE p.subnet_id = s.id AND p.address = set_masklen(c.address, 32) AND p.released_at IS NULL
                  )
                ORDER BY c.address LIMIT 1
            )
            INSERT INTO vmotter.network_ports (request_id, subnet_id, address, mac)
            SELECT request, subnet, address,
                ('02' || substr(md5(request::text), 1, 10))::macaddr
            FROM free ON CONFLICT (request_id) DO NOTHING RETURNING id INTO port;
    IF NOT FOUND THEN
        SELECT id INTO port FROM vmotter.network_ports
        WHERE request_id=request AND subnet_id=subnet AND released_at IS NULL;
    END IF;
    RETURN port;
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
        PERFORM vmotter.reserve_vks_quota(cluster,ARRAY[zone]);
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

CREATE OR REPLACE FUNCTION vmotter.protect_vks_worker_port()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.released_at IS DISTINCT FROM OLD.released_at
        AND EXISTS (SELECT 1 FROM vmotter.vks_worker_reservations r WHERE r.port_id=OLD.id AND r.state<>'released') THEN
        RAISE EXCEPTION 'VKS worker reservation still holds this port' USING ERRCODE = '23514';
    END IF;
    RETURN NEW;
END;
$$;
DROP TRIGGER IF EXISTS protect_vks_worker_port ON vmotter.network_ports;
CREATE TRIGGER protect_vks_worker_port
    BEFORE UPDATE OF released_at,withdrawn_at ON vmotter.network_ports
    FOR EACH ROW EXECUTE FUNCTION vmotter.protect_vks_worker_port();
