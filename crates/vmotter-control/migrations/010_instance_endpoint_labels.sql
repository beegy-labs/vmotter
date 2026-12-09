ALTER TABLE vmotter.jobs ADD COLUMN IF NOT EXISTS endpoint_label text;

UPDATE vmotter.jobs SET endpoint_label = replace(id::text, '-', '') WHERE endpoint_label IS NULL;

ALTER TABLE vmotter.jobs
    ALTER COLUMN endpoint_label SET NOT NULL,
    ALTER COLUMN endpoint_label SET DEFAULT replace(gen_random_uuid()::text, '-', '');

CREATE UNIQUE INDEX IF NOT EXISTS jobs_endpoint_label_unique ON vmotter.jobs(endpoint_label);
