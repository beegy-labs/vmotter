CREATE TABLE IF NOT EXISTS vmotter.vks_api_credentials (
    id uuid PRIMARY KEY,
    cluster_id uuid NOT NULL,
    project_id text NOT NULL,
    principal_id uuid NOT NULL REFERENCES vmotter.users(id),
    cluster_generation bigint NOT NULL CHECK (cluster_generation>0),
    role text NOT NULL CHECK (role IN ('viewer','operator')),
    requested_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz,
    state text NOT NULL DEFAULT 'requested' CHECK (state IN ('requested','issued','failed','revoked')),
    FOREIGN KEY (cluster_id,project_id) REFERENCES vmotter.vks_clusters(id,project_id),
    CHECK (state <> 'issued' OR expires_at IS NOT NULL)
);
