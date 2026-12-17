ALTER TABLE vmotter.jobs ADD COLUMN IF NOT EXISTS ssh_tls_enabled boolean NOT NULL DEFAULT false;
