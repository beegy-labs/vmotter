ALTER TABLE vmotter.worker_group
    ADD COLUMN IF NOT EXISTS template_id uuid REFERENCES vmotter.instance_templates (id),
    ADD COLUMN IF NOT EXISTS template_revision integer,
    ADD COLUMN IF NOT EXISTS vcpus integer CHECK (vcpus > 0),
    ADD COLUMN IF NOT EXISTS memory_mib integer CHECK (memory_mib >= 1024);
