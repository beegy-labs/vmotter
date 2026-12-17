ALTER TABLE vmotter.jobs ADD COLUMN IF NOT EXISTS network_port_id uuid REFERENCES vmotter.network_ports(id);
CREATE UNIQUE INDEX IF NOT EXISTS jobs_network_port_unique ON vmotter.jobs(network_port_id)
    WHERE network_port_id IS NOT NULL;
ALTER TABLE vmotter.network_ports ADD COLUMN IF NOT EXISTS withdrawn_at timestamptz;
