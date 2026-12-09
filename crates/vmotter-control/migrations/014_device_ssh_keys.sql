CREATE TABLE IF NOT EXISTS vmotter.ssh_device_keys (
    id uuid PRIMARY KEY,
    name text NOT NULL,
    public_key text NOT NULL UNIQUE,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS vmotter.ssh_device_key_state (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    generation bigint NOT NULL DEFAULT 0 CHECK (generation >= 0)
);

INSERT INTO vmotter.ssh_device_key_state (id) VALUES (true) ON CONFLICT (id) DO NOTHING;

ALTER TABLE vmotter.jobs
    ADD COLUMN IF NOT EXISTS ssh_device_keys_generation bigint NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS ssh_device_keys_attempted_at timestamptz;
