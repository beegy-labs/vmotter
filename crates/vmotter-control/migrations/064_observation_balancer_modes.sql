CREATE TABLE IF NOT EXISTS vmotter.observation_balancer_policy (
    balancer_id uuid PRIMARY KEY REFERENCES vmotter.load_balancer_identities(id) ON DELETE CASCADE,
    mode text NOT NULL CHECK (mode IN ('disabled','legacy','shadow','monitor'))
);

-- The legacy Edge archive retains its own compatibility window. Only explicit
-- shadow and Monitor policies publish to the new observation journal.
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
         ON b.balancer_id=NEW.load_balancer_id AND b.mode IN ('shadow','monitor')
    WHERE p.id=NEW.project_id;
    RETURN NULL;
END;
$$;
