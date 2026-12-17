ALTER TABLE vmotter.ssh_device_keys
    ADD COLUMN IF NOT EXISTS project_id text NOT NULL DEFAULT 'default' REFERENCES vmotter.projects (id);

CREATE UNIQUE INDEX IF NOT EXISTS ssh_device_keys_project_public_key
    ON vmotter.ssh_device_keys (project_id, public_key);

ALTER TABLE vmotter.ssh_device_keys DROP CONSTRAINT IF EXISTS ssh_device_keys_public_key_key;
