ALTER TABLE vmotter.instance_templates
    ADD COLUMN IF NOT EXISTS root_disk_gib integer NOT NULL DEFAULT 24 CHECK (root_disk_gib BETWEEN 24 AND 65536),
    ADD COLUMN IF NOT EXISTS data_disk_gib integer NOT NULL DEFAULT 100 CHECK (data_disk_gib BETWEEN 1 AND 65536);

ALTER TABLE vmotter.jobs
    ADD COLUMN IF NOT EXISTS root_disk_gib integer NOT NULL DEFAULT 24 CHECK (root_disk_gib BETWEEN 24 AND 65536),
    ADD COLUMN IF NOT EXISTS data_disk_gib integer NOT NULL DEFAULT 100 CHECK (data_disk_gib BETWEEN 1 AND 65536);

ALTER TABLE vmotter.worker_group
    ADD COLUMN IF NOT EXISTS root_disk_gib integer NOT NULL DEFAULT 24 CHECK (root_disk_gib BETWEEN 24 AND 65536),
    ADD COLUMN IF NOT EXISTS data_disk_gib integer NOT NULL DEFAULT 100 CHECK (data_disk_gib BETWEEN 1 AND 65536);
