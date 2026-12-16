ALTER TABLE vmotter.monitoring
    ADD COLUMN IF NOT EXISTS log_enabled boolean NOT NULL DEFAULT true,
    ADD COLUMN IF NOT EXISTS log_days integer NOT NULL DEFAULT 3 CHECK (log_days BETWEEN 1 AND 30);
