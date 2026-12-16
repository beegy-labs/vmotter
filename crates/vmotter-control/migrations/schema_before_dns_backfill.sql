-- 001 jobs
CREATE SCHEMA IF NOT EXISTS vmotter;

CREATE TABLE IF NOT EXISTS vmotter.jobs (
    id uuid PRIMARY KEY,
    request_id uuid NOT NULL UNIQUE,
    host text NOT NULL CHECK (length(host) > 0),
    name text NOT NULL CHECK (length(name) > 0),
    image text NOT NULL CHECK (length(image) > 0),
    status text NOT NULL DEFAULT 'queued'
        CHECK (status IN ('queued', 'running', 'succeeded', 'failed')),
    created_at timestamptz NOT NULL DEFAULT now()
);

-- 002 job result
ALTER TABLE vmotter.jobs ADD COLUMN IF NOT EXISTS result jsonb;

-- 003 job placement
ALTER TABLE vmotter.jobs
    ADD COLUMN IF NOT EXISTS vcpus integer NOT NULL DEFAULT 2 CHECK (vcpus > 0),
    ADD COLUMN IF NOT EXISTS memory_mib integer NOT NULL DEFAULT 4096 CHECK (memory_mib >= 1024),
    ADD COLUMN IF NOT EXISTS automatic boolean NOT NULL DEFAULT false,
    ADD COLUMN IF NOT EXISTS error text,
    ADD COLUMN IF NOT EXISTS lan boolean NOT NULL DEFAULT false,
    ADD COLUMN IF NOT EXISTS dns_alias text;
CREATE UNIQUE INDEX IF NOT EXISTS jobs_dns_alias_unique ON vmotter.jobs(dns_alias) WHERE dns_alias IS NOT NULL;

-- 004 edge policy
CREATE TABLE IF NOT EXISTS vmotter.edge_policy (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    generation bigint NOT NULL DEFAULT 0,
    policy jsonb NOT NULL DEFAULT '{"http":[],"tcp":[]}'::jsonb,
    status jsonb,
    reported_at timestamptz
);
INSERT INTO vmotter.edge_policy (id) VALUES (true) ON CONFLICT DO NOTHING;

-- 005 instance deletion
ALTER TABLE vmotter.jobs
    ADD COLUMN IF NOT EXISTS deletion_state TEXT
        CHECK (deletion_state IN ('queued', 'running', 'failed', 'deleted')),
    ADD COLUMN IF NOT EXISTS deletion_error TEXT,
    ADD COLUMN IF NOT EXISTS deletion_edge_generation BIGINT;

-- 006 worker cpu allocation
CREATE TABLE IF NOT EXISTS vmotter.worker_cpu_allocation (
    worker text PRIMARY KEY,
    percent smallint NOT NULL CHECK (percent BETWEEN 100 AND 200)
);

-- 007 instance domains
CREATE TABLE IF NOT EXISTS vmotter.domain_settings (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    cloudflare_enabled boolean NOT NULL DEFAULT false,
    http_port integer NOT NULL DEFAULT 80 CHECK (http_port BETWEEN 1 AND 65535)
);

INSERT INTO vmotter.domain_settings (id) VALUES (true) ON CONFLICT (id) DO NOTHING;

ALTER TABLE vmotter.jobs
    ADD COLUMN IF NOT EXISTS launch_dns_alias text,
    ADD COLUMN IF NOT EXISTS public_hostname text,
    ADD COLUMN IF NOT EXISTS public_http_port integer CHECK (public_http_port BETWEEN 1 AND 65535);

CREATE UNIQUE INDEX IF NOT EXISTS jobs_public_hostname_unique ON vmotter.jobs(public_hostname)
    WHERE public_hostname IS NOT NULL AND deletion_state IS DISTINCT FROM 'deleted';

-- 008 admin password
CREATE TABLE IF NOT EXISTS vmotter.admin_password (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    password_hash text
);

INSERT INTO vmotter.admin_password (id) VALUES (true) ON CONFLICT (id) DO NOTHING;

-- 009 admin sessions
CREATE TABLE IF NOT EXISTS vmotter.admin_sessions (
    token_hash bytea PRIMARY KEY CHECK (octet_length(token_hash) = 32),
    expires_at timestamptz NOT NULL
);

-- 010 instance endpoint labels
ALTER TABLE vmotter.jobs ADD COLUMN IF NOT EXISTS endpoint_label text;

UPDATE vmotter.jobs SET endpoint_label = replace(id::text, '-', '') WHERE endpoint_label IS NULL;

ALTER TABLE vmotter.jobs
    ALTER COLUMN endpoint_label SET NOT NULL,
    ALTER COLUMN endpoint_label SET DEFAULT replace(gen_random_uuid()::text, '-', '');

CREATE UNIQUE INDEX IF NOT EXISTS jobs_endpoint_label_unique ON vmotter.jobs(endpoint_label);

-- 011 separate dns labels
ALTER TABLE vmotter.jobs
    ADD COLUMN IF NOT EXISTS private_dns_label text,
    ADD COLUMN IF NOT EXISTS public_dns_label text;

CREATE UNIQUE INDEX IF NOT EXISTS jobs_private_dns_label_unique ON vmotter.jobs(private_dns_label);
CREATE UNIQUE INDEX IF NOT EXISTS jobs_public_dns_label_unique ON vmotter.jobs(public_dns_label);
