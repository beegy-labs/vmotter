ALTER TABLE vmotter.worker_group ADD COLUMN IF NOT EXISTS subnet_id uuid REFERENCES vmotter.subnets(id);
ALTER TABLE vmotter.worker_group ADD COLUMN IF NOT EXISTS subnet_worker text;
ALTER TABLE vmotter.network_ports ADD COLUMN IF NOT EXISTS edge_withdrawal_required boolean NOT NULL DEFAULT false;
