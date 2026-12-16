CREATE TABLE IF NOT EXISTS vmotter.fleet_installation (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    id uuid NOT NULL UNIQUE DEFAULT gen_random_uuid()
);

INSERT INTO vmotter.fleet_installation (singleton) VALUES (true)
ON CONFLICT DO NOTHING;

CREATE TABLE IF NOT EXISTS vmotter.fleet_sites (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    zone_id uuid NOT NULL REFERENCES vmotter.network_zones(id),
    name text NOT NULL,
    UNIQUE (zone_id, name)
);

CREATE TABLE IF NOT EXISTS vmotter.fleet_hosts (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    worker_name text NOT NULL UNIQUE,
    site_id uuid REFERENCES vmotter.fleet_sites(id),
    install_source text NOT NULL DEFAULT 'unknown'
        CHECK (install_source IN ('unknown', 'manual', 'cli', 'ansible')),
    installed_at timestamptz,
    deployment_run text,
    version text,
    registered_at timestamptz NOT NULL DEFAULT clock_timestamp()
);

CREATE TABLE IF NOT EXISTS vmotter.fleet_host_events (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    host_id uuid NOT NULL REFERENCES vmotter.fleet_hosts(id),
    actor text NOT NULL,
    source text NOT NULL,
    action text NOT NULL,
    recorded_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    details jsonb NOT NULL
);

CREATE INDEX IF NOT EXISTS fleet_host_events_host_id ON vmotter.fleet_host_events(host_id, id DESC);
