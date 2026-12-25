ALTER TABLE vmotter.vks_worker_retirements
    ADD COLUMN IF NOT EXISTS node_drained_at timestamptz,
    ADD COLUMN IF NOT EXISTS vm_removed_at timestamptz,
    ADD COLUMN IF NOT EXISTS node_removed_at timestamptz,
    ADD COLUMN IF NOT EXISTS edge_checked_at timestamptz,
    ADD COLUMN IF NOT EXISTS blocked_reason text;

-- A drain offer must be confirmed on the currently applied Edge generation.
-- Refuse to delete with a stale report, or while the address is still routed.
CREATE OR REPLACE VIEW vmotter.ready_vks_worker_deletions AS
SELECT j.id,j.created_at
FROM vmotter.jobs j
JOIN vmotter.vks_worker_reservations r ON r.id=j.managed_vks_worker_id AND r.project_id=j.project_id
JOIN vmotter.vks_worker_retirements t ON t.reservation_id=r.id AND t.phase='awaiting_drain'
JOIN vmotter.vks_clusters c ON c.id=t.cluster_id AND c.generation=t.cluster_generation
JOIN vmotter.network_ports p ON p.id=r.port_id AND p.id=j.network_port_id
CROSS JOIN vmotter.edge_policy e
LEFT JOIN vmotter.gateway_applied gateway ON gateway.id AND gateway.generation=e.generation
WHERE e.id AND c.desired_state='present' AND j.status='succeeded' AND j.deletion_edge_generation IS NOT NULL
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
