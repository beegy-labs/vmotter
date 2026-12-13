ALTER TABLE vmotter.worker_replacements
    ADD COLUMN IF NOT EXISTS node_removed boolean NOT NULL DEFAULT false,
    ADD COLUMN IF NOT EXISTS retirement_error text;
