ALTER TABLE vmotter.subnets ADD COLUMN IF NOT EXISTS external_dhcp boolean NOT NULL DEFAULT false;
-- A controller currently observes a single externally managed guest lease file.
CREATE UNIQUE INDEX IF NOT EXISTS one_external_guest_subnet
    ON vmotter.subnets (external_dhcp) WHERE external_dhcp;

CREATE TABLE IF NOT EXISTS vmotter.physical_servers (
    id uuid PRIMARY KEY,
    name text NOT NULL UNIQUE,
    site_id uuid REFERENCES vmotter.fleet_sites(id),
    roles text[] NOT NULL CHECK (cardinality(roles)>0),
    worker_id uuid UNIQUE REFERENCES vmotter.fleet_hosts(id),
    CHECK ((site_id IS NULL) = (worker_id IS NOT NULL)),
    CHECK (('compute'=ANY(roles)) = (worker_id IS NOT NULL))
);
