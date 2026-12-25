ALTER TABLE vmotter.vks_worker_retirements
    ADD COLUMN IF NOT EXISTS node_checked_at timestamptz;

CREATE OR REPLACE VIEW vmotter.vks_worker_retirement_observations AS
SELECT r.id AS reservation_id,j.id AS job_id,b.port_id,t.requested_at,t.node_checked_at,
    jsonb_build_object(
        'operation_id',op.id,'cluster_id',c.id,'project_id',c.project_id,
        'generation',scope.installation_generation,'vpc_id',c.vpc_id,'host_id',h.id,'machine_id',h.machine_id,
        'management_address',host(h.management_address),'host_key_fingerprint',h.host_key_fingerprint,
        'kubernetes_version',c.kubernetes_version,'host_revision',h.revision,'phase','verify','mode','apply','attempt',op.attempts,
        'retirement',jsonb_build_object('action','observe','node',j.name,'vm_id',b.vm_id,
            'node_uid',r.node_uid,'subnet_id',g.subnet_id,'ca_fingerprint',c.control_plane_ca_fingerprint,
            'join_token_id',r.join_token_id) || CASE WHEN scope.deletion_id IS NULL THEN '{}'::jsonb ELSE
            jsonb_build_object('cluster_deletion',jsonb_build_object('id',scope.deletion_id,'generation',scope.generation)) END
    ) AS work
FROM vmotter.vks_worker_retirements t
JOIN vmotter.vks_worker_reservations r ON r.id=t.reservation_id
JOIN vmotter.vks_worker_groups g ON g.id=r.group_id AND g.project_id=r.project_id AND g.cluster_id=t.cluster_id
JOIN vmotter.vks_clusters c ON c.id=g.cluster_id AND c.project_id=g.project_id AND c.generation=t.cluster_generation
JOIN vmotter.vks_worker_retirement_scope scope ON scope.cluster_id=c.id AND scope.generation=c.generation
JOIN vmotter.vks_cluster_operations op ON op.cluster_id=c.id AND op.generation=scope.installation_generation
    AND op.kind='create' AND op.state='succeeded'
JOIN vmotter.vks_control_plane_reservations master ON master.cluster_id=c.id
JOIN vmotter.vks_control_plane_hosts h ON h.id=master.host_id AND h.state='eligible' AND h.revision=op.execution_host_revision
JOIN vmotter.jobs j ON j.managed_vks_worker_id=r.id AND j.id=r.id AND j.project_id=r.project_id
JOIN vmotter.network_ports p ON p.id=r.port_id AND p.id=j.network_port_id AND p.subnet_id=g.subnet_id
JOIN vmotter.network_port_bindings b ON b.port_id=p.id AND b.host_id=r.fleet_host_id AND b.vm_id::text=j.result->>'id'
WHERE t.phase IN ('awaiting_drain','inspect_vm') AND (r.node_uid IS NULL OR r.join_token_id IS NOT NULL)
  AND j.status='succeeded' AND j.deletion_state IS NULL
  AND r.state IN ('joining','ready','reclaiming','failed')
  AND p.withdrawn_at IS NULL AND p.released_at IS NULL AND c.control_plane_ca_fingerprint IS NOT NULL
  AND j.worker_node_uid IS NOT DISTINCT FROM r.node_uid::text
  AND ((b.cluster_id IS NULL AND b.node_uid IS NULL AND r.node_uid IS NULL)
       OR (b.cluster_id=c.id::text AND b.node_uid=r.node_uid));

CREATE OR REPLACE FUNCTION vmotter.record_vks_retiring_node(
    reservation uuid, expected_work jsonb, observed_node uuid
) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
    target record;
BEGIN
    PERFORM 1 FROM vmotter.vks_clusters c
    JOIN vmotter.vks_worker_retirements t ON t.cluster_id=c.id AND t.cluster_generation=c.generation
    WHERE t.reservation_id=reservation FOR UPDATE OF c;
    PERFORM 1 FROM vmotter.vks_worker_retirements t
    JOIN vmotter.vks_worker_reservations r ON r.id=t.reservation_id
    JOIN vmotter.jobs j ON j.managed_vks_worker_id=r.id
    JOIN vmotter.network_ports p ON p.id=r.port_id
    JOIN vmotter.network_port_bindings b ON b.port_id=p.id
    WHERE t.reservation_id=reservation FOR UPDATE OF t,r,j,p,b;

    SELECT * INTO target FROM vmotter.vks_worker_retirement_observations w
    WHERE w.reservation_id=reservation AND w.work=expected_work;
    IF NOT FOUND THEN RETURN false; END IF;
    IF observed_node IS NULL THEN
        UPDATE vmotter.vks_worker_retirements t
        SET blocked_reason='worker_node_not_observed',node_checked_at=clock_timestamp()
        WHERE t.reservation_id=reservation;
        RETURN false;
    END IF;
    IF observed_node='00000000-0000-0000-0000-000000000000'::uuid OR (
        expected_work#>>'{retirement,node_uid}' IS NOT NULL
        AND expected_work#>>'{retirement,node_uid}'<>observed_node::text
    ) THEN RETURN false; END IF;

    UPDATE vmotter.vks_worker_reservations r SET node_uid=observed_node,join_token_id=NULL
    WHERE r.id=reservation;
    UPDATE vmotter.network_port_bindings b SET node_uid=observed_node,cluster_id=expected_work->>'cluster_id'
    WHERE b.port_id=target.port_id;
    UPDATE vmotter.jobs j SET worker_node_uid=observed_node::text,worker_node_ready=false WHERE j.id=target.job_id;
    UPDATE vmotter.vks_worker_retirements t
    SET phase='awaiting_drain',blocked_reason=NULL,node_checked_at=clock_timestamp(),updated_at=clock_timestamp()
    WHERE t.reservation_id=reservation;
    RETURN true;
END;
$$;
