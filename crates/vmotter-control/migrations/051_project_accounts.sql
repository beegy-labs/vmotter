CREATE TABLE IF NOT EXISTS vmotter.project_accounts (
    project_id text PRIMARY KEY REFERENCES vmotter.projects (id),
    username text NOT NULL UNIQUE,
    password_hash text NOT NULL
);

CREATE TABLE IF NOT EXISTS vmotter.project_sessions (
    token_hash bytea PRIMARY KEY,
    project_id text NOT NULL REFERENCES vmotter.project_accounts (project_id) ON DELETE CASCADE,
    expires_at timestamptz NOT NULL
);
CREATE INDEX IF NOT EXISTS project_sessions_project_expiry
    ON vmotter.project_sessions (project_id, expires_at DESC);
