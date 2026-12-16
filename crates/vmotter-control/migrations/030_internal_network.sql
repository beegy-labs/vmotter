CREATE TABLE IF NOT EXISTS vmotter.network_regions (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    name text NOT NULL UNIQUE
);

CREATE TABLE IF NOT EXISTS vmotter.network_zones (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    region_id uuid NOT NULL REFERENCES vmotter.network_regions(id),
    name text NOT NULL,
    UNIQUE (region_id, name),
    UNIQUE (id, region_id)
);

CREATE TABLE IF NOT EXISTS vmotter.vpcs (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    project_id text NOT NULL REFERENCES vmotter.projects(id),
    region_id uuid NOT NULL REFERENCES vmotter.network_regions(id),
    name text NOT NULL,
    UNIQUE (project_id, region_id, name),
    UNIQUE (id, region_id)
);

CREATE TABLE IF NOT EXISTS vmotter.subnets (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    vpc_id uuid NOT NULL,
    zone_id uuid NOT NULL,
    region_id uuid NOT NULL,
    name text NOT NULL,
    prefix cidr NOT NULL CHECK (
        family(prefix) = 4 AND masklen(prefix) <= 30 AND
        (prefix <<= '10.0.0.0/8'::cidr OR prefix <<= '172.16.0.0/12'::cidr
         OR prefix <<= '192.168.0.0/16'::cidr)
    ),
    UNIQUE (vpc_id, zone_id, name),
    FOREIGN KEY (vpc_id, region_id) REFERENCES vmotter.vpcs(id, region_id),
    FOREIGN KEY (zone_id, region_id) REFERENCES vmotter.network_zones(id, region_id),
    EXCLUDE USING gist (prefix inet_ops WITH &&)
);

CREATE TABLE IF NOT EXISTS vmotter.network_exclusions (
    prefix cidr PRIMARY KEY CHECK (family(prefix) = 4)
);
