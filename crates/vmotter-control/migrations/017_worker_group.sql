CREATE TABLE IF NOT EXISTS vmotter.worker_group (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    release_id text NOT NULL REFERENCES vmotter.worker_releases (id),
    desired_count integer NOT NULL CHECK (desired_count >= 0)
);

ALTER TABLE vmotter.jobs ADD COLUMN IF NOT EXISTS worker_release_id text
    REFERENCES vmotter.worker_releases (id);
