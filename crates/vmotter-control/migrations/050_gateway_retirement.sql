ALTER TABLE vmotter.gateway_offers
    ADD COLUMN IF NOT EXISTS draining_ports uuid[] NOT NULL DEFAULT '{}';
ALTER TABLE vmotter.gateway_applied
    ADD COLUMN IF NOT EXISTS drained_ports uuid[] NOT NULL DEFAULT '{}';

CREATE OR REPLACE VIEW vmotter.ready_deletions AS
SELECT j.id, j.created_at
FROM vmotter.jobs j
CROSS JOIN vmotter.edge_policy edge
LEFT JOIN vmotter.network_ports port ON port.id = j.network_port_id
LEFT JOIN vmotter.gateway_applied gateway ON gateway.id AND gateway.generation = edge.generation
WHERE edge.id
    AND j.deletion_state IN ('queued', 'running')
    AND (
        j.deletion_edge_generation IS NULL
        OR (edge.generation >= j.deletion_edge_generation AND edge.status->>'applied' = 'true')
    )
    AND (
        j.worker_release_id IS NULL
        OR j.network_port_id IS NULL
        OR (
            port.id IS NOT NULL
            AND edge.status->>'applied' = 'true'
            AND port.id = ANY(gateway.drained_ports)
            AND gateway.complete_until > extract(epoch FROM clock_timestamp())
            AND NOT EXISTS (
                SELECT 1
                FROM jsonb_each(gateway.routes) AS route
                CROSS JOIN LATERAL jsonb_array_elements_text(route.value->'targets') AS target(socket)
                WHERE split_part(target.socket, ':', 1) = host(port.address)
            )
        )
    );
