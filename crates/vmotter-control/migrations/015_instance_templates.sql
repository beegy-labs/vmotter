CREATE TABLE IF NOT EXISTS vmotter.instance_templates (
    id uuid PRIMARY KEY,
    name text NOT NULL,
    image text NOT NULL,
    vcpus integer NOT NULL CHECK (vcpus > 0),
    memory_mib integer NOT NULL CHECK (memory_mib >= 1024 AND memory_mib % 1024 = 0),
    revision integer NOT NULL DEFAULT 1,
    enabled boolean NOT NULL DEFAULT true
);

CREATE UNIQUE INDEX IF NOT EXISTS instance_templates_name
    ON vmotter.instance_templates (lower(name));

ALTER TABLE vmotter.jobs ADD COLUMN IF NOT EXISTS template_id uuid
    REFERENCES vmotter.instance_templates (id);
