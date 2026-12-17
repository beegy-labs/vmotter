ALTER TABLE vmotter.network_ports
    ADD COLUMN IF NOT EXISTS edge_withdrawn_at timestamptz,
    ADD COLUMN IF NOT EXISTS edge_withdrawal_offer uuid,
    ADD COLUMN IF NOT EXISTS edge_withdrawal_offered_at timestamptz;
