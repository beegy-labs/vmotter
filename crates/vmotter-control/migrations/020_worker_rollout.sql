CREATE TABLE IF NOT EXISTS vmotter.worker_rollouts (
    id uuid PRIMARY KEY,
    target_release text NOT NULL REFERENCES vmotter.worker_releases (id),
    releases text[] NOT NULL CHECK (cardinality(releases) > 0),
    stage integer NOT NULL DEFAULT 0 CHECK (stage >= 0),
    completed boolean NOT NULL DEFAULT false,
    message text,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE UNIQUE INDEX IF NOT EXISTS worker_rollouts_one_active
    ON vmotter.worker_rollouts ((true)) WHERE NOT completed;

CREATE TABLE IF NOT EXISTS vmotter.worker_replacements (
    rollout_id uuid NOT NULL REFERENCES vmotter.worker_rollouts (id),
    stage integer NOT NULL CHECK (stage >= 0),
    old_job uuid NOT NULL REFERENCES vmotter.jobs (id),
    new_job uuid NOT NULL UNIQUE REFERENCES vmotter.jobs (id),
    PRIMARY KEY (rollout_id, stage, old_job)
);
