-- Reservations seen by an older controller have unknown join history.
ALTER TABLE vmotter.vks_worker_reservations
    ADD COLUMN IF NOT EXISTS join_may_have_started boolean NOT NULL DEFAULT true;
ALTER TABLE vmotter.vks_worker_reservations ALTER COLUMN join_may_have_started SET DEFAULT false;

CREATE OR REPLACE FUNCTION vmotter.remember_vks_worker_join_intent()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP='UPDATE' AND OLD.join_may_have_started THEN
        NEW.join_may_have_started := true;
    END IF;
    IF NEW.join_token_id IS NOT NULL OR NEW.node_uid IS NOT NULL THEN
        NEW.join_may_have_started := true;
    END IF;
    RETURN NEW;
END;
$$;

DROP TRIGGER IF EXISTS remember_vks_worker_join_intent ON vmotter.vks_worker_reservations;
CREATE TRIGGER remember_vks_worker_join_intent
    BEFORE INSERT OR UPDATE OF join_token_id,node_uid,join_may_have_started ON vmotter.vks_worker_reservations
    FOR EACH ROW EXECUTE FUNCTION vmotter.remember_vks_worker_join_intent();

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
  AND r.join_token_id IS NULL AND (r.node_uid IS NOT NULL OR NOT r.join_may_have_started)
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
