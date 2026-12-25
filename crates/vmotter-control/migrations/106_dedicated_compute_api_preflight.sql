ALTER TABLE vmotter.dedicated_compute_reservations
    ADD COLUMN IF NOT EXISTS preflight_cluster_generation bigint;
