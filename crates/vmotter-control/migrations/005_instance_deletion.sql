ALTER TABLE vmotter.jobs
    ADD COLUMN IF NOT EXISTS deletion_state TEXT
        CHECK (deletion_state IN ('queued', 'running', 'failed', 'deleted')),
    ADD COLUMN IF NOT EXISTS deletion_error TEXT,
    ADD COLUMN IF NOT EXISTS deletion_edge_generation BIGINT;
