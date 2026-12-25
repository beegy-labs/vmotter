ALTER TABLE vmotter.vks_worker_reservations
    ADD COLUMN IF NOT EXISTS node_uid uuid,
    ADD COLUMN IF NOT EXISTS join_token_id text CHECK (join_token_id ~ '^[a-z0-9]{6}$'),
    ADD COLUMN IF NOT EXISTS join_retry_after timestamptz NOT NULL DEFAULT now(),
    ADD COLUMN IF NOT EXISTS join_checked_at timestamptz,
    ADD COLUMN IF NOT EXISTS join_failure_code text;
CREATE INDEX IF NOT EXISTS vks_workers_pending_join ON vmotter.vks_worker_reservations(join_retry_after,id)
    WHERE state='joining';
