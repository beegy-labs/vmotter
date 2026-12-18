ALTER TABLE vmotter.observation_instance_policy
    ADD COLUMN IF NOT EXISTS metrics_mode text,
    ADD COLUMN IF NOT EXISTS history_mode text;

ALTER TABLE vmotter.observation_instance_policy
    DROP CONSTRAINT IF EXISTS observation_feature_modes;
ALTER TABLE vmotter.observation_instance_policy
    ADD CONSTRAINT observation_feature_modes CHECK (
        metrics_mode IN ('disabled', 'legacy', 'shadow', 'monitor')
        AND history_mode IN ('disabled', 'legacy', 'shadow', 'monitor')
        AND (store_metrics OR NOT (
            coalesce(metrics_mode IN ('shadow', 'monitor'), false)
            OR coalesce(history_mode IN ('shadow', 'monitor'), false)
        ))
    );
