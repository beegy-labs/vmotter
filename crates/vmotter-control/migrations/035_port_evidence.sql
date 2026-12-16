CREATE TABLE IF NOT EXISTS vmotter.network_port_bindings (
    id uuid NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    port_id uuid PRIMARY KEY REFERENCES vmotter.network_ports(id),
    host_id uuid NOT NULL REFERENCES vmotter.fleet_hosts(id),
    vm_id uuid NOT NULL,
    bridge text NOT NULL,
    tap text NOT NULL,
    cluster_id text,
    node_uid uuid,
    registered_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT paired_cluster_node CHECK ((cluster_id IS NULL) = (node_uid IS NULL)),
    UNIQUE (host_id, tap)
);

CREATE TABLE IF NOT EXISTS vmotter.network_port_evidence (
    binding_id uuid PRIMARY KEY REFERENCES vmotter.network_port_bindings(id) ON DELETE CASCADE,
    state text NOT NULL CHECK (state IN ('connected', 'inactive', 'missing', 'mismatch', 'unknown')),
    observed_at timestamptz NOT NULL,
    last_confirmed_at timestamptz
);
