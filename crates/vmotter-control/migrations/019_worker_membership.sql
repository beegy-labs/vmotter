ALTER TABLE vmotter.jobs
    ADD COLUMN IF NOT EXISTS worker_node_uid text,
    ADD COLUMN IF NOT EXISTS worker_node_ready boolean NOT NULL DEFAULT false,
    ADD COLUMN IF NOT EXISTS worker_node_error text;
