CREATE TABLE IF NOT EXISTS vmotter.observation_direct_traffic_routes (
    balancer_id uuid NOT NULL REFERENCES vmotter.observation_balancer_policy(balancer_id) ON DELETE CASCADE,
    from_minute_ms bigint NOT NULL CHECK (from_minute_ms >= 0 AND from_minute_ms % 60000 = 0),
    until_minute_ms bigint CHECK (until_minute_ms > from_minute_ms AND until_minute_ms % 60000 = 0),
    PRIMARY KEY (balancer_id, from_minute_ms)
);

CREATE UNIQUE INDEX IF NOT EXISTS observation_direct_traffic_open
    ON vmotter.observation_direct_traffic_routes(balancer_id) WHERE until_minute_ms IS NULL;

INSERT INTO vmotter.observation_direct_traffic_routes(balancer_id, from_minute_ms)
SELECT balancer_id, ((direct_since_ms+59999)/60000)*60000
FROM vmotter.observation_balancer_policy
WHERE direct_edge AND mode IN ('shadow','monitor') AND direct_since_ms IS NOT NULL
ON CONFLICT DO NOTHING;

CREATE OR REPLACE FUNCTION vmotter.record_direct_traffic_routes()
RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    direct_enabled boolean := NEW.direct_edge AND NEW.mode IN ('shadow','monitor');
    boundary bigint;
BEGIN
    IF TG_OP = 'UPDATE' AND direct_enabled = (OLD.direct_edge AND OLD.mode IN ('shadow','monitor'))
        AND (NOT direct_enabled OR NEW.direct_since_ms IS NOT DISTINCT FROM OLD.direct_since_ms) THEN
        RETURN NULL;
    END IF;
    boundary := ((coalesce(
        CASE WHEN direct_enabled THEN NEW.direct_since_ms END,
        floor(extract(epoch FROM clock_timestamp())*1000)::bigint
    )+59999)/60000)*60000;
    DELETE FROM vmotter.observation_direct_traffic_routes
        WHERE balancer_id=NEW.balancer_id AND until_minute_ms IS NULL AND from_minute_ms>=boundary;
    UPDATE vmotter.observation_direct_traffic_routes SET until_minute_ms=boundary
        WHERE balancer_id=NEW.balancer_id AND until_minute_ms IS NULL;
    IF direct_enabled THEN
        INSERT INTO vmotter.observation_direct_traffic_routes (balancer_id,from_minute_ms)
        VALUES (NEW.balancer_id,boundary)
        ON CONFLICT (balancer_id,from_minute_ms) DO UPDATE SET until_minute_ms=NULL;
    END IF;
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS record_direct_traffic_routes ON vmotter.observation_balancer_policy;
CREATE TRIGGER record_direct_traffic_routes AFTER INSERT OR UPDATE ON vmotter.observation_balancer_policy
    FOR EACH ROW EXECUTE FUNCTION vmotter.record_direct_traffic_routes();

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
    WHERE p.id=NEW.project_id AND NOT EXISTS (
        SELECT 1 FROM vmotter.observation_direct_traffic_routes r
        WHERE r.balancer_id=b.balancer_id AND r.from_minute_ms<=NEW.window_start*1000
          AND (r.until_minute_ms IS NULL OR NEW.window_start*1000<r.until_minute_ms)
    );
    RETURN NULL;
END;
$$;
