ALTER TABLE vmotter.jobs
    ADD COLUMN IF NOT EXISTS internal_only boolean NOT NULL DEFAULT false;
