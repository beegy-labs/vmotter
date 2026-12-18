ALTER TABLE vmotter.worker_group
    ADD COLUMN IF NOT EXISTS retirement_requested_at timestamptz,
    ADD COLUMN IF NOT EXISTS retirement_error text;
