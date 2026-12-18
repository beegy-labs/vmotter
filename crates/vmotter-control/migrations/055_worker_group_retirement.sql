ALTER TABLE vmotter.worker_group ADD COLUMN IF NOT EXISTS retired_at timestamptz;
