CREATE TABLE IF NOT EXISTS vmotter.cloudflare_dns (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    owner uuid NOT NULL DEFAULT gen_random_uuid(),
    zone_id text,
    zone_name text,
    token bytea,
    CHECK ((zone_id IS NULL AND zone_name IS NULL AND token IS NULL)
        OR (zone_id IS NOT NULL AND zone_name IS NOT NULL AND token IS NOT NULL))
);

INSERT INTO vmotter.cloudflare_dns (id) VALUES (true) ON CONFLICT (id) DO NOTHING;
