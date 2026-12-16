ALTER TABLE vmotter.jobs
    ADD COLUMN IF NOT EXISTS creation_attempts integer NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS deletion_attempts integer NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS last_started_at timestamptz,
    ADD COLUMN IF NOT EXISTS last_finished_at timestamptz;
