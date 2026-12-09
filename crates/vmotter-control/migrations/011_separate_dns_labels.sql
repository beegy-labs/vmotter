ALTER TABLE vmotter.jobs
    ADD COLUMN IF NOT EXISTS private_dns_label text,
    ADD COLUMN IF NOT EXISTS public_dns_label text;

CREATE UNIQUE INDEX IF NOT EXISTS jobs_private_dns_label_unique ON vmotter.jobs(private_dns_label);
CREATE UNIQUE INDEX IF NOT EXISTS jobs_public_dns_label_unique ON vmotter.jobs(public_dns_label);
