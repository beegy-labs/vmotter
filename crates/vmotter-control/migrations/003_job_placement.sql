ALTER TABLE vmotter.jobs
    ADD COLUMN IF NOT EXISTS vcpus integer NOT NULL DEFAULT 2 CHECK (vcpus > 0),
    ADD COLUMN IF NOT EXISTS memory_mib integer NOT NULL DEFAULT 4096 CHECK (memory_mib >= 1024),
    ADD COLUMN IF NOT EXISTS automatic boolean NOT NULL DEFAULT false,
    ADD COLUMN IF NOT EXISTS error text,
    ADD COLUMN IF NOT EXISTS lan boolean NOT NULL DEFAULT false,
    ADD COLUMN IF NOT EXISTS dns_alias text;
CREATE UNIQUE INDEX IF NOT EXISTS jobs_dns_alias_unique ON vmotter.jobs(dns_alias) WHERE dns_alias IS NOT NULL;
