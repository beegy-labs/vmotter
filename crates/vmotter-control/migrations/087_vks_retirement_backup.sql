ALTER TABLE vmotter.vks_cluster_operations
    ADD COLUMN IF NOT EXISTS backup_verified_at timestamptz,
    ADD COLUMN IF NOT EXISTS backup_evidence jsonb;

CREATE OR REPLACE VIEW vmotter.vks_retirement_preflight_work AS
SELECT deletion_id,work FROM vmotter.vks_credential_retirement_work
UNION ALL
SELECT w.deletion_id,(w.work-'retire_credentials')
    || jsonb_build_object('backup',w.work->'retire_credentials')
FROM vmotter.vks_retirement_preflight_hosts w
JOIN vmotter.vks_cluster_operations op ON op.id=w.deletion_id
WHERE op.credentials_retired_at IS NOT NULL AND op.backup_verified_at IS NULL;
