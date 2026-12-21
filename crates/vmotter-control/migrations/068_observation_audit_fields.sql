ALTER TABLE vmotter.observation_journal
    DROP CONSTRAINT IF EXISTS observation_journal_check1,
    DROP CONSTRAINT IF EXISTS observation_journal_kind_fields;

ALTER TABLE vmotter.observation_journal
    ADD CONSTRAINT observation_journal_kind_fields CHECK (
        (kind='traffic' AND data IS NOT NULL AND project_id IS NOT NULL)
        OR (kind='event' AND data IS NULL AND project_id IS NOT NULL)
        OR kind='audit'
    );

CREATE OR REPLACE FUNCTION vmotter.audit_observation_modes()
RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE old_policy jsonb;
BEGIN
    IF TG_OP = 'UPDATE' THEN
        old_policy := jsonb_build_object(
            'metrics', OLD.metrics_mode, 'history', OLD.history_mode, 'store_metrics', OLD.store_metrics,
            'serial_logs', OLD.store_serial, 'raw_serial_logs', OLD.store_raw_serial
        );
    END IF;
    IF TG_OP = 'INSERT' OR ROW(OLD.store_metrics,OLD.metrics_mode,OLD.history_mode,OLD.store_serial,OLD.store_raw_serial)
                            IS DISTINCT FROM ROW(NEW.store_metrics,NEW.metrics_mode,NEW.history_mode,NEW.store_serial,NEW.store_raw_serial) THEN
        PERFORM vmotter.append_observation_journal('audit', p.observation_id, NEW.job_id,
            'instance_observation_policy_changed', NULL,
            jsonb_build_object('actor_id',nullif(current_setting('vmotter.observation_actor',true),''),
                'before',old_policy,'after',jsonb_build_object(
                    'metrics',NEW.metrics_mode,'history',NEW.history_mode,'store_metrics',NEW.store_metrics,
                    'serial_logs',NEW.store_serial,'raw_serial_logs',NEW.store_raw_serial)))
        FROM vmotter.jobs j JOIN vmotter.projects p ON p.id=j.project_id WHERE j.id=NEW.job_id;
    END IF;
    RETURN NULL;
END;
$$;
