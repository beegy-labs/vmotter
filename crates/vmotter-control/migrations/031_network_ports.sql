CREATE TABLE IF NOT EXISTS vmotter.network_ports (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    request_id uuid NOT NULL UNIQUE,
    subnet_id uuid NOT NULL REFERENCES vmotter.subnets(id),
    address inet NOT NULL CHECK (family(address) = 4 AND masklen(address) = 32),
    mac macaddr NOT NULL UNIQUE,
    released_at timestamptz
);

CREATE UNIQUE INDEX IF NOT EXISTS network_ports_active_address
    ON vmotter.network_ports(subnet_id, address) WHERE released_at IS NULL;

CREATE TABLE IF NOT EXISTS vmotter.security_groups (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    vpc_id uuid NOT NULL REFERENCES vmotter.vpcs(id),
    name text NOT NULL,
    UNIQUE (vpc_id, name),
    UNIQUE (id, vpc_id)
);

CREATE TABLE IF NOT EXISTS vmotter.security_group_rules (
    vpc_id uuid NOT NULL,
    group_id uuid NOT NULL,
    peer_id uuid NOT NULL,
    direction text NOT NULL CHECK (direction IN ('ingress', 'egress')),
    protocol text NOT NULL CHECK (protocol IN ('tcp', 'udp')),
    port integer NOT NULL CHECK (port BETWEEN 1 AND 65535),
    PRIMARY KEY (group_id, peer_id, direction, protocol, port),
    FOREIGN KEY (group_id, vpc_id) REFERENCES vmotter.security_groups(id, vpc_id),
    FOREIGN KEY (peer_id, vpc_id) REFERENCES vmotter.security_groups(id, vpc_id)
);

CREATE TABLE IF NOT EXISTS vmotter.network_port_security_groups (
    port_id uuid NOT NULL REFERENCES vmotter.network_ports(id),
    group_id uuid NOT NULL REFERENCES vmotter.security_groups(id),
    PRIMARY KEY (port_id, group_id)
);
