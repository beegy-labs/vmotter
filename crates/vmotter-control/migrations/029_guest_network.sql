CREATE TABLE IF NOT EXISTS vmotter.guest_network (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    settings jsonb NOT NULL
);
