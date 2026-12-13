CREATE TABLE IF NOT EXISTS vmotter.load_balancer_samples_pending (
    project_id text NOT NULL REFERENCES vmotter.projects (id),
    load_balancer_id uuid NOT NULL,
    hostname text NOT NULL,
    window_start bigint NOT NULL,
    counters jsonb NOT NULL,
    uploaded_at timestamptz,
    PRIMARY KEY (load_balancer_id, hostname, window_start)
);
