CREATE OR REPLACE VIEW vmotter.vks_vacant_worker_candidates AS
SELECT r.id AS reservation_id,j.host AS worker,j.worker_name,t.cluster_generation,t.node_checked_at,
       p.id AS port_id,p.subnet_id,p.mac::text AS mac,r.fleet_host_id
FROM vmotter.vks_worker_retirements t
JOIN vmotter.vks_worker_retirement_scope scope ON scope.cluster_id=t.cluster_id AND scope.generation=t.cluster_generation
JOIN vmotter.vks_worker_reservations r ON r.id=t.reservation_id
JOIN vmotter.vks_worker_groups g ON g.id=r.group_id AND g.project_id=r.project_id AND g.cluster_id=t.cluster_id
JOIN vmotter.jobs j ON j.managed_vks_worker_id=r.id AND j.id=r.id AND j.project_id=r.project_id
JOIN vmotter.fleet_hosts h ON h.id=r.fleet_host_id AND h.worker_name=j.host
JOIN vmotter.network_ports p ON p.id=r.port_id AND p.id=j.network_port_id AND p.subnet_id=g.subnet_id
LEFT JOIN vmotter.network_port_bindings b ON b.port_id=p.id
WHERE t.phase='inspect_vm' AND r.state IN ('failed','reclaiming')
  AND NOT r.join_may_have_started AND r.node_uid IS NULL AND r.join_token_id IS NULL
  AND j.status='failed' AND j.result IS NULL AND j.deletion_state IS NULL AND j.worker_node_uid IS NULL
  AND j.worker_name='w-'||replace(r.id::text,'-','') AND p.released_at IS NULL AND p.withdrawn_at IS NULL
  AND (b.port_id IS NULL OR (b.host_id=r.fleet_host_id AND b.node_uid IS NULL AND b.cluster_id IS NULL));

CREATE OR REPLACE FUNCTION vmotter.record_vks_vacant_worker(
    reservation uuid, expected_worker text, expected_name text, expected_generation bigint
) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
    target record;
BEGIN
    PERFORM 1 FROM vmotter.vks_clusters c
    JOIN vmotter.vks_worker_retirements t ON t.cluster_id=c.id AND t.cluster_generation=c.generation
    WHERE t.reservation_id=reservation FOR UPDATE OF c;
    SELECT p.id AS port_id,p.edge_withdrawal_required INTO target
    FROM vmotter.vks_vacant_worker_candidates candidate
    JOIN vmotter.vks_worker_retirements t USING(reservation_id)
    JOIN vmotter.vks_worker_reservations r ON r.id=candidate.reservation_id
    JOIN vmotter.jobs j ON j.id=r.id
    JOIN vmotter.network_ports p ON p.id=r.port_id
    WHERE candidate.reservation_id=reservation AND candidate.worker=expected_worker
      AND candidate.worker_name=expected_name AND candidate.cluster_generation=expected_generation
      AND NOT EXISTS (SELECT 1 FROM vmotter.network_port_bindings b WHERE b.port_id=p.id)
    FOR UPDATE OF t,r,j,p;
    IF NOT FOUND THEN RETURN false; END IF;

    PERFORM set_config('vmotter.vks_vm_dispatch',reservation::text,true);
    UPDATE vmotter.jobs SET deletion_state='deleted',last_finished_at=clock_timestamp() WHERE id=reservation;
    UPDATE vmotter.vks_worker_reservations SET state=CASE WHEN target.edge_withdrawal_required
        THEN 'reclaiming' ELSE 'released' END WHERE id=reservation;
    UPDATE vmotter.vks_worker_retirements t
    SET phase=CASE WHEN target.edge_withdrawal_required THEN 'awaiting_port' ELSE 'released' END,
        blocked_reason=NULL,updated_at=clock_timestamp()
    WHERE t.reservation_id=reservation;
    UPDATE vmotter.network_ports SET withdrawn_at=clock_timestamp(),
        released_at=CASE WHEN target.edge_withdrawal_required THEN NULL ELSE clock_timestamp() END
    WHERE id=target.port_id;
    RETURN true;
END;
$$;

CREATE OR REPLACE FUNCTION vmotter.adopt_vks_failed_worker(
    reservation uuid, expected_worker text, expected_name text, expected_generation bigint,
    discovered_vm uuid, actual_bridge text, actual_tap text, expected_mac text
) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
    target record;
BEGIN
    PERFORM 1 FROM vmotter.vks_clusters c
    JOIN vmotter.vks_worker_retirements t ON t.cluster_id=c.id AND t.cluster_generation=c.generation
    WHERE t.reservation_id=reservation FOR UPDATE OF c;
    SELECT candidate.* INTO target FROM vmotter.vks_vacant_worker_candidates candidate
    JOIN vmotter.vks_worker_retirements t USING(reservation_id)
    JOIN vmotter.vks_worker_reservations r ON r.id=candidate.reservation_id
    JOIN vmotter.jobs j ON j.id=r.id
    JOIN vmotter.network_ports p ON p.id=r.port_id
    WHERE candidate.reservation_id=reservation AND candidate.worker=expected_worker
      AND candidate.worker_name=expected_name AND candidate.cluster_generation=expected_generation
      AND candidate.mac=expected_mac
    FOR UPDATE OF t,r,j,p;
    IF NOT FOUND OR discovered_vm IS NULL OR discovered_vm='00000000-0000-0000-0000-000000000000'
       OR actual_bridge !~ '^vmo_[a-zA-Z0-9_]{1,11}$'
       OR actual_tap<>'vmp_'||left(replace(target.port_id::text,'-',''),11) THEN
        RETURN false;
    END IF;

    INSERT INTO vmotter.network_port_bindings(port_id,host_id,vm_id,bridge,tap)
    VALUES (target.port_id,target.fleet_host_id,discovered_vm,actual_bridge,actual_tap)
    ON CONFLICT (port_id) DO UPDATE SET tap=excluded.tap
    WHERE vmotter.network_port_bindings.host_id=excluded.host_id
      AND vmotter.network_port_bindings.vm_id=excluded.vm_id
      AND vmotter.network_port_bindings.bridge=excluded.bridge
      AND vmotter.network_port_bindings.tap=excluded.tap
      AND vmotter.network_port_bindings.node_uid IS NULL AND vmotter.network_port_bindings.cluster_id IS NULL;
    IF NOT FOUND THEN RETURN false; END IF;
    PERFORM set_config('vmotter.vks_vm_dispatch',reservation::text,true);
    UPDATE vmotter.jobs SET status='succeeded',result=jsonb_build_object('id',discovered_vm,'private_mac',expected_mac),
        last_finished_at=clock_timestamp()
    WHERE id=reservation;
    UPDATE vmotter.vks_worker_reservations SET state='reclaiming' WHERE id=reservation;
    UPDATE vmotter.vks_worker_retirements t SET phase='awaiting_drain',blocked_reason=NULL,updated_at=clock_timestamp()
    WHERE t.reservation_id=reservation;
    RETURN true;
END;
$$;
