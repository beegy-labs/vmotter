CREATE TABLE IF NOT EXISTS vmotter.edge_route_offers (
    revision bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    token uuid NOT NULL UNIQUE,
    generation bigint NOT NULL,
    issued_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    targets jsonb NOT NULL
);

CREATE TABLE IF NOT EXISTS vmotter.edge_route_confirmation (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    revision bigint NOT NULL,
    generation bigint NOT NULL,
    issued_at timestamptz NOT NULL,
    applied boolean NOT NULL,
    targets jsonb NOT NULL
);
