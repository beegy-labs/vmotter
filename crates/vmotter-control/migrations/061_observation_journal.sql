CREATE TABLE IF NOT EXISTS vmotter.observation_journal (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    kind text NOT NULL CHECK (kind IN ('event', 'audit', 'traffic')),
    project_id uuid,
    resource_id uuid NOT NULL,
    data jsonb,
    action text NOT NULL CHECK (length(action) BETWEEN 1 AND 80),
    occurred_at_ms bigint NOT NULL DEFAULT floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint,
    CHECK (kind = 'audit' OR project_id IS NOT NULL),
    CHECK ((kind='traffic') = (data IS NOT NULL))
);

-- A publisher may advance past the highest visible ID after committing its copy.
-- Serialize allocation within the source transaction so a late commit cannot
-- reveal an older ID after the consumer advances its cursor.
CREATE OR REPLACE FUNCTION vmotter.append_observation_journal(
    event_kind text, event_project uuid, event_resource uuid, event_action text,
    event_time bigint DEFAULT NULL, event_data jsonb DEFAULT NULL
) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE journal_id bigint;
BEGIN
    PERFORM pg_advisory_xact_lock(197011, 6);
    INSERT INTO vmotter.observation_journal(kind,project_id,resource_id,action,occurred_at_ms,data)
    VALUES(event_kind,event_project,event_resource,event_action,
        coalesce(event_time,floor(extract(epoch FROM clock_timestamp())*1000)::bigint),event_data) RETURNING id INTO journal_id;
    RETURN journal_id;
END;
$$;

CREATE OR REPLACE FUNCTION vmotter.copy_observation_resource_event()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM vmotter.append_observation_journal('event', p.observation_id, NEW.resource_id, NEW.action)
    FROM vmotter.projects p WHERE p.id=NEW.project_id;
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS observation_resource_event ON vmotter.resource_events;
CREATE TRIGGER observation_resource_event AFTER INSERT ON vmotter.resource_events
    FOR EACH ROW EXECUTE FUNCTION vmotter.copy_observation_resource_event();

CREATE OR REPLACE FUNCTION vmotter.audit_observation_modes()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'INSERT' OR ROW(OLD.store_metrics,OLD.metrics_mode,OLD.history_mode)
                            IS DISTINCT FROM ROW(NEW.store_metrics,NEW.metrics_mode,NEW.history_mode) THEN
        PERFORM vmotter.append_observation_journal('audit', p.observation_id, NEW.job_id, 'instance_observation_policy_changed')
        FROM vmotter.jobs j JOIN vmotter.projects p ON p.id=j.project_id WHERE j.id=NEW.job_id;
    END IF;
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS audit_observation_modes ON vmotter.observation_instance_policy;
CREATE TRIGGER audit_observation_modes AFTER INSERT OR UPDATE ON vmotter.observation_instance_policy
    FOR EACH ROW EXECUTE FUNCTION vmotter.audit_observation_modes();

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
    FROM vmotter.projects p WHERE p.id=NEW.project_id;
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS observation_traffic_window ON vmotter.load_balancer_samples_pending;
CREATE TRIGGER observation_traffic_window AFTER INSERT ON vmotter.load_balancer_samples_pending
    FOR EACH ROW EXECUTE FUNCTION vmotter.copy_observation_traffic();

CREATE OR REPLACE FUNCTION vmotter.copy_observation_instance_event()
RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE action text;
BEGIN
    IF NEW.monitoring_slot IS NOT NULL THEN
        RETURN NULL;
    END IF;
    IF OLD.deletion_state IS DISTINCT FROM NEW.deletion_state AND NEW.deletion_state='deleted' THEN
        action := 'instance_deleted';
    ELSIF OLD.status IS DISTINCT FROM NEW.status AND NEW.status='succeeded' THEN
        action := 'instance_provisioned';
    ELSIF OLD.status IS DISTINCT FROM NEW.status AND NEW.status='failed' THEN
        action := 'instance_provision_failed';
    ELSIF OLD.host IS DISTINCT FROM NEW.host AND NEW.status='succeeded' THEN
        action := 'instance_moved';
    ELSE
        RETURN NULL;
    END IF;
    PERFORM vmotter.append_observation_journal('event', p.observation_id, NEW.id, action)
    FROM vmotter.projects p WHERE p.id=NEW.project_id;
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS observation_instance_event ON vmotter.jobs;
CREATE TRIGGER observation_instance_event AFTER UPDATE OF status, host, deletion_state ON vmotter.jobs
    FOR EACH ROW EXECUTE FUNCTION vmotter.copy_observation_instance_event();
