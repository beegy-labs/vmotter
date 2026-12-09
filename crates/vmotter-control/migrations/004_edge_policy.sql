CREATE TABLE IF NOT EXISTS vmotter.edge_policy (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    generation bigint NOT NULL DEFAULT 0,
    policy jsonb NOT NULL DEFAULT '{"http":[],"tcp":[]}'::jsonb,
    status jsonb,
    reported_at timestamptz
);
INSERT INTO vmotter.edge_policy (id) VALUES (true) ON CONFLICT DO NOTHING;
