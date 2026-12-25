CREATE TABLE IF NOT EXISTS vmotter.vks_control_plane_reimages (
    operation_id uuid PRIMARY KEY REFERENCES vmotter.vks_cluster_operations(id),
    host_id uuid NOT NULL REFERENCES vmotter.vks_control_plane_hosts(id),
    previous_revision bigint NOT NULL,
    previous_machine_id uuid NOT NULL,
    previous_host_key_fingerprint text NOT NULL,
    replacement_machine_id uuid NOT NULL,
    replacement_host_key_fingerprint text NOT NULL,
    verified_by uuid NOT NULL,
    reference text NOT NULL CHECK (length(btrim(reference)) BETWEEN 1 AND 512),
    completed_at timestamptz NOT NULL DEFAULT clock_timestamp()
);

CREATE OR REPLACE VIEW vmotter.vks_returnable_master_hosts AS
SELECT h.id AS host_id, h.revision, h.machine_id, h.host_key_fingerprint, h.management_address,
       c.id AS cluster_id,c.project_id,c.generation,c.vpc_id,h.kubernetes_version,op.id AS operation_id
FROM vmotter.vks_control_plane_hosts h
JOIN vmotter.vks_control_plane_reservations r ON r.host_id=h.id
JOIN vmotter.vks_clusters c ON c.id=r.cluster_id
JOIN vmotter.vks_reclaimed_cluster_workers reclaimed ON reclaimed.cluster_id=c.id
JOIN vmotter.vks_cluster_operations op ON op.cluster_id=c.id AND op.generation=c.generation
JOIN vmotter.edge_policy e ON e.id
WHERE c.kind='managed' AND h.state='quarantined' AND op.kind='delete' AND op.state IN ('queued','running')
  AND op.credentials_retired_at IS NOT NULL AND op.master_quarantined_at IS NOT NULL
  AND op.backup_verified_at IS NOT NULL AND op.backup_evidence IS NOT NULL
  AND ((c.api_hostname IS NULL AND c.api_tls_generation IS NULL)
       OR (c.api_hostname IS NOT NULL AND c.api_tls_generation=c.generation-1
           AND op.api_drain_edge_generation=e.generation
           AND op.api_drained_at>=clock_timestamp()-interval '45 seconds'));

CREATE OR REPLACE FUNCTION vmotter.return_reimaged_vks_host(
    target_host uuid, expected_revision bigint, expected_operation uuid,
    replacement_machine uuid,replacement_key text,actor uuid,reimage_reference text
) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
    host record;
    new_revision bigint;
BEGIN
    -- Serialize release with quota allocation before locking cluster and host.
    PERFORM 1 FROM vmotter.vks_quota_policies p WHERE p.scope='global' AND p.target='' FOR UPDATE;
    IF NOT FOUND THEN RAISE EXCEPTION 'VKS quota is missing'; END IF;
    PERFORM 1 FROM vmotter.vks_clusters c
    JOIN vmotter.vks_cluster_operations op ON op.cluster_id=c.id
    WHERE op.id=expected_operation FOR UPDATE OF c;
    PERFORM 1 FROM vmotter.vks_control_plane_hosts h WHERE h.id=target_host FOR UPDATE;

    SELECT * INTO host FROM vmotter.vks_returnable_master_hosts h
    WHERE h.host_id=target_host AND h.revision=expected_revision AND h.operation_id=expected_operation
      AND NOT EXISTS (SELECT 1 FROM vmotter.vks_internal_master_vms vm WHERE vm.host_id=target_host);
    IF NOT FOUND OR replacement_machine IS NULL OR replacement_machine=host.machine_id
       OR replacement_machine='00000000-0000-0000-0000-000000000000'
       OR replacement_key IS NULL OR replacement_key=host.host_key_fingerprint THEN
        RAISE EXCEPTION 'VKS Master replacement is stale or incomplete' USING ERRCODE='P7402';
    END IF;

    INSERT INTO vmotter.vks_control_plane_reimages(
        operation_id,host_id,previous_revision,previous_machine_id,previous_host_key_fingerprint,
        replacement_machine_id,replacement_host_key_fingerprint,verified_by,reference)
    VALUES (expected_operation,target_host,expected_revision,host.machine_id,host.host_key_fingerprint,
        replacement_machine,replacement_key,actor,reimage_reference);

    UPDATE vmotter.vks_control_plane_hosts h
    SET machine_id=replacement_machine,host_key_fingerprint=replacement_key,revision=h.revision+1,
        state='eligible',verified_by=actor,verified_at=clock_timestamp(),verification_reference=reimage_reference
    WHERE h.id=target_host RETURNING h.revision INTO new_revision;
    INSERT INTO vmotter.vks_control_plane_host_events(host_id,revision,state,actor_id,reference)
    VALUES (target_host,new_revision,'eligible',actor,reimage_reference);

    DELETE FROM vmotter.vks_control_plane_reservations r WHERE r.host_id=target_host AND r.cluster_id=host.cluster_id;
    DELETE FROM vmotter.vks_cluster_placements p WHERE p.cluster_id=host.cluster_id;
    DELETE FROM vmotter.vks_quota_claims q WHERE q.cluster_id=host.cluster_id;
    UPDATE vmotter.vks_clusters c SET observed_state='absent' WHERE c.id=host.cluster_id;
    UPDATE vmotter.vks_cluster_operations op
    SET state='succeeded',phase='complete',updated_at=clock_timestamp(),lease_token=NULL,lease_until=NULL
    WHERE op.id=expected_operation;
    RETURN new_revision;
END;
$$;
