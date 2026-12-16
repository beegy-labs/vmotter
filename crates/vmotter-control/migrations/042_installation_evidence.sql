CREATE TABLE IF NOT EXISTS vmotter.installation_role_evidence (
    server_id uuid NOT NULL REFERENCES vmotter.physical_servers(id) ON DELETE CASCADE,
    role text NOT NULL CHECK (role IN ('controller', 'edge', 'compute')),
    binding_id uuid NOT NULL,
    verified_at timestamptz,
    last_success_at timestamptz,
    last_failure_at timestamptz,
    version text,
    policy_generation bigint,
    PRIMARY KEY (server_id, role)
);
