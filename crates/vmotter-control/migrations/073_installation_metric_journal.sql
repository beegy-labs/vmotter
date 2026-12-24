ALTER TABLE vmotter.observation_journal
    DROP CONSTRAINT IF EXISTS observation_journal_kind_check,
    DROP CONSTRAINT IF EXISTS observation_journal_kind_fields,
    DROP CONSTRAINT IF EXISTS observation_journal_check,
    DROP CONSTRAINT IF EXISTS observation_journal_check1,
    DROP CONSTRAINT IF EXISTS observation_journal_project_check;

ALTER TABLE vmotter.observation_journal
    ADD CONSTRAINT observation_journal_kind_fields CHECK (
        (kind='traffic' AND data IS NOT NULL AND project_id IS NOT NULL)
        OR (kind='event' AND data IS NULL AND project_id IS NOT NULL)
        OR (kind='installation_metric' AND data IS NOT NULL AND project_id IS NULL)
        OR kind='audit'
    );
