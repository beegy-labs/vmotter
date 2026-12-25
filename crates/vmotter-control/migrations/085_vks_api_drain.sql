ALTER TABLE vmotter.vks_cluster_operations
    ADD COLUMN IF NOT EXISTS api_drained_at timestamptz,
    ADD COLUMN IF NOT EXISTS api_drain_edge_generation bigint;

-- Keep the API socket fenced while its exclusive host reservation exists.
CREATE OR REPLACE VIEW vmotter.vks_api_drain_targets AS
SELECT op.id AS operation_id,c.api_hostname,h.management_address,op.created_at
FROM vmotter.vks_cluster_operations op
JOIN vmotter.vks_clusters c ON c.id=op.cluster_id AND c.generation=op.generation
JOIN vmotter.vks_control_plane_reservations r ON r.cluster_id=c.id
JOIN vmotter.vks_control_plane_hosts h ON h.id=r.host_id
WHERE op.kind='delete'
  AND c.kind='managed' AND c.desired_state='absent' AND c.observed_state='retiring'
  AND c.api_tls_generation=c.generation-1
  AND op.created_at<=clock_timestamp()-interval '65 seconds';
