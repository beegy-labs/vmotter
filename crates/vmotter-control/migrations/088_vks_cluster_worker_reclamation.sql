-- The installation generation identifies the physical Master even after the
-- desired-state generation changes to fence further placement and issuance.
CREATE OR REPLACE VIEW vmotter.vks_worker_retirement_scope AS
SELECT c.id AS cluster_id,c.generation,c.generation AS installation_generation,NULL::uuid AS deletion_id
FROM vmotter.vks_clusters c
WHERE c.kind='managed' AND c.desired_state='present'
UNION ALL
SELECT op.cluster_id,op.generation,op.generation-1,op.id
FROM vmotter.vks_cluster_operations op
JOIN vmotter.vks_retirement_preflight_hosts host ON host.deletion_id=op.id
WHERE op.credentials_retired_at IS NOT NULL AND op.backup_verified_at IS NOT NULL
  AND op.backup_evidence IS NOT NULL;

CREATE OR REPLACE VIEW vmotter.ready_vks_worker_deletions AS
SELECT j.id,j.created_at
FROM vmotter.jobs j
JOIN vmotter.vks_worker_reservations r ON r.id=j.managed_vks_worker_id AND r.project_id=j.project_id
JOIN vmotter.vks_worker_retirements t ON t.reservation_id=r.id AND t.phase='awaiting_drain'
JOIN vmotter.vks_worker_retirement_scope c ON c.cluster_id=t.cluster_id AND c.generation=t.cluster_generation
JOIN vmotter.network_ports p ON p.id=r.port_id AND p.id=j.network_port_id
CROSS JOIN vmotter.edge_policy e
LEFT JOIN vmotter.gateway_applied gateway ON gateway.id AND gateway.generation=e.generation
WHERE e.id AND j.status='succeeded' AND j.deletion_edge_generation IS NOT NULL
  AND (j.deletion_state IN ('queued','running')
       OR (j.deletion_state='failed' AND j.last_finished_at<now()-interval '60 seconds'))
  AND r.node_uid IS NOT NULL AND r.join_token_id IS NULL
  AND (
      (p.withdrawn_at IS NOT NULL AND t.node_drained_at IS NOT NULL AND t.vm_removed_at IS NOT NULL AND t.node_removed_at IS NOT NULL
       AND NOT EXISTS (SELECT 1 FROM vmotter.network_port_bindings b WHERE b.port_id=p.id))
      OR
      (p.withdrawn_at IS NULL AND e.generation>=j.deletion_edge_generation AND e.status->>'applied'='true'
       AND p.id=ANY(gateway.drained_ports) AND gateway.complete_until>extract(epoch FROM clock_timestamp())
       AND NOT EXISTS (
           SELECT 1 FROM jsonb_each(gateway.routes) AS route
           CROSS JOIN LATERAL jsonb_array_elements_text(route.value->'targets') AS target(socket)
           WHERE split_part(target.socket,':',1)=host(p.address)
       ))
  );

-- Resource recovery begins with a verified, fully drained worker inventory.
-- A port that remains reserved, or a worker with unknown ownership, holds this gate.
CREATE OR REPLACE VIEW vmotter.vks_reclaimed_cluster_workers AS
SELECT c.id AS cluster_id
FROM vmotter.vks_clusters c
WHERE c.desired_state='absent' AND c.observed_state='retiring'
  AND NOT EXISTS (
      SELECT 1 FROM vmotter.vks_worker_groups g
      JOIN vmotter.vks_worker_reservations r ON r.group_id=g.id AND r.project_id=g.project_id
      LEFT JOIN vmotter.network_ports p ON p.id=r.port_id
      WHERE g.cluster_id=c.id
        AND (r.state<>'released' OR p.released_at IS NULL
          OR EXISTS (SELECT 1 FROM vmotter.network_port_bindings b WHERE b.port_id=r.port_id)
          OR EXISTS (SELECT 1 FROM vmotter.jobs j
                     WHERE j.managed_vks_worker_id=r.id AND j.deletion_state IS DISTINCT FROM 'deleted'))
  )
  AND NOT EXISTS (
      SELECT 1 FROM vmotter.vks_worker_retirements t
      WHERE t.cluster_id=c.id AND t.phase<>'released'
  );

CREATE OR REPLACE VIEW vmotter.vks_clusters_ready_for_master_retirement AS
SELECT scope.cluster_id,scope.generation,scope.deletion_id,scope.installation_generation
FROM vmotter.vks_worker_retirement_scope scope
JOIN vmotter.vks_reclaimed_cluster_workers reclaimed USING(cluster_id)
WHERE scope.deletion_id IS NOT NULL;
