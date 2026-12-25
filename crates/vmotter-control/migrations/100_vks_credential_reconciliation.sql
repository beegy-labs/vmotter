ALTER TABLE vmotter.vks_api_credentials ADD COLUMN IF NOT EXISTS revocation_checked_at timestamptz;

CREATE INDEX IF NOT EXISTS vks_api_active_credentials
    ON vmotter.vks_api_credentials (revocation_checked_at,expires_at,id) WHERE state='issued';
