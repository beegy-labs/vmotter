ALTER TABLE vmotter.domain_settings
    ADD COLUMN IF NOT EXISTS default_dns_region text;

ALTER TABLE vmotter.jobs
    ADD COLUMN IF NOT EXISTS dns_region text;

CREATE TABLE IF NOT EXISTS vmotter.dns_region_ingress (
    region text PRIMARY KEY,
    address text NOT NULL
);

ALTER TABLE vmotter.cloudflare_dns DROP COLUMN IF EXISTS wildcard_tunnel;
