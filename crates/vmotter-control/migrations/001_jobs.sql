CREATE SCHEMA IF NOT EXISTS vmotter;

CREATE TABLE IF NOT EXISTS vmotter.jobs (
    id uuid PRIMARY KEY,
    request_id uuid NOT NULL UNIQUE,
    host text NOT NULL CHECK (length(host) > 0),
    name text NOT NULL CHECK (length(name) > 0),
    image text NOT NULL CHECK (length(image) > 0),
    status text NOT NULL DEFAULT 'queued'
        CHECK (status IN ('queued', 'running', 'succeeded', 'failed')),
    created_at timestamptz NOT NULL DEFAULT now()
);
