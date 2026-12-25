ALTER TABLE vmotter.jobs
    ADD COLUMN IF NOT EXISTS managed_vks_worker_id uuid UNIQUE REFERENCES vmotter.vks_worker_reservations(id)
        CHECK (managed_vks_worker_id IS NULL OR
            (worker_group_id IS NULL AND worker_release_id IS NULL AND monitoring_slot IS NULL
             AND network_port_id IS NOT NULL AND internal_only AND NOT automatic
             AND public_hostname IS NULL AND public_http_port IS NULL AND NOT ssh_tls_enabled));
ALTER TABLE vmotter.vks_worker_reservations ADD COLUMN IF NOT EXISTS fleet_host_id uuid REFERENCES vmotter.fleet_hosts(id);

-- A worker reservation continues to own its budget after materialization.
CREATE OR REPLACE VIEW vmotter.project_compute_allocations AS
    SELECT j.project_id,j.vcpus,j.memory_mib,j.root_disk_gib,j.data_disk_gib
    FROM vmotter.jobs j WHERE j.monitoring_slot IS NULL AND j.deletion_state IS DISTINCT FROM 'deleted'
      AND j.managed_vks_worker_id IS NULL
    UNION ALL
    SELECT r.project_id,g.vcpus,g.memory_mib,g.root_disk_gib,g.data_disk_gib
    FROM vmotter.vks_worker_reservations r
    JOIN vmotter.vks_worker_groups g ON g.id=r.group_id AND g.project_id=r.project_id
    WHERE r.state<>'released';

ALTER TABLE vmotter.vks_worker_reservations
    ADD COLUMN IF NOT EXISTS rollout_release_id text REFERENCES vmotter.vks_worker_releases(id),
    ADD COLUMN IF NOT EXISTS rollout_template_id uuid REFERENCES vmotter.instance_templates(id);

CREATE OR REPLACE FUNCTION vmotter.materialize_vks_worker(id uuid, worker text, private_label text, public_label text)
RETURNS uuid LANGUAGE plpgsql AS $$
DECLARE
    worker_record record;
    node_name text := 'w-' || replace(id::text,'-','');
BEGIN
    SELECT r.project_id,r.port_id,coalesce(r.rollout_template_id,g.template_id) AS template_id,g.vcpus,g.memory_mib,g.root_disk_gib,g.data_disk_gib,
           image.image,h.id AS fleet_host
    INTO worker_record
    FROM vmotter.vks_worker_reservations r
    JOIN vmotter.vks_worker_groups g ON g.id=r.group_id AND g.project_id=r.project_id
    JOIN vmotter.vks_clusters c ON c.id=g.cluster_id AND c.project_id=g.project_id
    JOIN vmotter.vks_worker_releases image ON image.id=coalesce(r.rollout_release_id,g.release_id)
      AND split_part(image.kubernetes_version,'.',2)=split_part(c.kubernetes_version,'.',2)
      AND split_part(image.kubernetes_version,'.',3)::numeric<=split_part(c.kubernetes_version,'.',3)::numeric
    JOIN vmotter.network_ports p ON p.id=r.port_id AND p.subnet_id=g.subnet_id AND p.request_id=r.id
    JOIN vmotter.subnets s ON s.id=p.subnet_id AND s.vpc_id=c.vpc_id AND s.region_id=c.region_id
    JOIN vmotter.fleet_sites site ON site.zone_id=s.zone_id
    JOIN vmotter.fleet_hosts h ON h.site_id=site.id AND h.worker_name=worker
    WHERE r.id=materialize_vks_worker.id AND r.state='awaiting_host'
      AND c.kind='managed' AND c.desired_state='present' AND c.observed_state='ready'
      AND g.retired_at IS NULL AND g.retirement_requested_at IS NULL AND image.enabled
      AND NOT EXISTS (SELECT 1 FROM vmotter.vks_worker_retirements t WHERE t.reservation_id=r.id)
      AND p.released_at IS NULL AND p.withdrawn_at IS NULL AND NOT s.external_dhcp
    FOR UPDATE OF r,c,g,p,h;
    IF NOT FOUND THEN
        RETURN NULL;
    END IF;
    IF EXISTS (SELECT 1 FROM vmotter.jobs j WHERE j.host=worker AND j.status IN ('queued','running')) THEN
        -- Let the provisioner account for the worker's current in-flight VM first.
        RETURN NULL;
    END IF;
    INSERT INTO vmotter.jobs(id,request_id,host,name,worker_name,image,private_dns_label,public_dns_label,
                            template_id,vcpus,memory_mib,root_disk_gib,data_disk_gib,project_id,
                            internal_only,network_port_id,managed_vks_worker_id)
    VALUES (id,id,worker,node_name,node_name,worker_record.image,private_label,public_label,
            worker_record.template_id,worker_record.vcpus,worker_record.memory_mib,worker_record.root_disk_gib,
            worker_record.data_disk_gib,worker_record.project_id,true,worker_record.port_id,id);

    UPDATE vmotter.vks_worker_reservations r SET state='provisioning',fleet_host_id=worker_record.fleet_host
    WHERE r.id=materialize_vks_worker.id;
    RETURN id;
END;
$$;

-- A controller predating managed VKS cannot safely create or remove its VMs.
CREATE OR REPLACE FUNCTION vmotter.guard_vks_vm_job_dispatch()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.managed_vks_worker_id IS NOT NULL AND
       (NEW.status,NEW.deletion_state,NEW.creation_attempts,NEW.deletion_attempts)
           IS DISTINCT FROM (OLD.status,OLD.deletion_state,OLD.creation_attempts,OLD.deletion_attempts)
       AND current_setting('vmotter.vks_vm_dispatch',true) IS DISTINCT FROM OLD.id::text THEN
        RAISE EXCEPTION 'Managed VKS VM lifecycle requires the VKS-aware executor' USING ERRCODE = '23514';
    END IF;
    RETURN NEW;
END;
$$;
DROP TRIGGER IF EXISTS guard_vks_vm_job_dispatch ON vmotter.jobs;
CREATE TRIGGER guard_vks_vm_job_dispatch
    BEFORE UPDATE OF status,deletion_state,creation_attempts,deletion_attempts ON vmotter.jobs
    FOR EACH ROW EXECUTE FUNCTION vmotter.guard_vks_vm_job_dispatch();
