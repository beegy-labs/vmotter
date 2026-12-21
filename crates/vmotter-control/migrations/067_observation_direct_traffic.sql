ALTER TABLE vmotter.observation_balancer_policy
    ADD COLUMN IF NOT EXISTS direct_edge boolean NOT NULL DEFAULT false,
    ADD COLUMN IF NOT EXISTS direct_since_ms bigint;

CREATE OR REPLACE FUNCTION vmotter.copy_observation_traffic()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM vmotter.append_observation_journal(
        'traffic', p.observation_id, NEW.load_balancer_id, 'closed_minute',
        NEW.window_start*1000, jsonb_build_object(
            'requests', NEW.counters->>'requests',
            'errors_5xx', NEW.counters->>'errors_5xx',
            'received_bytes', NEW.counters->>'received_bytes',
            'sent_bytes', NEW.counters->>'sent_bytes'))
    FROM vmotter.projects p JOIN vmotter.observation_balancer_policy b
         ON b.balancer_id=NEW.load_balancer_id AND b.mode IN ('shadow','monitor') AND NOT b.direct_edge
    WHERE p.id=NEW.project_id;
    RETURN NULL;
END;
$$;
