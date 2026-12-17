ALTER TABLE vmotter.worker_group ADD COLUMN IF NOT EXISTS display_name text;

CREATE UNIQUE INDEX IF NOT EXISTS worker_group_project_display_name
    ON vmotter.worker_group (project_id, display_name) WHERE display_name IS NOT NULL;
