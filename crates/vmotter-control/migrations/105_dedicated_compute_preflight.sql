ALTER TABLE vmotter.dedicated_compute_reservations
    ADD COLUMN IF NOT EXISTS preflight_attempt uuid,
    ADD COLUMN IF NOT EXISTS preflight_started_at timestamptz,
    ADD COLUMN IF NOT EXISTS preflight_completed_at timestamptz,
    ADD COLUMN IF NOT EXISTS preflight_observation jsonb;
