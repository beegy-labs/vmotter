ALTER TABLE vmotter.cloudflare_dns
    ADD COLUMN IF NOT EXISTS sync_status jsonb,
    ADD COLUMN IF NOT EXISTS sync_checked_at timestamptz;

CREATE TABLE IF NOT EXISTS vmotter.gateway_offers (
    token uuid PRIMARY KEY,
    revision bigint GENERATED ALWAYS AS IDENTITY,
    generation bigint NOT NULL,
    expires_at timestamptz NOT NULL,
    complete_until bigint NOT NULL,
    routes jsonb NOT NULL
);

CREATE TABLE IF NOT EXISTS vmotter.gateway_applied (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    revision bigint NOT NULL,
    generation bigint NOT NULL,
    complete_until bigint NOT NULL,
    routes jsonb NOT NULL
);
