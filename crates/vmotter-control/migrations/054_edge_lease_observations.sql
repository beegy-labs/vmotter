ALTER TABLE vmotter.edge_policy
    ADD COLUMN IF NOT EXISTS managed_leases jsonb,
    ADD COLUMN IF NOT EXISTS managed_leases_at timestamptz;

UPDATE vmotter.edge_policy
SET managed_leases = status->'managed_leases',
    managed_leases_at = reported_at
WHERE id AND managed_leases_at IS NULL AND status->>'applied' = 'true'
    AND (status->>'generation')::bigint = generation
    AND jsonb_typeof(status->'managed_leases') = 'array';

CREATE OR REPLACE VIEW vmotter.active_edge_leases AS
SELECT port.id AS port_id, lease.expires_at
FROM vmotter.edge_policy edge
CROSS JOIN LATERAL jsonb_to_recordset(coalesce(edge.managed_leases, '[]'::jsonb))
    AS lease(subnet uuid, address text, mac text, expires_at bigint)
JOIN vmotter.network_ports port ON port.subnet_id = lease.subnet
    AND host(port.address) = lease.address AND port.mac::text = lease.mac
WHERE edge.id AND edge.managed_leases_at > now() - interval '90 seconds'
    AND lease.expires_at > extract(epoch from now())
    AND port.released_at IS NULL AND port.withdrawn_at IS NULL;
