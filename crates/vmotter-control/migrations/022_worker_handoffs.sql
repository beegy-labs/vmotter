ALTER TABLE vmotter.worker_replacements
    ADD COLUMN IF NOT EXISTS verified_handoffs jsonb NOT NULL DEFAULT '[]'::jsonb;
