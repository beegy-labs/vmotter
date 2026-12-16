ALTER TABLE vmotter.monitoring
    ADD COLUMN IF NOT EXISTS log_policy_requested boolean NOT NULL DEFAULT false;

-- Retain policies saved or applied by earlier releases. Old default values
-- alone do not prove an operator selected the policy.
UPDATE vmotter.monitoring SET log_policy_requested = true
WHERE NOT log_policy_requested
  AND (jsonb_typeof(applied_manifest->'logs') = 'object' OR NOT log_enabled OR log_days <> 3);
