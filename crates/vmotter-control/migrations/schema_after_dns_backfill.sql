-- 012 cloudflare dns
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

-- 013 dns regions
ALTER TABLE vmotter.domain_settings
    ADD COLUMN IF NOT EXISTS default_dns_region text;

ALTER TABLE vmotter.jobs
    ADD COLUMN IF NOT EXISTS dns_region text;

CREATE TABLE IF NOT EXISTS vmotter.dns_region_ingress (
    region text PRIMARY KEY,
    address text NOT NULL
);

ALTER TABLE vmotter.cloudflare_dns DROP COLUMN IF EXISTS wildcard_tunnel;

-- 014 device ssh keys
CREATE TABLE IF NOT EXISTS vmotter.ssh_device_keys (
    id uuid PRIMARY KEY,
    name text NOT NULL,
    public_key text NOT NULL UNIQUE,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS vmotter.ssh_device_key_state (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    generation bigint NOT NULL DEFAULT 0 CHECK (generation >= 0)
);

INSERT INTO vmotter.ssh_device_key_state (id) VALUES (true) ON CONFLICT (id) DO NOTHING;

ALTER TABLE vmotter.jobs
    ADD COLUMN IF NOT EXISTS ssh_device_keys_generation bigint NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS ssh_device_keys_attempted_at timestamptz;

-- 015 instance templates
CREATE TABLE IF NOT EXISTS vmotter.instance_templates (
    id uuid PRIMARY KEY,
    name text NOT NULL,
    image text NOT NULL,
    vcpus integer NOT NULL CHECK (vcpus > 0),
    memory_mib integer NOT NULL CHECK (memory_mib >= 1024 AND memory_mib % 1024 = 0),
    revision integer NOT NULL DEFAULT 1,
    enabled boolean NOT NULL DEFAULT true
);

CREATE UNIQUE INDEX IF NOT EXISTS instance_templates_name
    ON vmotter.instance_templates (lower(name));

ALTER TABLE vmotter.jobs ADD COLUMN IF NOT EXISTS template_id uuid
    REFERENCES vmotter.instance_templates (id);

-- 016 worker releases
CREATE TABLE IF NOT EXISTS vmotter.worker_releases (
    id text PRIMARY KEY,
    spec jsonb NOT NULL
);

-- 017 worker group
CREATE TABLE IF NOT EXISTS vmotter.worker_group (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    release_id text NOT NULL REFERENCES vmotter.worker_releases (id),
    desired_count integer NOT NULL CHECK (desired_count >= 0)
);

ALTER TABLE vmotter.jobs ADD COLUMN IF NOT EXISTS worker_release_id text
    REFERENCES vmotter.worker_releases (id);

-- 018 worker group template
ALTER TABLE vmotter.worker_group
    ADD COLUMN IF NOT EXISTS template_id uuid REFERENCES vmotter.instance_templates (id),
    ADD COLUMN IF NOT EXISTS template_revision integer,
    ADD COLUMN IF NOT EXISTS vcpus integer CHECK (vcpus > 0),
    ADD COLUMN IF NOT EXISTS memory_mib integer CHECK (memory_mib >= 1024);

-- 019 worker membership
ALTER TABLE vmotter.jobs
    ADD COLUMN IF NOT EXISTS worker_node_uid text,
    ADD COLUMN IF NOT EXISTS worker_node_ready boolean NOT NULL DEFAULT false,
    ADD COLUMN IF NOT EXISTS worker_node_error text;

-- 020 worker rollout
CREATE TABLE IF NOT EXISTS vmotter.worker_rollouts (
    id uuid PRIMARY KEY,
    target_release text NOT NULL REFERENCES vmotter.worker_releases (id),
    releases text[] NOT NULL CHECK (cardinality(releases) > 0),
    stage integer NOT NULL DEFAULT 0 CHECK (stage >= 0),
    completed boolean NOT NULL DEFAULT false,
    message text,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE UNIQUE INDEX IF NOT EXISTS worker_rollouts_one_active
    ON vmotter.worker_rollouts ((true)) WHERE NOT completed;

CREATE TABLE IF NOT EXISTS vmotter.worker_replacements (
    rollout_id uuid NOT NULL REFERENCES vmotter.worker_rollouts (id),
    stage integer NOT NULL CHECK (stage >= 0),
    old_job uuid NOT NULL REFERENCES vmotter.jobs (id),
    new_job uuid NOT NULL UNIQUE REFERENCES vmotter.jobs (id),
    PRIMARY KEY (rollout_id, stage, old_job)
);

-- 021 worker retirement
ALTER TABLE vmotter.worker_replacements
    ADD COLUMN IF NOT EXISTS node_removed boolean NOT NULL DEFAULT false,
    ADD COLUMN IF NOT EXISTS retirement_error text;

-- 022 worker handoffs
ALTER TABLE vmotter.worker_replacements
    ADD COLUMN IF NOT EXISTS verified_handoffs jsonb NOT NULL DEFAULT '[]'::jsonb;

-- 023 disk sizes
ALTER TABLE vmotter.instance_templates
    ADD COLUMN IF NOT EXISTS root_disk_gib integer NOT NULL DEFAULT 24 CHECK (root_disk_gib BETWEEN 24 AND 65536),
    ADD COLUMN IF NOT EXISTS data_disk_gib integer NOT NULL DEFAULT 100 CHECK (data_disk_gib BETWEEN 1 AND 65536);

ALTER TABLE vmotter.jobs
    ADD COLUMN IF NOT EXISTS root_disk_gib integer NOT NULL DEFAULT 24 CHECK (root_disk_gib BETWEEN 24 AND 65536),
    ADD COLUMN IF NOT EXISTS data_disk_gib integer NOT NULL DEFAULT 100 CHECK (data_disk_gib BETWEEN 1 AND 65536);

ALTER TABLE vmotter.worker_group
    ADD COLUMN IF NOT EXISTS root_disk_gib integer NOT NULL DEFAULT 24 CHECK (root_disk_gib BETWEEN 24 AND 65536),
    ADD COLUMN IF NOT EXISTS data_disk_gib integer NOT NULL DEFAULT 100 CHECK (data_disk_gib BETWEEN 1 AND 65536);

-- 024 named groups
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM information_schema.columns WHERE table_schema = 'vmotter'
               AND table_name = 'worker_group' AND column_name = 'id' AND data_type = 'boolean') THEN
        ALTER TABLE vmotter.worker_group DROP CONSTRAINT worker_group_id_check,
            ALTER COLUMN id DROP DEFAULT;
        ALTER TABLE vmotter.worker_group ALTER COLUMN id TYPE text USING 'default'::text;
        ALTER TABLE vmotter.worker_group ALTER COLUMN id SET DEFAULT 'default';
    END IF;
END $$;
ALTER TABLE vmotter.jobs ADD COLUMN IF NOT EXISTS worker_group_id text REFERENCES vmotter.worker_group(id);
UPDATE vmotter.jobs SET worker_group_id = 'default'
WHERE worker_release_id IS NOT NULL AND worker_group_id IS NULL;
ALTER TABLE vmotter.worker_rollouts ADD COLUMN IF NOT EXISTS group_id text NOT NULL DEFAULT 'default'
    REFERENCES vmotter.worker_group(id);

-- 025 projects
CREATE TABLE IF NOT EXISTS vmotter.projects (
    id text PRIMARY KEY,
    owner text NOT NULL
);

-- Existing installations serve a single authenticated operator.
INSERT INTO vmotter.projects (id, owner) VALUES ('default', 'admin')
ON CONFLICT (id) DO NOTHING;

ALTER TABLE vmotter.jobs
    ADD COLUMN IF NOT EXISTS project_id text NOT NULL DEFAULT 'default'
    REFERENCES vmotter.projects (id);
ALTER TABLE vmotter.worker_group
    ADD COLUMN IF NOT EXISTS project_id text NOT NULL DEFAULT 'default'
    REFERENCES vmotter.projects (id);
ALTER TABLE vmotter.worker_group
    ADD COLUMN IF NOT EXISTS resource_id uuid NOT NULL DEFAULT gen_random_uuid() UNIQUE;

CREATE TABLE IF NOT EXISTS vmotter.load_balancer_identities (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    hostname text NOT NULL UNIQUE,
    project_id text NOT NULL DEFAULT 'default' REFERENCES vmotter.projects (id)
);

CREATE TABLE IF NOT EXISTS vmotter.resource_events (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    project_id text NOT NULL REFERENCES vmotter.projects (id),
    resource_type text NOT NULL,
    resource_id uuid NOT NULL,
    action text NOT NULL,
    recorded_at timestamptz NOT NULL DEFAULT clock_timestamp()
);

-- Record identities for legacy pools without inventing creation timestamps.
INSERT INTO vmotter.load_balancer_identities (hostname)
SELECT pool->>'hostname'
FROM vmotter.edge_policy
CROSS JOIN LATERAL jsonb_array_elements(COALESCE(policy->'load_balancers', '[]'::jsonb)) AS pool
ON CONFLICT (hostname) DO NOTHING;

CREATE OR REPLACE FUNCTION vmotter.sync_load_balancer_identities()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.policy->'load_balancers' IS NOT DISTINCT FROM NEW.policy->'load_balancers' THEN
        RETURN NEW;
    END IF;

    WITH removed AS (
        DELETE FROM vmotter.load_balancer_identities AS identity
        WHERE NOT EXISTS (
            SELECT 1
            FROM jsonb_array_elements(COALESCE(NEW.policy->'load_balancers', '[]'::jsonb)) AS pool
            WHERE pool->>'hostname' = identity.hostname
        )
        RETURNING id, project_id
    )
    INSERT INTO vmotter.resource_events (project_id, resource_type, resource_id, action)
    SELECT project_id, 'load_balancer', id, 'removed' FROM removed;

    WITH added AS (
        INSERT INTO vmotter.load_balancer_identities (hostname, project_id)
        SELECT pool->>'hostname', COALESCE(pool->>'project_id', 'default')
        FROM jsonb_array_elements(COALESCE(NEW.policy->'load_balancers', '[]'::jsonb)) AS pool
        ON CONFLICT (hostname) DO NOTHING
        RETURNING id, project_id
    )
    INSERT INTO vmotter.resource_events (project_id, resource_type, resource_id, action)
    SELECT project_id, 'load_balancer', id, 'created' FROM added;

    RETURN NEW;
END
$$;

CREATE OR REPLACE TRIGGER load_balancer_identities
AFTER UPDATE OF policy ON vmotter.edge_policy
FOR EACH ROW EXECUTE FUNCTION vmotter.sync_load_balancer_identities();

-- 026 load balancer samples
CREATE TABLE IF NOT EXISTS vmotter.load_balancer_samples_pending (
    project_id text NOT NULL REFERENCES vmotter.projects (id),
    load_balancer_id uuid NOT NULL,
    hostname text NOT NULL,
    window_start bigint NOT NULL,
    counters jsonb NOT NULL,
    uploaded_at timestamptz,
    PRIMARY KEY (load_balancer_id, hostname, window_start)
);

-- 027 monitoring
ALTER TABLE vmotter.jobs ADD COLUMN IF NOT EXISTS monitoring_slot integer;
CREATE UNIQUE INDEX IF NOT EXISTS monitoring_slot_unique
    ON vmotter.jobs (dns_region, monitoring_slot)
    WHERE monitoring_slot IS NOT NULL;

CREATE TABLE IF NOT EXISTS vmotter.monitoring (
    region text PRIMARY KEY,
    vm_count integer NOT NULL CHECK (vm_count >= 0)
);

ALTER TABLE vmotter.monitoring
    ADD COLUMN IF NOT EXISTS applied_vm_count integer,
    ADD COLUMN IF NOT EXISTS applied_manifest jsonb,
    ADD COLUMN IF NOT EXISTS deployment_error text;

-- 028 internal only
ALTER TABLE vmotter.jobs
    ADD COLUMN IF NOT EXISTS internal_only boolean NOT NULL DEFAULT false;

-- 029 guest network
CREATE TABLE IF NOT EXISTS vmotter.guest_network (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    settings jsonb NOT NULL
);

-- 030 internal network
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

-- 031 network ports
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

-- 032 monitoring logs
ALTER TABLE vmotter.monitoring
    ADD COLUMN IF NOT EXISTS log_enabled boolean NOT NULL DEFAULT true,
    ADD COLUMN IF NOT EXISTS log_days integer NOT NULL DEFAULT 3 CHECK (log_days BETWEEN 1 AND 30);

-- 033 fleet registry
CREATE TABLE IF NOT EXISTS vmotter.fleet_installation (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    id uuid NOT NULL UNIQUE DEFAULT gen_random_uuid()
);

INSERT INTO vmotter.fleet_installation (singleton) VALUES (true)
ON CONFLICT DO NOTHING;

CREATE TABLE IF NOT EXISTS vmotter.fleet_sites (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    zone_id uuid NOT NULL REFERENCES vmotter.network_zones(id),
    name text NOT NULL,
    UNIQUE (zone_id, name)
);

CREATE TABLE IF NOT EXISTS vmotter.fleet_hosts (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    worker_name text NOT NULL UNIQUE,
    site_id uuid REFERENCES vmotter.fleet_sites(id),
    install_source text NOT NULL DEFAULT 'unknown'
        CHECK (install_source IN ('unknown', 'manual', 'cli', 'ansible')),
    installed_at timestamptz,
    deployment_run text,
    version text,
    registered_at timestamptz NOT NULL DEFAULT clock_timestamp()
);

CREATE TABLE IF NOT EXISTS vmotter.fleet_host_events (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    host_id uuid NOT NULL REFERENCES vmotter.fleet_hosts(id),
    actor text NOT NULL,
    source text NOT NULL,
    action text NOT NULL,
    recorded_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    details jsonb NOT NULL
);

CREATE INDEX IF NOT EXISTS fleet_host_events_host_id ON vmotter.fleet_host_events(host_id, id DESC);

-- 034 viewer sessions
CREATE TABLE IF NOT EXISTS vmotter.viewer_sessions (
    token_hash bytea PRIMARY KEY CHECK (octet_length(token_hash) = 32),
    expires_at timestamptz NOT NULL,
    credential_fingerprint bytea NOT NULL CHECK (octet_length(credential_fingerprint) = 32)
);

-- 035 port evidence
CREATE TABLE IF NOT EXISTS vmotter.network_port_bindings (
    id uuid NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    port_id uuid PRIMARY KEY REFERENCES vmotter.network_ports(id),
    host_id uuid NOT NULL REFERENCES vmotter.fleet_hosts(id),
    vm_id uuid NOT NULL,
    bridge text NOT NULL,
    tap text NOT NULL,
    cluster_id text,
    node_uid uuid,
    registered_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT paired_cluster_node CHECK ((cluster_id IS NULL) = (node_uid IS NULL)),
    UNIQUE (host_id, tap)
);

CREATE TABLE IF NOT EXISTS vmotter.network_port_evidence (
    binding_id uuid PRIMARY KEY REFERENCES vmotter.network_port_bindings(id) ON DELETE CASCADE,
    state text NOT NULL CHECK (state IN ('connected', 'inactive', 'missing', 'mismatch', 'unknown')),
    observed_at timestamptz NOT NULL,
    last_confirmed_at timestamptz
);

-- 036 observation snapshots
CREATE SEQUENCE IF NOT EXISTS vmotter.observation_revision AS bigint;

CREATE TABLE IF NOT EXISTS vmotter.observation_snapshots (
    kind text NOT NULL,
    source text NOT NULL,
    revision bigint NOT NULL DEFAULT nextval('vmotter.observation_revision'),
    last_attempt_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    observed_at timestamptz,
    failed_at timestamptz,
    sample jsonb,
    PRIMARY KEY (kind, source)
);

-- 037 dns sync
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

-- 038 job execution
ALTER TABLE vmotter.jobs
    ADD COLUMN IF NOT EXISTS creation_attempts integer NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS deletion_attempts integer NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS last_started_at timestamptz,
    ADD COLUMN IF NOT EXISTS last_finished_at timestamptz;

-- 039 explicit log policy
ALTER TABLE vmotter.monitoring
    ADD COLUMN IF NOT EXISTS log_policy_requested boolean NOT NULL DEFAULT false;

-- Retain policies saved or applied by earlier releases. Old default values
-- alone do not prove an operator selected the policy.
UPDATE vmotter.monitoring SET log_policy_requested = true
WHERE NOT log_policy_requested
  AND (jsonb_typeof(applied_manifest->'logs') = 'object' OR NOT log_enabled OR log_days <> 3);

-- 040 site inventory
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
