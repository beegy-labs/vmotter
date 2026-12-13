CREATE TABLE IF NOT EXISTS vmotter.worker_releases (
    id text PRIMARY KEY,
    spec jsonb NOT NULL
);
