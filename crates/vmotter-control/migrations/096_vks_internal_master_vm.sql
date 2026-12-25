CREATE TABLE IF NOT EXISTS vmotter.vks_internal_master_vms (
    host_id uuid PRIMARY KEY REFERENCES vmotter.vks_control_plane_hosts(id),
    job_id uuid NOT NULL UNIQUE REFERENCES vmotter.jobs(id),
    vm_id uuid NOT NULL UNIQUE,
    port_id uuid NOT NULL UNIQUE REFERENCES vmotter.network_ports(id),
    edge_checked_at timestamptz,
    retired_at timestamptz
);

ALTER TABLE vmotter.vks_control_plane_hosts ADD COLUMN IF NOT EXISTS retired_at timestamptz;
ALTER TABLE vmotter.vks_control_plane_hosts DROP CONSTRAINT IF EXISTS vks_control_plane_hosts_management_address_key;
CREATE UNIQUE INDEX IF NOT EXISTS vks_control_plane_active_management_address
    ON vmotter.vks_control_plane_hosts(management_address) WHERE retired_at IS NULL;

CREATE OR REPLACE FUNCTION vmotter.bind_vks_internal_master(target_host uuid, vm_job uuid)
RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
    target record;
BEGIN
    SELECT j.id,(j.result->>'id')::uuid AS vm_id,p.id AS port_id INTO target
    FROM vmotter.vks_control_plane_hosts h
    JOIN vmotter.jobs j ON j.id=vm_job
    JOIN vmotter.network_ports p ON p.id=j.network_port_id AND p.address=h.management_address
    JOIN vmotter.network_port_bindings b ON b.port_id=p.id AND b.vm_id::text=j.result->>'id'
    JOIN vmotter.fleet_hosts fleet ON fleet.id=b.host_id AND fleet.worker_name=j.host
    JOIN vmotter.subnets s ON s.id=p.subnet_id
    JOIN vmotter.vpcs v ON v.id=s.vpc_id AND v.project_id=j.project_id
    WHERE h.id=target_host AND h.state='registered' AND j.project_id='default'
      AND j.internal_only AND j.status='succeeded' AND j.deletion_state IS NULL
      AND j.managed_vks_worker_id IS NULL AND j.worker_group_id IS NULL AND j.worker_release_id IS NULL
      AND j.monitoring_slot IS NULL AND p.withdrawn_at IS NULL AND p.released_at IS NULL
    FOR UPDATE OF h,j,p,b;
    IF NOT FOUND THEN RETURN false; END IF;
    INSERT INTO vmotter.vks_internal_master_vms(host_id,job_id,vm_id,port_id)
    VALUES (target_host,target.id,target.vm_id,target.port_id);
    RETURN true;
END;
$$;

CREATE OR REPLACE FUNCTION vmotter.protect_vks_internal_master_vm()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.deletion_state IS DISTINCT FROM NEW.deletion_state
       AND NEW.deletion_state='queued' AND OLD.deletion_state IS DISTINCT FROM 'running'
       AND EXISTS (SELECT 1 FROM vmotter.vks_internal_master_vms vm WHERE vm.job_id=OLD.id)
       AND current_setting('vmotter.vks_master_retirement',true) IS DISTINCT FROM OLD.id::text THEN
        RAISE EXCEPTION 'Retire this VM through its VKS control plane' USING ERRCODE='P7402';
    END IF;
    RETURN NEW;
END;
$$;

DROP TRIGGER IF EXISTS protect_vks_internal_master_vm ON vmotter.jobs;
CREATE TRIGGER protect_vks_internal_master_vm BEFORE UPDATE OF deletion_state ON vmotter.jobs
    FOR EACH ROW EXECUTE FUNCTION vmotter.protect_vks_internal_master_vm();

CREATE OR REPLACE VIEW vmotter.vks_internal_master_retirements AS
SELECT ready.host_id,ready.revision,ready.cluster_id,ready.operation_id,vm.job_id,vm.vm_id,vm.port_id,
       j.deletion_state,p.released_at,host(p.address) AS address
FROM vmotter.vks_returnable_master_hosts ready
JOIN vmotter.vks_internal_master_vms vm ON vm.host_id=ready.host_id AND vm.retired_at IS NULL
JOIN vmotter.jobs j ON j.id=vm.job_id AND j.result->>'id'=vm.vm_id::text AND j.network_port_id=vm.port_id
JOIN vmotter.network_ports p ON p.id=vm.port_id
WHERE j.status='succeeded' AND (j.deletion_state='deleted' OR j.deletion_state IN ('queued','running')
      OR (j.deletion_state='failed' AND j.last_finished_at<now()-interval '1 minute')
      OR (j.deletion_state IS NULL AND EXISTS (
          SELECT 1 FROM vmotter.network_port_bindings b WHERE b.port_id=p.id AND b.vm_id=vm.vm_id
      )));

CREATE OR REPLACE VIEW vmotter.ready_vks_internal_master_deletions AS
SELECT j.id,j.created_at
FROM vmotter.vks_internal_master_retirements r
JOIN vmotter.jobs j ON j.id=r.job_id
JOIN vmotter.network_ports p ON p.id=r.port_id
JOIN vmotter.edge_policy e ON e.id
LEFT JOIN vmotter.gateway_applied gateway ON gateway.id AND gateway.generation=e.generation
WHERE j.deletion_state IN ('queued','running') AND (
    (p.withdrawn_at IS NOT NULL AND NOT EXISTS (SELECT 1 FROM vmotter.network_port_bindings b WHERE b.port_id=p.id))
    OR (e.generation>=j.deletion_edge_generation AND e.status->>'applied'='true'
        AND p.id=ANY(gateway.drained_ports) AND gateway.complete_until>extract(epoch FROM clock_timestamp())
        AND NOT EXISTS (
            SELECT 1 FROM jsonb_each(gateway.routes) AS route
            CROSS JOIN LATERAL jsonb_array_elements_text(route.value->'targets') AS target(socket)
            WHERE split_part(target.socket,':',1)=host(p.address)
        ))
);

CREATE OR REPLACE FUNCTION vmotter.finish_vks_internal_master_retirement(target_host uuid)
RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
    target record;
BEGIN
    PERFORM 1 FROM vmotter.vks_quota_policies p WHERE p.scope='global' AND p.target='' FOR UPDATE;
    IF NOT FOUND THEN RETURN false; END IF;
    SELECT * INTO target FROM vmotter.vks_internal_master_retirements r
    WHERE r.host_id=target_host AND r.deletion_state='deleted' AND r.released_at IS NOT NULL;
    IF NOT FOUND THEN RETURN false; END IF;
    PERFORM 1 FROM vmotter.vks_clusters c WHERE c.id=target.cluster_id FOR UPDATE;
    UPDATE vmotter.vks_internal_master_vms vm SET retired_at=clock_timestamp()
    WHERE vm.host_id=target_host AND vm.retired_at IS NULL;
    IF NOT FOUND THEN RETURN false; END IF;
    UPDATE vmotter.vks_control_plane_hosts SET retired_at=clock_timestamp() WHERE id=target_host;

    DELETE FROM vmotter.vks_control_plane_reservations r WHERE r.host_id=target_host AND r.cluster_id=target.cluster_id;
    DELETE FROM vmotter.vks_cluster_placements p WHERE p.cluster_id=target.cluster_id;
    DELETE FROM vmotter.vks_quota_claims q WHERE q.cluster_id=target.cluster_id;
    UPDATE vmotter.vks_clusters c SET observed_state='absent' WHERE c.id=target.cluster_id;
    UPDATE vmotter.vks_cluster_operations op
    SET state='succeeded',phase='complete',updated_at=clock_timestamp(),lease_token=NULL,lease_until=NULL
    WHERE op.id=target.operation_id;
    RETURN true;
END;
$$;
