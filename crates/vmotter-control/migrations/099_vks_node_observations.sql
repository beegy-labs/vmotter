ALTER TABLE vmotter.vks_clusters ADD COLUMN IF NOT EXISTS nodes_checked_at timestamptz;

CREATE TABLE IF NOT EXISTS vmotter.vks_node_observations (
    cluster_id uuid PRIMARY KEY REFERENCES vmotter.vks_clusters(id),
    generation bigint NOT NULL CHECK (generation>0),
    checked_at timestamptz NOT NULL,
    nodes jsonb NOT NULL CHECK (jsonb_typeof(nodes)='array' AND jsonb_array_length(nodes)<=64)
);
