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
