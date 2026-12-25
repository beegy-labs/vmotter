CREATE TABLE IF NOT EXISTS vmotter.dedicated_compute_hosts (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    name text NOT NULL CHECK (length(name) BETWEEN 1 AND 63),
    project_id text NOT NULL REFERENCES vmotter.projects(id),
    zone_id uuid NOT NULL REFERENCES vmotter.network_zones(id),
    machine_id uuid NOT NULL UNIQUE,
    management_address inet NOT NULL UNIQUE
        CHECK (family(management_address)=4 AND masklen(management_address)=32),
    host_key_fingerprint text NOT NULL UNIQUE
        CHECK (host_key_fingerprint ~ '^SHA256:[A-Za-z0-9+/]{43}$'),
    registered_by uuid NOT NULL REFERENCES vmotter.users(id),
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (id, project_id),
    UNIQUE (project_id, name)
);

-- This is an exclusive reservation for preflight. It does not count as a VM or a Ready Node.
CREATE TABLE IF NOT EXISTS vmotter.dedicated_compute_reservations (
    host_id uuid PRIMARY KEY,
    project_id text NOT NULL,
    cluster_id uuid NOT NULL,
    requested_by uuid NOT NULL REFERENCES vmotter.users(id),
    created_at timestamptz NOT NULL DEFAULT now(),
    FOREIGN KEY (host_id, project_id) REFERENCES vmotter.dedicated_compute_hosts(id, project_id),
    FOREIGN KEY (cluster_id, project_id) REFERENCES vmotter.vks_clusters(id, project_id)
);
