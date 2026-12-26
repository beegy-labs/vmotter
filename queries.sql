-- VMOtter SQL catalog. Build tools extract named sections for each database.
-- vmotter-query: postgresql/041_patch_notes.sql
CREATE TABLE IF NOT EXISTS vmotter.patch_notes (
    id uuid PRIMARY KEY,
    release_date date NOT NULL,
    title text NOT NULL CHECK (char_length(title) BETWEEN 1 AND 120),
    added text NOT NULL DEFAULT '' CHECK (char_length(added) <= 6000),
    changed text NOT NULL DEFAULT '' CHECK (char_length(changed) <= 6000),
    fixed text NOT NULL DEFAULT '' CHECK (char_length(fixed) <= 6000),
    is_published boolean NOT NULL DEFAULT false,
    revision integer NOT NULL DEFAULT 1 CHECK (revision > 0),
    CHECK (added <> '' OR changed <> '' OR fixed <> '')
);

CREATE INDEX IF NOT EXISTS patch_notes_published_date
    ON vmotter.patch_notes (release_date DESC, id DESC) WHERE is_published;

-- Import the initial development history once. An unpublished entry keeps its ID.
INSERT INTO vmotter.patch_notes (id, release_date, title, added, changed, fixed, is_published) VALUES
    ('463a8515-a974-51f8-b7fc-672197add0ee', '2026-12-16', 'VMOtter development update', '- Admin inventory for physical servers, regions, zones, VPCs, and VKS capacity. VKS views include control plane observations, worker group allocations, and pod counts.
- Worker bridge policy and virtual NIC inspection, plus Edge ingress and egress traffic counters.
- Worker installation and internal network examples.', '- Admin and Console now group their pages under Manage and Monitor. The Svelte dashboard shares navigation, API handling, and chart components.
- The Rust controller groups storage, VM placement, networking, access, and VKS code by responsibility. PostgreSQL setup consolidates 40 SQL files into two while preserving the existing execution order and DNS backfill.
- The homepage explains the project''s homelab focus and development status. Dashboard and site branding use the transparent VMOtter mark.', '- The logo now adapts to the login, loading, sidebar, and homepage backgrounds. The favicon and Apple touch icon use the same transparent mark.', true),
    ('db279b69-e234-5007-817c-270c5ef699d9', '2026-12-13', 'VMOtter development update', '- VKS worker groups, worker release management, and monitoring for the personal Kubernetes setup.
- Shared internet for VMs and project pods. The gateway provides DHCP, DNS, and NAT, with VXLAN connecting guest networks across KVM hosts. Console includes a VM connectivity check and project pod internet settings.', '', '', true),
    ('35d9b4f5-9779-5cb1-b702-aada0ab5de97', '2026-12-10', 'VMOtter development update', '- Browser SSH and device SSH key management, including PEM import.
- Regional public DNS configuration for VM hostnames, with Cloudflare integration.', '', '- Sign-in sessions persist across controller updates.
- Region validation and DNS settings feedback are clearer.', true),
    ('34d1e626-cb1b-5937-a17d-10acd79e6ceb', '2026-12-09', 'VMOtter development update', '- The Rust controller, KVM worker CLI, and Svelte dashboard for Ubuntu VMs.
- Automatic VM placement, per-host vCPU allocation, instance deletion, and Edge routing.
- Private and public VM names, HTTPS load balancing, and separate Admin and Console surfaces.
- Administrator password changes and Korean, English, Japanese, and Simplified Chinese dashboard languages.', '', '', true)
ON CONFLICT (id) DO NOTHING;
-- vmotter-query: postgresql/042_installation_evidence.sql
CREATE TABLE IF NOT EXISTS vmotter.installation_role_evidence (
    server_id uuid NOT NULL REFERENCES vmotter.physical_servers(id) ON DELETE CASCADE,
    role text NOT NULL CHECK (role IN ('controller', 'edge', 'compute')),
    binding_id uuid NOT NULL,
    verified_at timestamptz,
    last_success_at timestamptz,
    last_failure_at timestamptz,
    version text,
    policy_generation bigint,
    PRIMARY KEY (server_id, role)
);
-- vmotter-query: postgresql/043_edge_route_evidence.sql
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
-- vmotter-query: postgresql/044_managed_vm_network.sql
ALTER TABLE vmotter.jobs ADD COLUMN IF NOT EXISTS network_port_id uuid REFERENCES vmotter.network_ports(id);
CREATE UNIQUE INDEX IF NOT EXISTS jobs_network_port_unique ON vmotter.jobs(network_port_id)
    WHERE network_port_id IS NOT NULL;
ALTER TABLE vmotter.network_ports ADD COLUMN IF NOT EXISTS withdrawn_at timestamptz;
-- vmotter-query: postgresql/045_overlay_identity.sql
CREATE SEQUENCE IF NOT EXISTS vmotter.managed_vni START WITH 4096 MAXVALUE 16777215;
ALTER TABLE vmotter.subnets ADD COLUMN IF NOT EXISTS vni integer
    CHECK (vni BETWEEN 4096 AND 16777215);
CREATE UNIQUE INDEX IF NOT EXISTS managed_subnet_vni_unique ON vmotter.subnets(vni)
    WHERE vni IS NOT NULL;
-- vmotter-query: postgresql/046_ssh_tls.sql
ALTER TABLE vmotter.jobs ADD COLUMN IF NOT EXISTS ssh_tls_enabled boolean NOT NULL DEFAULT false;
-- vmotter-query: postgresql/047_project_compute_quota.sql
CREATE TABLE IF NOT EXISTS vmotter.project_compute_quotas (
    project_id text PRIMARY KEY REFERENCES vmotter.projects(id),
    vm_limit bigint CHECK (vm_limit >= 0),
    vcpu_limit bigint CHECK (vcpu_limit >= 0),
    memory_mib_limit bigint CHECK (memory_mib_limit >= 0),
    storage_gib_limit bigint CHECK (storage_gib_limit >= 0)
);
-- vmotter-query: postgresql/048_vks_managed_subnet.sql
ALTER TABLE vmotter.worker_group ADD COLUMN IF NOT EXISTS subnet_id uuid REFERENCES vmotter.subnets(id);
ALTER TABLE vmotter.worker_group ADD COLUMN IF NOT EXISTS subnet_worker text;
ALTER TABLE vmotter.network_ports ADD COLUMN IF NOT EXISTS edge_withdrawal_required boolean NOT NULL DEFAULT false;
-- vmotter-query: postgresql/049_edge_withdrawal.sql
ALTER TABLE vmotter.network_ports
    ADD COLUMN IF NOT EXISTS edge_withdrawn_at timestamptz,
    ADD COLUMN IF NOT EXISTS edge_withdrawal_offer uuid,
    ADD COLUMN IF NOT EXISTS edge_withdrawal_offered_at timestamptz;
-- vmotter-query: postgresql/050_gateway_retirement.sql
ALTER TABLE vmotter.gateway_offers
    ADD COLUMN IF NOT EXISTS draining_ports uuid[] NOT NULL DEFAULT '{}';
ALTER TABLE vmotter.gateway_applied
    ADD COLUMN IF NOT EXISTS drained_ports uuid[] NOT NULL DEFAULT '{}';

ALTER TABLE vmotter.worker_replacements
    ADD COLUMN IF NOT EXISTS verified_gateway_hosts text[] NOT NULL DEFAULT '{}';

CREATE OR REPLACE VIEW vmotter.ready_deletions AS
SELECT j.id, j.created_at
FROM vmotter.jobs j
CROSS JOIN vmotter.edge_policy edge
LEFT JOIN vmotter.network_ports port ON port.id = j.network_port_id
LEFT JOIN vmotter.gateway_applied gateway ON gateway.id AND gateway.generation = edge.generation
WHERE edge.id
    AND j.deletion_state IN ('queued', 'running')
    AND (
        j.deletion_edge_generation IS NULL
        OR (edge.generation >= j.deletion_edge_generation AND edge.status->>'applied' = 'true')
    )
    AND (
        j.worker_release_id IS NULL
        OR j.network_port_id IS NULL
        OR (
            port.id IS NOT NULL
            AND edge.status->>'applied' = 'true'
            AND port.id = ANY(gateway.drained_ports)
            AND gateway.complete_until > extract(epoch FROM clock_timestamp())
            AND NOT EXISTS (
                SELECT 1
                FROM vmotter.worker_replacements step
                JOIN vmotter.jobs replacement ON replacement.id = step.new_job
                LEFT JOIN vmotter.network_ports new_port ON new_port.id = replacement.network_port_id
                CROSS JOIN LATERAL unnest(step.verified_gateway_hosts) AS required(hostname)
                WHERE step.old_job = j.id AND NOT step.node_removed
                    AND (
                        replacement.status <> 'succeeded'
                        OR replacement.deletion_state IS NOT NULL
                        OR NOT replacement.worker_node_ready
                        OR new_port.id IS NULL
                        OR new_port.subnet_id <> port.subnet_id
                        OR new_port.withdrawn_at IS NOT NULL OR new_port.released_at IS NOT NULL
                        OR NOT COALESCE((gateway.routes->required.hostname->>'until')::bigint
                            > extract(epoch FROM clock_timestamp()), false)
                        OR NOT EXISTS (
                            SELECT 1
                            FROM jsonb_array_elements_text(gateway.routes->required.hostname->'targets') AS target(socket)
                            WHERE split_part(target.socket, ':', 1) = host(new_port.address)
                        )
                    )
            )
            AND NOT EXISTS (
                SELECT 1
                FROM jsonb_each(gateway.routes) AS route
                CROSS JOIN LATERAL jsonb_array_elements_text(route.value->'targets') AS target(socket)
                WHERE split_part(target.socket, ':', 1) = host(port.address)
            )
        )
    );
-- vmotter-query: postgresql/051_project_accounts.sql
CREATE TABLE IF NOT EXISTS vmotter.project_accounts (
    project_id text PRIMARY KEY REFERENCES vmotter.projects (id),
    username text NOT NULL UNIQUE,
    password_hash text NOT NULL
);

CREATE TABLE IF NOT EXISTS vmotter.project_sessions (
    token_hash bytea PRIMARY KEY,
    project_id text NOT NULL REFERENCES vmotter.project_accounts (project_id) ON DELETE CASCADE,
    expires_at timestamptz NOT NULL
);
CREATE INDEX IF NOT EXISTS project_sessions_project_expiry
    ON vmotter.project_sessions (project_id, expires_at DESC);
-- vmotter-query: postgresql/052_project_ssh_keys.sql
ALTER TABLE vmotter.ssh_device_keys
    ADD COLUMN IF NOT EXISTS project_id text NOT NULL DEFAULT 'default' REFERENCES vmotter.projects (id);

CREATE UNIQUE INDEX IF NOT EXISTS ssh_device_keys_project_public_key
    ON vmotter.ssh_device_keys (project_id, public_key);

ALTER TABLE vmotter.ssh_device_keys DROP CONSTRAINT IF EXISTS ssh_device_keys_public_key_key;
-- vmotter-query: postgresql/053_project_worker_groups.sql
ALTER TABLE vmotter.worker_group ADD COLUMN IF NOT EXISTS display_name text;

CREATE UNIQUE INDEX IF NOT EXISTS worker_group_project_display_name
    ON vmotter.worker_group (project_id, display_name) WHERE display_name IS NOT NULL;
-- vmotter-query: postgresql/054_edge_lease_observations.sql
ALTER TABLE vmotter.edge_policy
    ADD COLUMN IF NOT EXISTS managed_leases jsonb,
    ADD COLUMN IF NOT EXISTS managed_leases_at timestamptz;

UPDATE vmotter.edge_policy
SET managed_leases = status->'managed_leases',
    managed_leases_at = reported_at
WHERE id AND managed_leases_at IS NULL AND status->>'applied' = 'true'
    AND (status->>'generation')::bigint = generation
    AND jsonb_typeof(status->'managed_leases') = 'array';

CREATE OR REPLACE VIEW vmotter.active_edge_leases AS
SELECT port.id AS port_id, lease.expires_at
FROM vmotter.edge_policy edge
CROSS JOIN LATERAL jsonb_to_recordset(coalesce(edge.managed_leases, '[]'::jsonb))
    AS lease(subnet uuid, address text, mac text, expires_at bigint)
JOIN vmotter.network_ports port ON port.subnet_id = lease.subnet
    AND host(port.address) = lease.address AND port.mac::text = lease.mac
WHERE edge.id AND edge.managed_leases_at > now() - interval '90 seconds'
    AND lease.expires_at > extract(epoch from now())
    AND port.released_at IS NULL AND port.withdrawn_at IS NULL;
-- vmotter-query: postgresql/055_worker_group_retirement.sql
ALTER TABLE vmotter.worker_group ADD COLUMN IF NOT EXISTS retired_at timestamptz;
-- vmotter-query: postgresql/056_worker_group_cleanup.sql
ALTER TABLE vmotter.worker_group
    ADD COLUMN IF NOT EXISTS retirement_requested_at timestamptz,
    ADD COLUMN IF NOT EXISTS retirement_error text;
-- vmotter-query: postgresql/057_observation_project_identity.sql
-- Keep the legacy project key for existing APIs. Observation records use an
-- independent identity so recreating a project key cannot reveal old records.
ALTER TABLE vmotter.projects
    ADD COLUMN IF NOT EXISTS observation_id uuid NOT NULL DEFAULT gen_random_uuid();

CREATE UNIQUE INDEX IF NOT EXISTS projects_observation_id
    ON vmotter.projects (observation_id);

CREATE OR REPLACE FUNCTION vmotter.keep_observation_project_identity()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.observation_id IS DISTINCT FROM OLD.observation_id THEN
        RAISE EXCEPTION 'observation project identity is immutable' USING ERRCODE = '23514';
    END IF;
    RETURN NEW;
END;
$$;

DROP TRIGGER IF EXISTS keep_observation_project_identity ON vmotter.projects;
CREATE TRIGGER keep_observation_project_identity
    BEFORE UPDATE OF observation_id ON vmotter.projects
    FOR EACH ROW EXECUTE FUNCTION vmotter.keep_observation_project_identity();
-- vmotter-query: postgresql/058_observation_policy.sql
CREATE TABLE IF NOT EXISTS vmotter.observation_policy_revision (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    revision bigint NOT NULL DEFAULT 0 CHECK (revision >= 0),
    body_sha256 bytea
);

INSERT INTO vmotter.observation_policy_revision (singleton) VALUES (true)
ON CONFLICT DO NOTHING;

CREATE TABLE IF NOT EXISTS vmotter.observation_instance_policy (
    job_id uuid PRIMARY KEY REFERENCES vmotter.jobs(id) ON DELETE CASCADE,
    store_metrics boolean NOT NULL DEFAULT false,
    metrics boolean NOT NULL DEFAULT false,
    history boolean NOT NULL DEFAULT false,
    CHECK (store_metrics OR NOT (metrics OR history))
);

CREATE TABLE IF NOT EXISTS vmotter.observation_placements (
    resource_id uuid NOT NULL,
    generation bigint GENERATED ALWAYS AS IDENTITY,
    job_id uuid NOT NULL,
    project_id uuid NOT NULL,
    source_id text NOT NULL,
    from_ms bigint NOT NULL,
    until_ms bigint,
    PRIMARY KEY (resource_id, generation),
    CHECK (until_ms >= from_ms)
);

CREATE UNIQUE INDEX IF NOT EXISTS observation_one_active_placement
    ON vmotter.observation_placements (resource_id) WHERE until_ms IS NULL;

CREATE OR REPLACE FUNCTION vmotter.close_observation_placement()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE vmotter.observation_placements
    SET until_ms = greatest(from_ms, floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint)
    WHERE job_id = (to_jsonb(OLD)->>TG_ARGV[0])::uuid AND until_ms IS NULL;
    RETURN NULL;
END;
$$;

CREATE INDEX IF NOT EXISTS observation_placements_active_job
    ON vmotter.observation_placements (job_id) WHERE until_ms IS NULL;

DROP TRIGGER IF EXISTS observation_job_moved ON vmotter.jobs;
CREATE TRIGGER observation_job_moved
    AFTER UPDATE OF host, project_id, result, status, deletion_state, monitoring_slot ON vmotter.jobs
    FOR EACH ROW
    WHEN (OLD.host IS DISTINCT FROM NEW.host OR OLD.project_id IS DISTINCT FROM NEW.project_id
        OR (OLD.result->>'id') IS DISTINCT FROM (NEW.result->>'id') OR OLD.status IS DISTINCT FROM NEW.status
        OR OLD.deletion_state IS DISTINCT FROM NEW.deletion_state
        OR OLD.monitoring_slot IS DISTINCT FROM NEW.monitoring_slot)
    EXECUTE FUNCTION vmotter.close_observation_placement('id');

DROP TRIGGER IF EXISTS observation_job_deleted ON vmotter.jobs;
CREATE TRIGGER observation_job_deleted AFTER DELETE ON vmotter.jobs
    FOR EACH ROW EXECUTE FUNCTION vmotter.close_observation_placement('id');

CREATE OR REPLACE FUNCTION vmotter.revoke_observation_placement()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM vmotter.observation_placements WHERE job_id = OLD.job_id;
    RETURN NULL;
END;
$$;

CREATE INDEX IF NOT EXISTS observation_placements_job
    ON vmotter.observation_placements (job_id);

DROP TRIGGER IF EXISTS observation_policy_revoked ON vmotter.observation_instance_policy;
CREATE TRIGGER observation_policy_revoked
    AFTER UPDATE OF store_metrics ON vmotter.observation_instance_policy
    FOR EACH ROW WHEN (OLD.store_metrics AND NOT NEW.store_metrics)
    EXECUTE FUNCTION vmotter.revoke_observation_placement();

DROP TRIGGER IF EXISTS observation_policy_deleted ON vmotter.observation_instance_policy;
CREATE TRIGGER observation_policy_deleted AFTER DELETE ON vmotter.observation_instance_policy
    FOR EACH ROW EXECUTE FUNCTION vmotter.revoke_observation_placement();
-- vmotter-query: postgresql/059_observation_modes.sql
ALTER TABLE vmotter.observation_instance_policy
    ADD COLUMN IF NOT EXISTS metrics_mode text,
    ADD COLUMN IF NOT EXISTS history_mode text;

ALTER TABLE vmotter.observation_instance_policy
    DROP CONSTRAINT IF EXISTS observation_feature_modes;
ALTER TABLE vmotter.observation_instance_policy
    ADD CONSTRAINT observation_feature_modes CHECK (
        metrics_mode IN ('disabled', 'legacy', 'shadow', 'monitor')
        AND history_mode IN ('disabled', 'legacy', 'shadow', 'monitor')
        AND (store_metrics OR NOT (
            coalesce(metrics_mode IN ('shadow', 'monitor'), false)
            OR coalesce(history_mode IN ('shadow', 'monitor'), false)
        ))
    );
-- vmotter-query: postgresql/060_observation_registration.sql
CREATE TABLE IF NOT EXISTS vmotter.observation_registration (
    id uuid PRIMARY KEY,
    host_id uuid NOT NULL REFERENCES vmotter.fleet_hosts(id),
    role text NOT NULL CHECK (role IN ('node', 'monitor')),
    token_hash bytea NOT NULL UNIQUE CHECK (octet_length(token_hash)=32),
    expires_at_ms bigint NOT NULL,
    host_collector boolean NOT NULL DEFAULT false CHECK (NOT host_collector OR role='node'),
    revoked boolean NOT NULL DEFAULT false,
    csr_hash bytea CHECK (csr_hash IS NULL OR octet_length(csr_hash)=32),
    certificate bytea,
    certificate_sha256 bytea UNIQUE CHECK (certificate_sha256 IS NULL OR octet_length(certificate_sha256)=32),
    certificate_until_ms bigint,
    previous_sha256 bytea CHECK (previous_sha256 IS NULL OR octet_length(previous_sha256)=32),
    previous_until_ms bigint,
    CHECK (num_nonnulls(csr_hash, certificate, certificate_sha256, certificate_until_ms) IN (0,4))
);

CREATE INDEX IF NOT EXISTS observation_registration_host
    ON vmotter.observation_registration (host_id, role) WHERE NOT revoked;


CREATE UNIQUE INDEX IF NOT EXISTS observation_registration_one_active
    ON vmotter.observation_registration(host_id,role) WHERE NOT revoked AND certificate IS NOT NULL;
-- vmotter-query: postgresql/061_observation_journal.sql
CREATE TABLE IF NOT EXISTS vmotter.observation_journal (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    kind text NOT NULL CHECK (kind IN ('event', 'audit', 'traffic')),
    project_id uuid,
    resource_id uuid NOT NULL,
    data jsonb,
    action text NOT NULL CHECK (length(action) BETWEEN 1 AND 80),
    occurred_at_ms bigint NOT NULL DEFAULT floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint,
    CHECK (kind = 'audit' OR project_id IS NOT NULL),
    CHECK ((kind='traffic') = (data IS NOT NULL))
);

-- A publisher may advance past the highest visible ID after committing its copy.
-- Serialize allocation within the source transaction so a late commit cannot
-- reveal an older ID after the consumer advances its cursor.
CREATE OR REPLACE FUNCTION vmotter.append_observation_journal(
    event_kind text, event_project uuid, event_resource uuid, event_action text,
    event_time bigint DEFAULT NULL, event_data jsonb DEFAULT NULL
) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE journal_id bigint;
BEGIN
    PERFORM pg_advisory_xact_lock(197011, 6);
    INSERT INTO vmotter.observation_journal(kind,project_id,resource_id,action,occurred_at_ms,data)
    VALUES(event_kind,event_project,event_resource,event_action,
        coalesce(event_time,floor(extract(epoch FROM clock_timestamp())*1000)::bigint),event_data) RETURNING id INTO journal_id;
    RETURN journal_id;
END;
$$;

CREATE OR REPLACE FUNCTION vmotter.copy_observation_resource_event()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM vmotter.append_observation_journal('event', p.observation_id, NEW.resource_id, NEW.action)
    FROM vmotter.projects p WHERE p.id=NEW.project_id;
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS observation_resource_event ON vmotter.resource_events;
CREATE TRIGGER observation_resource_event AFTER INSERT ON vmotter.resource_events
    FOR EACH ROW EXECUTE FUNCTION vmotter.copy_observation_resource_event();

CREATE OR REPLACE FUNCTION vmotter.audit_observation_modes()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'INSERT' OR ROW(OLD.store_metrics,OLD.metrics_mode,OLD.history_mode)
                            IS DISTINCT FROM ROW(NEW.store_metrics,NEW.metrics_mode,NEW.history_mode) THEN
        PERFORM vmotter.append_observation_journal('audit', p.observation_id, NEW.job_id, 'instance_observation_policy_changed')
        FROM vmotter.jobs j JOIN vmotter.projects p ON p.id=j.project_id WHERE j.id=NEW.job_id;
    END IF;
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS audit_observation_modes ON vmotter.observation_instance_policy;
CREATE TRIGGER audit_observation_modes AFTER INSERT OR UPDATE ON vmotter.observation_instance_policy
    FOR EACH ROW EXECUTE FUNCTION vmotter.audit_observation_modes();

CREATE OR REPLACE FUNCTION vmotter.copy_observation_traffic()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM vmotter.append_observation_journal(
        'traffic', p.observation_id, NEW.load_balancer_id, 'closed_minute',
        NEW.window_start*1000, jsonb_build_object(
            'requests', NEW.counters->>'requests',
            'errors_5xx', NEW.counters->>'errors_5xx',
            'received_bytes', NEW.counters->>'received_bytes',
            'sent_bytes', NEW.counters->>'sent_bytes'))
    FROM vmotter.projects p WHERE p.id=NEW.project_id;
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS observation_traffic_window ON vmotter.load_balancer_samples_pending;
CREATE TRIGGER observation_traffic_window AFTER INSERT ON vmotter.load_balancer_samples_pending
    FOR EACH ROW EXECUTE FUNCTION vmotter.copy_observation_traffic();

CREATE OR REPLACE FUNCTION vmotter.copy_observation_instance_event()
RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE action text;
BEGIN
    IF NEW.monitoring_slot IS NOT NULL THEN
        RETURN NULL;
    END IF;
    IF OLD.deletion_state IS DISTINCT FROM NEW.deletion_state AND NEW.deletion_state='deleted' THEN
        action := 'instance_deleted';
    ELSIF OLD.status IS DISTINCT FROM NEW.status AND NEW.status='succeeded' THEN
        action := 'instance_provisioned';
    ELSIF OLD.status IS DISTINCT FROM NEW.status AND NEW.status='failed' THEN
        action := 'instance_provision_failed';
    ELSIF OLD.host IS DISTINCT FROM NEW.host AND NEW.status='succeeded' THEN
        action := 'instance_moved';
    ELSE
        RETURN NULL;
    END IF;
    PERFORM vmotter.append_observation_journal('event', p.observation_id, NEW.id, action)
    FROM vmotter.projects p WHERE p.id=NEW.project_id;
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS observation_instance_event ON vmotter.jobs;
CREATE TRIGGER observation_instance_event AFTER UPDATE OF status, host, deletion_state ON vmotter.jobs
    FOR EACH ROW EXECUTE FUNCTION vmotter.copy_observation_instance_event();
-- vmotter-query: postgresql/062_monitor_accounts.sql
CREATE TABLE IF NOT EXISTS vmotter.users (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    username text NOT NULL UNIQUE CHECK (length(username) BETWEEN 1 AND 100),
    password_hash text,
    installation_role text CHECK (installation_role IN ('admin','viewer')),
    legacy_project text UNIQUE REFERENCES vmotter.projects(id) ON DELETE CASCADE,
    enabled boolean NOT NULL DEFAULT true,
    version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
    CHECK ((password_hash IS NULL) = (legacy_project IS NOT NULL)),
    CHECK (legacy_project IS NULL OR installation_role IS NULL)
);

CREATE TABLE IF NOT EXISTS vmotter.project_members (
    project_id text NOT NULL REFERENCES vmotter.projects(id) ON DELETE CASCADE,
    user_id uuid NOT NULL REFERENCES vmotter.users(id) ON DELETE CASCADE,
    role text NOT NULL CHECK (role IN ('operator','viewer')),
    PRIMARY KEY (project_id,user_id)
);

CREATE TABLE IF NOT EXISTS vmotter.user_sessions (
    token_hash bytea PRIMARY KEY CHECK (octet_length(token_hash)=32),
    user_id uuid NOT NULL REFERENCES vmotter.users(id) ON DELETE CASCADE,
    project_id text,
    expires_at timestamptz NOT NULL,
    FOREIGN KEY (project_id,user_id) REFERENCES vmotter.project_members(project_id,user_id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS user_sessions_user_expiry ON vmotter.user_sessions(user_id,expires_at DESC);

INSERT INTO vmotter.users(username,legacy_project)
SELECT username,project_id FROM vmotter.project_accounts
ON CONFLICT (legacy_project) DO NOTHING;

INSERT INTO vmotter.project_members(project_id,user_id,role)
SELECT legacy_project,id,'operator' FROM vmotter.users WHERE legacy_project IS NOT NULL
ON CONFLICT DO NOTHING;

CREATE OR REPLACE FUNCTION vmotter.sync_legacy_observation_account()
RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE account_id uuid;
BEGIN
    IF TG_OP='DELETE' THEN
        DELETE FROM vmotter.users WHERE legacy_project=OLD.project_id;
        RETURN NULL;
    END IF;
    INSERT INTO vmotter.users(username,legacy_project)
    VALUES(NEW.username,NEW.project_id)
    ON CONFLICT (legacy_project) DO UPDATE SET username=EXCLUDED.username, version=vmotter.users.version+1
    RETURNING id INTO account_id;
    INSERT INTO vmotter.project_members(project_id,user_id,role)
    VALUES(NEW.project_id,account_id,'operator') ON CONFLICT DO NOTHING;
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS sync_legacy_observation_account ON vmotter.project_accounts;
CREATE TRIGGER sync_legacy_observation_account AFTER INSERT OR UPDATE OR DELETE ON vmotter.project_accounts
    FOR EACH ROW EXECUTE FUNCTION vmotter.sync_legacy_observation_account();
-- vmotter-query: postgresql/063_observation_logs.sql
ALTER TABLE vmotter.observation_instance_policy
    ADD COLUMN IF NOT EXISTS store_serial boolean NOT NULL DEFAULT false;

DROP TRIGGER IF EXISTS observation_log_policy_changed ON vmotter.observation_instance_policy;
CREATE TRIGGER observation_log_policy_changed
    AFTER UPDATE OF store_serial ON vmotter.observation_instance_policy
    FOR EACH ROW WHEN (OLD.store_serial IS DISTINCT FROM NEW.store_serial)
    EXECUTE FUNCTION vmotter.close_observation_placement('job_id');

ALTER TABLE vmotter.observation_placements
    ADD COLUMN IF NOT EXISTS store_metrics boolean NOT NULL DEFAULT true;

ALTER TABLE vmotter.observation_instance_policy
    ADD COLUMN IF NOT EXISTS store_raw_serial boolean NOT NULL DEFAULT false;

ALTER TABLE vmotter.observation_instance_policy
    DROP CONSTRAINT IF EXISTS raw_requires_serial;
ALTER TABLE vmotter.observation_instance_policy
    ADD CONSTRAINT raw_requires_serial CHECK (NOT store_raw_serial OR store_serial);

DROP TRIGGER IF EXISTS observation_raw_log_policy_changed ON vmotter.observation_instance_policy;
CREATE TRIGGER observation_raw_log_policy_changed
    AFTER UPDATE OF store_raw_serial ON vmotter.observation_instance_policy
    FOR EACH ROW WHEN (OLD.store_raw_serial IS DISTINCT FROM NEW.store_raw_serial)
    EXECUTE FUNCTION vmotter.close_observation_placement('job_id');

CREATE TABLE IF NOT EXISTS vmotter.observation_audit_access (
    request_id uuid PRIMARY KEY,
    actor_id uuid NOT NULL,
    session_id uuid NOT NULL,
    project_id uuid NOT NULL,
    resource_id uuid NOT NULL,
    approval jsonb NOT NULL
);
-- vmotter-query: postgresql/064_observation_balancer_modes.sql
CREATE TABLE IF NOT EXISTS vmotter.observation_balancer_policy (
    balancer_id uuid PRIMARY KEY REFERENCES vmotter.load_balancer_identities(id) ON DELETE CASCADE,
    mode text NOT NULL CHECK (mode IN ('disabled','legacy','shadow','monitor'))
);

-- The legacy Edge archive retains its own compatibility window. Only explicit
-- shadow and Monitor policies publish to the new observation journal.
CREATE OR REPLACE FUNCTION vmotter.copy_observation_traffic()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM vmotter.append_observation_journal(
        'traffic', p.observation_id, NEW.load_balancer_id, 'closed_minute',
        NEW.window_start*1000, jsonb_build_object(
            'requests', NEW.counters->>'requests',
            'errors_5xx', NEW.counters->>'errors_5xx',
            'received_bytes', NEW.counters->>'received_bytes',
            'sent_bytes', NEW.counters->>'sent_bytes'))
    FROM vmotter.projects p JOIN vmotter.observation_balancer_policy b
         ON b.balancer_id=NEW.load_balancer_id AND b.mode IN ('shadow','monitor')
    WHERE p.id=NEW.project_id;
    RETURN NULL;
END;
$$;
-- vmotter-query: postgresql/065_observation_transition_history.sql
ALTER TABLE vmotter.observation_instance_policy
    ADD COLUMN IF NOT EXISTS legacy_history_allowed boolean NOT NULL DEFAULT false;

CREATE TABLE IF NOT EXISTS vmotter.observation_history_routes (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    job_id uuid NOT NULL,
    resource_id uuid NOT NULL,
    project_id uuid NOT NULL,
    legacy_project text NOT NULL,
    legacy boolean NOT NULL,
    from_ms bigint NOT NULL,
    until_ms bigint,
    CHECK (until_ms >= from_ms)
);

CREATE UNIQUE INDEX IF NOT EXISTS observation_active_history_route
    ON vmotter.observation_history_routes (job_id) WHERE until_ms IS NULL;

CREATE INDEX IF NOT EXISTS observation_history_route_lookup
    ON vmotter.observation_history_routes (job_id,project_id,from_ms);

CREATE OR REPLACE FUNCTION vmotter.close_observation_history_route()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE vmotter.observation_history_routes
    SET until_ms=greatest(from_ms,floor(extract(epoch FROM clock_timestamp())*1000)::bigint)
    WHERE until_ms IS NULL AND job_id=(to_jsonb(OLD)->>TG_ARGV[0])::uuid;
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS observation_history_owner_changed ON vmotter.jobs;
CREATE TRIGGER observation_history_owner_changed
    AFTER UPDATE OF project_id, result, deletion_state, status ON vmotter.jobs
    FOR EACH ROW WHEN (OLD.project_id IS DISTINCT FROM NEW.project_id
        OR OLD.result->>'id' IS DISTINCT FROM NEW.result->>'id'
        OR OLD.deletion_state IS DISTINCT FROM NEW.deletion_state
        OR OLD.status IS DISTINCT FROM NEW.status)
    EXECUTE FUNCTION vmotter.close_observation_history_route('id');

DROP TRIGGER IF EXISTS observation_history_policy_deleted ON vmotter.observation_instance_policy;
CREATE TRIGGER observation_history_policy_deleted AFTER DELETE ON vmotter.observation_instance_policy
    FOR EACH ROW EXECUTE FUNCTION vmotter.close_observation_history_route('job_id');

CREATE OR REPLACE FUNCTION vmotter.update_observation_history_route()
RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE route vmotter.observation_history_routes%ROWTYPE;
DECLARE begin_at bigint;
DECLARE use_legacy boolean;
DECLARE vm uuid;
DECLARE project uuid;
DECLARE slug text;
BEGIN
    IF coalesce(NEW.history_mode,'legacy')='monitor' THEN
        use_legacy := false;
    ELSIF coalesce(NEW.history_mode,'legacy') IN ('legacy','shadow') AND NEW.legacy_history_allowed THEN
        use_legacy := true;
    END IF;

    SELECT
        CASE WHEN j.result->>'id' ~* '^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$'
             THEN (j.result->>'id')::uuid END,
        p.observation_id,p.id INTO vm,project,slug
    FROM vmotter.jobs j JOIN vmotter.projects p ON p.id=j.project_id
    WHERE j.id=NEW.job_id AND j.status='succeeded' AND j.deletion_state IS NULL AND j.monitoring_slot IS NULL;

    SELECT * INTO route FROM vmotter.observation_history_routes
    WHERE job_id=NEW.job_id AND until_ms IS NULL FOR UPDATE;
    IF FOUND AND route.legacy=use_legacy AND route.resource_id=vm AND route.project_id=project THEN
        RETURN NULL;
    END IF;
    begin_at := floor(extract(epoch FROM clock_timestamp())*1000)::bigint;
    IF route.id IS NOT NULL THEN
        begin_at := greatest(begin_at,route.from_ms);
        UPDATE vmotter.observation_history_routes SET until_ms=begin_at WHERE id=route.id;
    END IF;
    IF use_legacy IS NOT NULL AND vm IS NOT NULL AND project IS NOT NULL THEN
        INSERT INTO vmotter.observation_history_routes(job_id,resource_id,project_id,legacy_project,legacy,from_ms)
        VALUES(NEW.job_id,vm,project,slug,use_legacy,begin_at);
    END IF;
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS observation_history_route ON vmotter.observation_instance_policy;
CREATE TRIGGER observation_history_route AFTER INSERT OR UPDATE OF history_mode, legacy_history_allowed
    ON vmotter.observation_instance_policy FOR EACH ROW
    EXECUTE FUNCTION vmotter.update_observation_history_route();

ALTER TABLE vmotter.observation_history_routes
    ADD COLUMN IF NOT EXISTS revoked boolean NOT NULL DEFAULT false;

CREATE OR REPLACE FUNCTION vmotter.revoke_observation_history_routes()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE vmotter.observation_history_routes
    SET revoked=true,until_ms=coalesce(until_ms,greatest(from_ms,floor(extract(epoch FROM clock_timestamp())*1000)::bigint))
    WHERE job_id=OLD.job_id AND NOT revoked;
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS observation_history_storage_revoked ON vmotter.observation_instance_policy;
CREATE TRIGGER observation_history_storage_revoked AFTER UPDATE OF store_metrics ON vmotter.observation_instance_policy
    FOR EACH ROW WHEN (OLD.store_metrics AND NOT NEW.store_metrics)
    EXECUTE FUNCTION vmotter.revoke_observation_history_routes();
-- vmotter-query: postgresql/066_observation_service_roles.sql
ALTER TABLE vmotter.observation_registration
    DROP CONSTRAINT IF EXISTS observation_registration_role_check;

ALTER TABLE vmotter.observation_registration
    ADD CONSTRAINT observation_registration_role_check
        CHECK (role IN ('node','monitor','master','edge'));
-- vmotter-query: postgresql/067_observation_direct_traffic.sql
ALTER TABLE vmotter.observation_balancer_policy
    ADD COLUMN IF NOT EXISTS direct_edge boolean NOT NULL DEFAULT false,
    ADD COLUMN IF NOT EXISTS direct_since_ms bigint;

CREATE OR REPLACE FUNCTION vmotter.copy_observation_traffic()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM vmotter.append_observation_journal(
        'traffic', p.observation_id, NEW.load_balancer_id, 'closed_minute',
        NEW.window_start*1000, jsonb_build_object(
            'requests', NEW.counters->>'requests',
            'errors_5xx', NEW.counters->>'errors_5xx',
            'received_bytes', NEW.counters->>'received_bytes',
            'sent_bytes', NEW.counters->>'sent_bytes'))
    FROM vmotter.projects p JOIN vmotter.observation_balancer_policy b
         ON b.balancer_id=NEW.load_balancer_id AND b.mode IN ('shadow','monitor') AND NOT b.direct_edge
    WHERE p.id=NEW.project_id;
    RETURN NULL;
END;
$$;
-- vmotter-query: postgresql/068_observation_audit_fields.sql
CREATE OR REPLACE FUNCTION vmotter.audit_observation_modes()
RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE old_policy jsonb;
BEGIN
    IF TG_OP = 'UPDATE' THEN
        old_policy := jsonb_build_object(
            'metrics', OLD.metrics_mode, 'history', OLD.history_mode, 'store_metrics', OLD.store_metrics,
            'serial_logs', OLD.store_serial, 'raw_serial_logs', OLD.store_raw_serial
        );
    END IF;
    IF TG_OP = 'INSERT' OR ROW(OLD.store_metrics,OLD.metrics_mode,OLD.history_mode,OLD.store_serial,OLD.store_raw_serial)
                            IS DISTINCT FROM ROW(NEW.store_metrics,NEW.metrics_mode,NEW.history_mode,NEW.store_serial,NEW.store_raw_serial) THEN
        PERFORM vmotter.append_observation_journal('audit', p.observation_id, NEW.job_id,
            'instance_observation_policy_changed', NULL,
            jsonb_build_object('actor_id',nullif(current_setting('vmotter.observation_actor',true),''),
                'before',old_policy,'after',jsonb_build_object(
                    'metrics',NEW.metrics_mode,'history',NEW.history_mode,'store_metrics',NEW.store_metrics,
                    'serial_logs',NEW.store_serial,'raw_serial_logs',NEW.store_raw_serial)))
        FROM vmotter.jobs j JOIN vmotter.projects p ON p.id=j.project_id WHERE j.id=NEW.job_id;
    END IF;
    RETURN NULL;
END;
$$;
-- vmotter-query: postgresql/069_observation_traffic_routes.sql
CREATE TABLE IF NOT EXISTS vmotter.observation_direct_traffic_routes (
    balancer_id uuid NOT NULL REFERENCES vmotter.observation_balancer_policy(balancer_id) ON DELETE CASCADE,
    from_minute_ms bigint NOT NULL CHECK (from_minute_ms >= 0 AND from_minute_ms % 60000 = 0),
    until_minute_ms bigint CHECK (until_minute_ms > from_minute_ms AND until_minute_ms % 60000 = 0),
    PRIMARY KEY (balancer_id, from_minute_ms)
);

CREATE UNIQUE INDEX IF NOT EXISTS observation_direct_traffic_open
    ON vmotter.observation_direct_traffic_routes(balancer_id) WHERE until_minute_ms IS NULL;

INSERT INTO vmotter.observation_direct_traffic_routes(balancer_id, from_minute_ms)
SELECT balancer_id, ((direct_since_ms+59999)/60000)*60000
FROM vmotter.observation_balancer_policy
WHERE direct_edge AND mode IN ('shadow','monitor') AND direct_since_ms IS NOT NULL
ON CONFLICT DO NOTHING;

CREATE OR REPLACE FUNCTION vmotter.record_direct_traffic_routes()
RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    direct_enabled boolean := NEW.direct_edge AND NEW.mode IN ('shadow','monitor');
    boundary bigint;
BEGIN
    IF TG_OP = 'UPDATE' AND direct_enabled = (OLD.direct_edge AND OLD.mode IN ('shadow','monitor'))
        AND (NOT direct_enabled OR NEW.direct_since_ms IS NOT DISTINCT FROM OLD.direct_since_ms) THEN
        RETURN NULL;
    END IF;
    boundary := ((coalesce(
        CASE WHEN direct_enabled THEN NEW.direct_since_ms END,
        floor(extract(epoch FROM clock_timestamp())*1000)::bigint
    )+59999)/60000)*60000;
    DELETE FROM vmotter.observation_direct_traffic_routes
        WHERE balancer_id=NEW.balancer_id AND until_minute_ms IS NULL AND from_minute_ms>=boundary;
    UPDATE vmotter.observation_direct_traffic_routes SET until_minute_ms=boundary
        WHERE balancer_id=NEW.balancer_id AND until_minute_ms IS NULL;
    IF direct_enabled THEN
        INSERT INTO vmotter.observation_direct_traffic_routes (balancer_id,from_minute_ms)
        VALUES (NEW.balancer_id,boundary)
        ON CONFLICT (balancer_id,from_minute_ms) DO UPDATE SET until_minute_ms=NULL;
    END IF;
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS record_direct_traffic_routes ON vmotter.observation_balancer_policy;
CREATE TRIGGER record_direct_traffic_routes AFTER INSERT OR UPDATE ON vmotter.observation_balancer_policy
    FOR EACH ROW EXECUTE FUNCTION vmotter.record_direct_traffic_routes();

CREATE OR REPLACE FUNCTION vmotter.copy_observation_traffic()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM vmotter.append_observation_journal(
        'traffic', p.observation_id, NEW.load_balancer_id, 'closed_minute',
        NEW.window_start*1000, jsonb_build_object(
            'requests', NEW.counters->>'requests',
            'errors_5xx', NEW.counters->>'errors_5xx',
            'received_bytes', NEW.counters->>'received_bytes',
            'sent_bytes', NEW.counters->>'sent_bytes'))
    FROM vmotter.projects p JOIN vmotter.observation_balancer_policy b
         ON b.balancer_id=NEW.load_balancer_id AND b.mode IN ('shadow','monitor')
    WHERE p.id=NEW.project_id AND NOT EXISTS (
        SELECT 1 FROM vmotter.observation_direct_traffic_routes r
        WHERE r.balancer_id=b.balancer_id AND r.from_minute_ms<=NEW.window_start*1000
          AND (r.until_minute_ms IS NULL OR NEW.window_start*1000<r.until_minute_ms)
    );
    RETURN NULL;
END;
$$;
-- vmotter-query: postgresql/070_initial_guest_login.sql
ALTER TABLE vmotter.jobs ADD COLUMN IF NOT EXISTS initial_guest_login jsonb;
-- vmotter-query: postgresql/071_instance_worker_name.sql
ALTER TABLE vmotter.jobs ADD COLUMN IF NOT EXISTS worker_name text;
-- vmotter-query: postgresql/072_observation_fleet_events.sql
CREATE OR REPLACE FUNCTION vmotter.observation_fleet_event_data(e vmotter.fleet_host_events)
RETURNS jsonb LANGUAGE sql STABLE AS $$
    SELECT jsonb_build_object(
        'id',e.id,'host_id',e.host_id,'actor',e.actor,'source',e.source,'action',e.action,
        'recorded_at',e.recorded_at,'worker_name',h.worker_name,'result','applied',
        'details',CASE WHEN octet_length(e.details::text)<=16384 THEN e.details ELSE '{}'::jsonb END,
        'region_id',coalesce(e.details #>> '{location,region_id}',r.id::text),
        'region',coalesce(e.details #>> '{location,region}',r.name),
        'zone',coalesce(e.details #>> '{location,zone}',z.name),
        'site',coalesce(e.details #>> '{location,site}',s.name))
    FROM vmotter.fleet_hosts h
    LEFT JOIN vmotter.fleet_sites s ON NOT (e.details ? 'location') AND s.id::text=e.details->>'site_id'
    LEFT JOIN vmotter.network_zones z ON z.id=s.zone_id
    LEFT JOIN vmotter.network_regions r ON r.id=z.region_id
    WHERE h.id=e.host_id
$$;

CREATE OR REPLACE FUNCTION vmotter.copy_observation_fleet_event()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM vmotter.append_observation_journal('audit',NULL,NEW.host_id,'fleet_host_event',
        floor(extract(epoch FROM NEW.recorded_at)*1000)::bigint,vmotter.observation_fleet_event_data(NEW));
    RETURN NULL;
END;
$$;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_trigger
        WHERE tgrelid='vmotter.fleet_host_events'::regclass AND tgname='observation_fleet_event'
    ) THEN
        CREATE TRIGGER observation_fleet_event AFTER INSERT ON vmotter.fleet_host_events
            FOR EACH ROW EXECUTE FUNCTION vmotter.copy_observation_fleet_event();
        PERFORM pg_advisory_xact_lock(197011, 6);
        INSERT INTO vmotter.observation_journal(kind,project_id,resource_id,action,occurred_at_ms,data)
        SELECT 'audit',NULL,e.host_id,'fleet_host_event',floor(extract(epoch FROM e.recorded_at)*1000)::bigint,
               vmotter.observation_fleet_event_data(e)
        FROM vmotter.fleet_host_events e
        WHERE e.recorded_at >= clock_timestamp() - interval '365 days'
        ORDER BY e.id;
    END IF;
END
$$;
-- vmotter-query: postgresql/073_installation_metric_journal.sql
ALTER TABLE vmotter.observation_journal
    DROP CONSTRAINT IF EXISTS observation_journal_kind_check,
    DROP CONSTRAINT IF EXISTS observation_journal_kind_fields,
    DROP CONSTRAINT IF EXISTS observation_journal_check,
    DROP CONSTRAINT IF EXISTS observation_journal_check1,
    DROP CONSTRAINT IF EXISTS observation_journal_project_check;

ALTER TABLE vmotter.observation_journal
    ADD CONSTRAINT observation_journal_kind_fields CHECK (
        (kind='traffic' AND data IS NOT NULL AND project_id IS NOT NULL)
        OR (kind='event' AND data IS NULL AND project_id IS NOT NULL)
        OR (kind='installation_metric' AND data IS NOT NULL AND project_id IS NULL)
        OR kind='audit'
    );
-- vmotter-query: postgresql/074_vks_cluster_ledger.sql
CREATE UNIQUE INDEX IF NOT EXISTS vks_vpc_project_region
    ON vmotter.vpcs(id, project_id, region_id);

CREATE TABLE IF NOT EXISTS vmotter.vks_clusters (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    kind text NOT NULL CHECK (kind IN ('shared_legacy', 'managed', 'observe_only')),
    name text NOT NULL CHECK (btrim(name) <> ''),
    project_id text REFERENCES vmotter.projects(id),
    owner_user_id uuid REFERENCES vmotter.users(id),
    region_id uuid REFERENCES vmotter.network_regions(id),
    vpc_id uuid,
    kubernetes_version text,
    desired_state text NOT NULL CHECK (desired_state IN ('present', 'absent')),
    observed_state text NOT NULL DEFAULT 'unknown'
        CHECK (observed_state IN ('unknown', 'provisioning', 'ready', 'degraded', 'retiring', 'absent')),
    generation bigint NOT NULL DEFAULT 1 CHECK (generation > 0),
    created_at timestamptz NOT NULL DEFAULT now(),
    observed_at timestamptz,
    FOREIGN KEY (vpc_id, project_id, region_id) REFERENCES vmotter.vpcs(id, project_id, region_id)
        MATCH FULL,
    UNIQUE (id, project_id),
    CHECK (CASE WHEN kind = 'managed'
        THEN project_id IS NOT NULL AND owner_user_id IS NOT NULL
            AND region_id IS NOT NULL AND vpc_id IS NOT NULL AND kubernetes_version IS NOT NULL
        ELSE project_id IS NULL AND owner_user_id IS NULL AND region_id IS NULL AND vpc_id IS NULL
        END),
    CHECK ((kind = 'shared_legacy') = (id = 'a32f1272-ad57-4d88-8485-1577b774261c'::uuid))
);

INSERT INTO vmotter.vks_clusters(id, kind, name, desired_state)
VALUES ('a32f1272-ad57-4d88-8485-1577b774261c', 'shared_legacy', 'default', 'present')
ON CONFLICT (id) DO NOTHING;

CREATE OR REPLACE FUNCTION vmotter.preserve_vks_cluster_identity()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.id IS DISTINCT FROM OLD.id OR NEW.kind IS DISTINCT FROM OLD.kind THEN
        RAISE EXCEPTION 'VKS cluster identity and kind are immutable' USING ERRCODE = '23514';
    END IF;
    RETURN NEW;
END;
$$;

DROP TRIGGER IF EXISTS preserve_vks_cluster_identity ON vmotter.vks_clusters;
CREATE TRIGGER preserve_vks_cluster_identity
    BEFORE UPDATE OF id, kind ON vmotter.vks_clusters
    FOR EACH ROW EXECUTE FUNCTION vmotter.preserve_vks_cluster_identity();

CREATE TABLE IF NOT EXISTS vmotter.vks_cluster_operations (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    cluster_id uuid NOT NULL,
    project_id text NOT NULL,
    actor_user_id uuid NOT NULL REFERENCES vmotter.users(id),
    idempotency_key text NOT NULL CHECK (length(idempotency_key) BETWEEN 1 AND 128),
    request_hash bytea NOT NULL CHECK (octet_length(request_hash) = 32),
    generation bigint NOT NULL CHECK (generation > 0),
    kind text NOT NULL CHECK (kind IN ('create', 'update', 'delete', 'recover')),
    state text NOT NULL DEFAULT 'queued' CHECK (state IN ('queued', 'running', 'failed', 'succeeded')),
    created_at timestamptz NOT NULL DEFAULT now(),
    FOREIGN KEY (cluster_id, project_id) REFERENCES vmotter.vks_clusters(id, project_id),
    UNIQUE (project_id, idempotency_key),
    UNIQUE (cluster_id, generation)
);

ALTER TABLE vmotter.worker_group
    ADD COLUMN IF NOT EXISTS cluster_id uuid REFERENCES vmotter.vks_clusters(id)
        CHECK (cluster_id = 'a32f1272-ad57-4d88-8485-1577b774261c'::uuid);
UPDATE vmotter.worker_group
SET cluster_id = 'a32f1272-ad57-4d88-8485-1577b774261c'
WHERE cluster_id IS NULL;
-- Keep the old SQL safe while the shared controller still scans this table.
ALTER TABLE vmotter.worker_group
    ALTER COLUMN cluster_id SET DEFAULT 'a32f1272-ad57-4d88-8485-1577b774261c',
    ALTER COLUMN cluster_id SET NOT NULL;

ALTER TABLE vmotter.worker_rollouts
    ADD COLUMN IF NOT EXISTS cluster_id uuid REFERENCES vmotter.vks_clusters(id)
        CHECK (cluster_id = 'a32f1272-ad57-4d88-8485-1577b774261c'::uuid);
UPDATE vmotter.worker_rollouts r
SET cluster_id = g.cluster_id
FROM vmotter.worker_group g
WHERE r.group_id = g.id AND r.cluster_id IS NULL;
ALTER TABLE vmotter.worker_rollouts
    ALTER COLUMN cluster_id SET DEFAULT 'a32f1272-ad57-4d88-8485-1577b774261c',
    ALTER COLUMN cluster_id SET NOT NULL;

ALTER TABLE vmotter.jobs
    ADD COLUMN IF NOT EXISTS vks_cluster_id uuid REFERENCES vmotter.vks_clusters(id)
        CHECK (vks_cluster_id = 'a32f1272-ad57-4d88-8485-1577b774261c'::uuid);

-- Old launchers continue to write group and project. A mismatch stays unclassified.
CREATE OR REPLACE FUNCTION vmotter.assign_legacy_vks_job_cluster()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    SELECT g.cluster_id INTO NEW.vks_cluster_id FROM vmotter.worker_group g
    WHERE g.id = NEW.worker_group_id AND g.project_id = NEW.project_id;
    RETURN NEW;
END;
$$;

DROP TRIGGER IF EXISTS assign_legacy_vks_job_cluster ON vmotter.jobs;
CREATE TRIGGER assign_legacy_vks_job_cluster
    BEFORE INSERT OR UPDATE OF worker_group_id, project_id, vks_cluster_id ON vmotter.jobs
    FOR EACH ROW EXECUTE FUNCTION vmotter.assign_legacy_vks_job_cluster();

UPDATE vmotter.jobs j
SET vks_cluster_id = g.cluster_id
FROM vmotter.worker_group g
WHERE j.worker_group_id = g.id AND j.project_id = g.project_id AND j.vks_cluster_id IS NULL;
-- vmotter-query: postgresql/075_vks_quota.sql
-- An empty target is the installation or the default for one scope.
DO $$
BEGIN
    IF to_regclass('vmotter.vks_quota_policies') IS NULL THEN
        CREATE TABLE vmotter.vks_quota_policies (
            scope text NOT NULL CHECK (scope IN ('global','user','project','region','vpc','zone')),
            target text NOT NULL CHECK (scope <> 'global' OR target = ''),
            maximum bigint NOT NULL CHECK (maximum >= 0),
            revision bigint NOT NULL DEFAULT 1 CHECK (revision > 0),
            updated_at timestamptz NOT NULL DEFAULT now(),
            PRIMARY KEY (scope, target)
        );
        INSERT INTO vmotter.vks_quota_policies(scope,target,maximum) VALUES ('global','',2);
    END IF;
END;
$$;

CREATE TABLE IF NOT EXISTS vmotter.vks_cluster_placements (
    cluster_id uuid NOT NULL REFERENCES vmotter.vks_clusters(id),
    zone_id uuid NOT NULL REFERENCES vmotter.network_zones(id),
    PRIMARY KEY (cluster_id, zone_id)
);

CREATE TABLE IF NOT EXISTS vmotter.vks_quota_claims (
    cluster_id uuid NOT NULL REFERENCES vmotter.vks_clusters(id),
    scope text NOT NULL CHECK (scope IN ('global','user','project','region','vpc','zone')),
    target text NOT NULL CHECK ((scope = 'global') = (target = '')),
    state text NOT NULL DEFAULT 'reserved' CHECK (state IN ('reserved','in_use','reclaiming')),
    PRIMARY KEY (cluster_id, scope, target)
);
CREATE INDEX IF NOT EXISTS vks_quota_usage ON vmotter.vks_quota_claims(scope,target,state);

CREATE TABLE IF NOT EXISTS vmotter.vks_quota_changes (
    revision bigint PRIMARY KEY,
    scope text NOT NULL,
    target text NOT NULL,
    old_maximum bigint,
    new_maximum bigint,
    actor_id uuid NOT NULL,
    reason text NOT NULL CHECK (length(btrim(reason)) BETWEEN 1 AND 512),
    changed_at timestamptz NOT NULL DEFAULT now()
);

-- Call inside the same transaction as placement, real resource reservations and job creation.
-- A later allocator supplies those steps. This function never dispatches work.
CREATE OR REPLACE FUNCTION vmotter.reserve_vks_quota(cluster uuid, zones uuid[])
RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    entry vmotter.vks_clusters%ROWTYPE;
    exceeded record;
BEGIN
    IF current_setting('transaction_isolation') <> 'read committed' THEN
        RAISE EXCEPTION 'VKS reservations require read committed isolation' USING ERRCODE = '25000';
    END IF;
    PERFORM 1 FROM vmotter.vks_quota_policies WHERE scope='global' AND target='' FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'VKS installation quota is missing' USING ERRCODE = '55000';
    END IF;

    SELECT * INTO entry FROM vmotter.vks_clusters
    WHERE id=cluster AND kind='managed' AND desired_state='present'
      AND observed_state IN ('unknown','provisioning','ready','degraded') FOR UPDATE;
    IF NOT FOUND OR coalesce(cardinality(zones),0)=0 OR EXISTS (
        SELECT 1 FROM unnest(zones) AS z(id)
        WHERE NOT EXISTS (SELECT 1 FROM vmotter.subnets s
            WHERE s.zone_id=z.id AND s.vpc_id=entry.vpc_id AND s.region_id=entry.region_id)
    ) THEN
        RAISE EXCEPTION 'Invalid VKS cluster or zone placement' USING ERRCODE = '22023';
    END IF;

    -- New claims participate together. An exception rolls back all of them.
    WITH requested(scope,target) AS (
        VALUES ('global',''), ('project',entry.project_id), ('user',entry.owner_user_id::text),
               ('region',entry.region_id::text), ('vpc',entry.vpc_id::text)
        UNION ALL
        SELECT DISTINCT 'zone', id::text FROM unnest(zones) AS z(id)
    ), added AS (
        INSERT INTO vmotter.vks_quota_claims(cluster_id,scope,target)
        SELECT cluster,r.scope,r.target FROM requested r
        ON CONFLICT (cluster_id,scope,target) DO NOTHING
        RETURNING scope,target
    )
    SELECT a.scope,a.target INTO exceeded FROM added a
    LEFT JOIN vmotter.vks_quota_policies exact ON exact.scope=a.scope AND exact.target=a.target
    LEFT JOIN vmotter.vks_quota_policies defaults ON defaults.scope=a.scope AND defaults.target=''
    WHERE (SELECT count(*) FROM vmotter.vks_quota_claims c WHERE c.scope=a.scope AND c.target=a.target)
          >= coalesce(exact.maximum,defaults.maximum)
    ORDER BY a.scope,a.target LIMIT 1;

    IF FOUND THEN
        RAISE EXCEPTION 'VKS cluster quota exceeded for %', exceeded.scope USING ERRCODE = 'P7401', DETAIL = exceeded.scope;
    END IF;

    INSERT INTO vmotter.vks_cluster_placements(cluster_id,zone_id)
    SELECT cluster,id FROM unnest(zones) AS z(id) ON CONFLICT DO NOTHING;
END;
$$;
-- vmotter-query: postgresql/076_vks_control_plane_supply.sql
CREATE TABLE IF NOT EXISTS vmotter.vks_control_plane_hosts (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    machine_id uuid NOT NULL UNIQUE,
    management_address inet NOT NULL UNIQUE CHECK (
        family(management_address)=4 AND masklen(management_address)=32 AND
        (management_address <<= '10.0.0.0/8'::inet OR
         management_address <<= '172.16.0.0/12'::inet OR
         management_address <<= '192.168.0.0/16'::inet)
    ),
    host_key_fingerprint text NOT NULL CHECK (host_key_fingerprint ~ '^SHA256:[A-Za-z0-9+/]{43}$'),
    region_id uuid NOT NULL REFERENCES vmotter.network_regions(id),
    zone_id uuid NOT NULL,
    kubernetes_version text NOT NULL CHECK (kubernetes_version ~ '^[0-9]+\.[0-9]+\.[0-9]+$'),
    state text NOT NULL DEFAULT 'registered' CHECK (state IN ('registered','eligible','quarantined')),
    revision bigint NOT NULL DEFAULT 1 CHECK (revision > 0),
    registered_by uuid NOT NULL,
    registered_at timestamptz NOT NULL DEFAULT now(),
    verified_by uuid,
    verified_at timestamptz,
    verification_reference text CHECK (length(btrim(verification_reference)) BETWEEN 1 AND 512),
    FOREIGN KEY (zone_id,region_id) REFERENCES vmotter.network_zones(id,region_id),
    CHECK (state <> 'eligible' OR
        (verified_by IS NOT NULL AND verified_at IS NOT NULL AND verification_reference IS NOT NULL))
);

CREATE TABLE IF NOT EXISTS vmotter.vks_control_plane_host_events (
    host_id uuid NOT NULL REFERENCES vmotter.vks_control_plane_hosts(id),
    revision bigint NOT NULL,
    state text NOT NULL CHECK (state IN ('registered','eligible','quarantined')),
    actor_id uuid NOT NULL,
    reference text,
    occurred_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (host_id,revision)
);

CREATE TABLE IF NOT EXISTS vmotter.vks_control_plane_reservations (
    cluster_id uuid PRIMARY KEY REFERENCES vmotter.vks_clusters(id),
    host_id uuid NOT NULL UNIQUE REFERENCES vmotter.vks_control_plane_hosts(id),
    reserved_at timestamptz NOT NULL DEFAULT now()
);

-- Admission for a managed control plane with zero workers. Operator verification
-- is persisted separately. This transaction never makes an infrastructure call.
CREATE OR REPLACE FUNCTION vmotter.admit_vks_cluster(
    actor uuid, project text, request_key text, cluster_name text,
    region uuid, vpc uuid, version text, fixed_zone uuid
) RETURNS TABLE (cluster_id uuid, operation_id uuid)
LANGUAGE plpgsql AS $$
DECLARE
    candidate record;
    previous record;
    digest bytea;
    selected_cluster uuid;
    selected_operation uuid;
    rejected_scope text;
BEGIN
    IF current_setting('transaction_isolation') <> 'read committed' THEN
        RAISE EXCEPTION 'VKS admission requires read committed isolation' USING ERRCODE = '25000';
    END IF;
    IF actor IS NULL OR project IS NULL OR request_key IS NULL OR cluster_name IS NULL
        OR region IS NULL OR vpc IS NULL OR version IS NULL
        OR length(request_key) NOT BETWEEN 1 AND 128 OR length(btrim(cluster_name)) NOT BETWEEN 1 AND 63
        OR version !~ '^[0-9]+\.[0-9]+\.[0-9]+$' THEN
        RAISE EXCEPTION 'Invalid VKS create request' USING ERRCODE = '22023';
    END IF;

    PERFORM 1 FROM vmotter.vks_quota_policies p WHERE p.scope='global' AND p.target='' FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'VKS installation quota is missing' USING ERRCODE = '55000';
    END IF;
    PERFORM 1 FROM vmotter.users u JOIN vmotter.project_members m ON m.user_id=u.id
    WHERE u.id=actor AND u.enabled AND m.project_id=project AND m.role='operator' FOR SHARE OF u,m;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'VKS requires an active project operator' USING ERRCODE = '42501';
    END IF;

    digest := sha256(convert_to(jsonb_build_object(
        'name',btrim(cluster_name),'region',region,'vpc',vpc,'version',version,'zone',fixed_zone
    )::text,'UTF8'));
    SELECT op.id,op.cluster_id,op.kind,op.request_hash,c.owner_user_id INTO previous
    FROM vmotter.vks_cluster_operations op JOIN vmotter.vks_clusters c ON c.id=op.cluster_id
    WHERE op.project_id=project AND op.idempotency_key=request_key;
    IF FOUND THEN
        IF previous.kind <> 'create' OR previous.owner_user_id <> actor OR previous.request_hash <> digest THEN
            RAISE EXCEPTION 'VKS idempotency key already used' USING ERRCODE = 'P7402';
        END IF;
        RETURN QUERY SELECT previous.cluster_id,previous.id;
        RETURN;
    END IF;

    PERFORM 1 FROM vmotter.vpcs v WHERE v.id=vpc AND v.project_id=project AND v.region_id=region FOR KEY SHARE;
    IF NOT FOUND OR (fixed_zone IS NOT NULL AND NOT EXISTS (
        SELECT 1 FROM vmotter.subnets s WHERE s.vpc_id=vpc AND s.region_id=region AND s.zone_id=fixed_zone
    )) THEN
        RAISE EXCEPTION 'Invalid VKS network placement' USING ERRCODE = '22023';
    END IF;

    FOR candidate IN
        SELECT h.id,h.zone_id FROM vmotter.vks_control_plane_hosts h
        WHERE h.region_id=region AND (fixed_zone IS NULL OR h.zone_id=fixed_zone)
          AND h.kubernetes_version=version AND h.state='eligible'
          AND h.verified_at > now()-interval '24 hours'
          AND EXISTS (SELECT 1 FROM vmotter.subnets s
              WHERE s.vpc_id=vpc AND s.region_id=region AND s.zone_id=h.zone_id)
          AND NOT EXISTS (SELECT 1 FROM vmotter.vks_control_plane_reservations r WHERE r.host_id=h.id)
        ORDER BY h.zone_id,h.id FOR UPDATE OF h
    LOOP
        BEGIN
            INSERT INTO vmotter.vks_clusters(kind,name,project_id,owner_user_id,region_id,vpc_id,kubernetes_version,desired_state)
            VALUES ('managed',btrim(cluster_name),project,actor,region,vpc,version,'present')
            RETURNING id INTO selected_cluster;
            PERFORM vmotter.reserve_vks_quota(selected_cluster,ARRAY[candidate.zone_id]);
            INSERT INTO vmotter.vks_control_plane_reservations(cluster_id,host_id)
            VALUES (selected_cluster,candidate.id);
            INSERT INTO vmotter.vks_cluster_operations(cluster_id,project_id,actor_user_id,idempotency_key,request_hash,generation,kind)
            VALUES (selected_cluster,project,actor,request_key,digest,1,'create') RETURNING id INTO selected_operation;
            RETURN QUERY SELECT selected_cluster,selected_operation;
            RETURN;
        EXCEPTION WHEN SQLSTATE 'P7401' THEN
            GET STACKED DIAGNOSTICS rejected_scope = PG_EXCEPTION_DETAIL;
            -- The failed candidate's cluster and claims were rolled back with the subtransaction.
            IF rejected_scope IS DISTINCT FROM 'zone' THEN
                RAISE;
            END IF;
        END;
    END LOOP;
    IF rejected_scope IS NOT NULL THEN
        RAISE EXCEPTION 'VKS cluster quota exceeded for zone' USING ERRCODE = 'P7401', DETAIL = 'zone';
    END IF;
    IF EXISTS (
        SELECT 1 FROM vmotter.vks_control_plane_hosts h
        WHERE h.region_id=region AND (fixed_zone IS NULL OR h.zone_id=fixed_zone)
          AND h.kubernetes_version=version AND h.state IN ('registered','eligible')
          AND (h.verified_at IS NULL OR h.verified_at <= now()-interval '24 hours')
          AND EXISTS (SELECT 1 FROM vmotter.subnets s
              WHERE s.vpc_id=vpc AND s.region_id=region AND s.zone_id=h.zone_id)
          AND NOT EXISTS (SELECT 1 FROM vmotter.vks_control_plane_reservations r WHERE r.host_id=h.id)
    ) THEN
        RAISE EXCEPTION 'VKS control plane host evidence is unavailable' USING ERRCODE = '55000';
    END IF;
    RAISE EXCEPTION 'No eligible VKS control plane host available' USING ERRCODE = 'P7403';
END;
$$;
-- vmotter-query: postgresql/077_vks_operation_execution.sql
ALTER TABLE vmotter.vks_cluster_operations
    ADD COLUMN IF NOT EXISTS phase text NOT NULL DEFAULT 'preflight'
        CHECK (phase IN ('preflight','bootstrap','verify','complete')),
    ADD COLUMN IF NOT EXISTS lease_token uuid,
    ADD COLUMN IF NOT EXISTS lease_until timestamptz,
    ADD COLUMN IF NOT EXISTS retry_after timestamptz NOT NULL DEFAULT now(),
    ADD COLUMN IF NOT EXISTS attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    ADD COLUMN IF NOT EXISTS execution_host_revision bigint,
    ADD COLUMN IF NOT EXISTS failure_code text,
    ADD COLUMN IF NOT EXISTS updated_at timestamptz NOT NULL DEFAULT now();

ALTER TABLE vmotter.vks_clusters
    ADD COLUMN IF NOT EXISTS control_plane_ca_fingerprint text
        CHECK (control_plane_ca_fingerprint ~ '^SHA256:[A-Za-z0-9+/]{43}$');

CREATE INDEX IF NOT EXISTS vks_cluster_operations_pending
    ON vmotter.vks_cluster_operations(retry_after,created_at,id)
    WHERE kind='create' AND state IN ('queued','running');

CREATE TABLE IF NOT EXISTS vmotter.vks_operation_attempts (
    operation_id uuid NOT NULL REFERENCES vmotter.vks_cluster_operations(id),
    attempt integer NOT NULL CHECK (attempt > 0),
    phase text NOT NULL,
    mode text NOT NULL CHECK (mode IN ('apply','inspect')),
    host_revision bigint NOT NULL,
    started_at timestamptz NOT NULL DEFAULT now(),
    ended_at timestamptz,
    result text CHECK (result IN ('complete','blocked','inspection_required','lease_expired')),
    PRIMARY KEY (operation_id,attempt)
);
-- vmotter-query: postgresql/078_vks_worker_reservations.sql
-- Separate catalog and queue for standard kubeadm workers.
CREATE TABLE IF NOT EXISTS vmotter.vks_worker_releases (
    id text PRIMARY KEY CHECK (btrim(id)<>''),
    image text NOT NULL CHECK (btrim(image)<>''),
    image_sha256 text NOT NULL CHECK (image_sha256 ~ '^[a-f0-9]{64}$'),
    kubernetes_version text NOT NULL CHECK (kubernetes_version ~ '^1\.[0-9]+\.[0-9]+$'),
    enabled boolean NOT NULL DEFAULT true
);

CREATE OR REPLACE FUNCTION vmotter.preserve_vks_worker_release()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF (NEW.id,NEW.image,NEW.image_sha256,NEW.kubernetes_version)
       IS DISTINCT FROM (OLD.id,OLD.image,OLD.image_sha256,OLD.kubernetes_version) THEN
        RAISE EXCEPTION 'Publish a new VKS worker release to change the image or version' USING ERRCODE = '23514';
    END IF;
    RETURN NEW;
END;
$$;
DROP TRIGGER IF EXISTS preserve_vks_worker_release ON vmotter.vks_worker_releases;
CREATE TRIGGER preserve_vks_worker_release
    BEFORE UPDATE ON vmotter.vks_worker_releases
    FOR EACH ROW EXECUTE FUNCTION vmotter.preserve_vks_worker_release();

CREATE TABLE IF NOT EXISTS vmotter.vks_worker_groups (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    cluster_id uuid NOT NULL,
    project_id text NOT NULL,
    name text NOT NULL CHECK (name ~ '^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$'),
    subnet_id uuid NOT NULL REFERENCES vmotter.subnets(id),
    release_id text NOT NULL REFERENCES vmotter.vks_worker_releases(id),
    template_id uuid NOT NULL REFERENCES vmotter.instance_templates(id),
    template_revision integer NOT NULL,
    desired_count integer NOT NULL DEFAULT 0 CHECK (desired_count>=0),
    vcpus integer NOT NULL CHECK (vcpus>0),
    memory_mib integer NOT NULL CHECK (memory_mib>0),
    root_disk_gib integer NOT NULL CHECK (root_disk_gib>0),
    data_disk_gib integer NOT NULL CHECK (data_disk_gib>=0),
    revision bigint NOT NULL DEFAULT 1 CHECK (revision>0),
    retired_at timestamptz,
    FOREIGN KEY (cluster_id,project_id) REFERENCES vmotter.vks_clusters(id,project_id),
    UNIQUE (id,project_id)
);
CREATE UNIQUE INDEX IF NOT EXISTS vks_active_worker_group_name
    ON vmotter.vks_worker_groups(cluster_id,name) WHERE retired_at IS NULL;

CREATE TABLE IF NOT EXISTS vmotter.vks_worker_reservations (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    group_id uuid NOT NULL,
    project_id text NOT NULL,
    port_id uuid NOT NULL UNIQUE REFERENCES vmotter.network_ports(id),
    state text NOT NULL DEFAULT 'awaiting_host'
        CHECK (state IN ('awaiting_host','provisioning','joining','ready','reclaiming','released','failed')),
    created_at timestamptz NOT NULL DEFAULT now(),
    FOREIGN KEY (group_id,project_id) REFERENCES vmotter.vks_worker_groups(id,project_id)
);
CREATE INDEX IF NOT EXISTS vks_worker_reservation_budget
    ON vmotter.vks_worker_reservations(project_id,group_id) WHERE state<>'released';

-- Both VM paths consume the existing project quota. Standard workers stay out
-- of the shared executor while their port and compute budget remain reserved.
CREATE OR REPLACE VIEW vmotter.project_compute_allocations AS
    SELECT j.project_id,j.vcpus,j.memory_mib,j.root_disk_gib,j.data_disk_gib
    FROM vmotter.jobs j WHERE j.monitoring_slot IS NULL AND j.deletion_state IS DISTINCT FROM 'deleted'
    UNION ALL
    SELECT r.project_id,g.vcpus,g.memory_mib,g.root_disk_gib,g.data_disk_gib
    FROM vmotter.vks_worker_reservations r
    JOIN vmotter.vks_worker_groups g ON g.id=r.group_id AND g.project_id=r.project_id
    WHERE r.state<>'released';

-- The calling transaction locks the subnet row before allocating its addresses.
CREATE OR REPLACE FUNCTION vmotter.reserve_vm_address(subnet uuid, request uuid)
RETURNS uuid LANGUAGE plpgsql AS $$
DECLARE port uuid;
BEGIN
    PERFORM 1 FROM vmotter.subnets s WHERE s.id=subnet FOR UPDATE;
    WITH candidates AS (
                SELECT network(prefix)::inet + 2 AS address FROM vmotter.subnets WHERE id = subnet
                UNION ALL
                SELECT address + 1 FROM vmotter.network_ports WHERE subnet_id = subnet AND released_at IS NULL
            ), free AS (
                SELECT set_masklen(c.address, 32) AS address
                FROM candidates c JOIN vmotter.subnets s ON s.id = subnet
                WHERE set_masklen(c.address, 32) < set_masklen(broadcast(s.prefix), 32)
                  AND NOT EXISTS (
                    SELECT 1 FROM vmotter.network_ports p
                    WHERE p.subnet_id = s.id AND p.address = set_masklen(c.address, 32) AND p.released_at IS NULL
                  )
                ORDER BY c.address LIMIT 1
            )
            INSERT INTO vmotter.network_ports (request_id, subnet_id, address, mac)
            SELECT request, subnet, address,
                ('02' || substr(md5(request::text), 1, 10))::macaddr
            FROM free ON CONFLICT (request_id) DO NOTHING RETURNING id INTO port;
    IF NOT FOUND THEN
        SELECT id INTO port FROM vmotter.network_ports
        WHERE request_id=request AND subnet_id=subnet AND released_at IS NULL;
    END IF;
    RETURN port;
END;
$$;

CREATE OR REPLACE FUNCTION vmotter.reserve_vks_worker_group(
    actor uuid, project text, cluster uuid, group_name text, subnet uuid,
    release text, template uuid, template_rev integer, workers integer, expected_revision bigint
) RETURNS TABLE (group_id uuid, revision bigint)
LANGUAGE plpgsql AS $$
DECLARE
    target vmotter.vks_clusters%ROWTYPE;
    sizing vmotter.instance_templates%ROWTYPE;
    current_group vmotter.vks_worker_groups%ROWTYPE;
    budget vmotter.project_compute_quotas%ROWTYPE;
    used record;
    delta integer;
    worker uuid;
    zone uuid;
    port uuid;
BEGIN
    IF current_setting('transaction_isolation') <> 'read committed' THEN
        RAISE EXCEPTION 'VKS reservations require read committed isolation' USING ERRCODE = '25000';
    END IF;
    IF workers IS NULL OR workers<0 OR group_name IS NULL
       OR group_name !~ '^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$' THEN
        RAISE EXCEPTION 'Invalid VKS worker group' USING ERRCODE = '22023';
    END IF;
    PERFORM 1 FROM vmotter.vks_quota_policies p WHERE p.scope='global' AND p.target='' FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'VKS installation quota is missing' USING ERRCODE = '55000';
    END IF;
    PERFORM 1 FROM vmotter.users u JOIN vmotter.project_members m ON m.user_id=u.id
    WHERE u.id=actor AND u.enabled AND m.project_id=project AND m.role='operator' FOR SHARE OF u,m;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'VKS requires an active project operator' USING ERRCODE = '42501';
    END IF;
    PERFORM 1 FROM vmotter.projects p WHERE p.id=project FOR UPDATE;
    SELECT * INTO target FROM vmotter.vks_clusters c
    WHERE c.id=cluster AND c.project_id=project AND c.kind='managed'
      AND c.desired_state='present' AND c.observed_state='ready' FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'Managed VKS cluster is unavailable' USING ERRCODE = 'P7403';
    END IF;

    SELECT * INTO current_group FROM vmotter.vks_worker_groups g
    WHERE g.cluster_id=cluster AND g.name=group_name AND g.retired_at IS NULL FOR UPDATE;
    IF FOUND THEN
        IF current_group.retirement_requested_at IS NOT NULL THEN
            RAISE EXCEPTION 'VKS worker group is retiring' USING ERRCODE = 'P7402';
        END IF;
        IF (current_group.subnet_id,current_group.release_id,current_group.template_id,current_group.template_revision)
            IS DISTINCT FROM (subnet,release,template,template_rev) THEN
            RAISE EXCEPTION 'VKS worker group placement or release changed' USING ERRCODE = 'P7402';
        END IF;
        IF workers=current_group.desired_count THEN
            RETURN QUERY SELECT current_group.id,current_group.revision;
            RETURN;
        END IF;
        IF current_group.revision IS DISTINCT FROM expected_revision THEN
            RAISE EXCEPTION 'VKS worker group revision changed' USING ERRCODE = 'P7402';
        END IF;
        IF workers<current_group.desired_count THEN
            RAISE EXCEPTION 'VKS worker scale-in requires retirement' USING ERRCODE = 'P7402';
        END IF;
    ELSIF expected_revision IS NOT NULL THEN
        RAISE EXCEPTION 'VKS worker group no longer exists' USING ERRCODE = 'P7402';
    END IF;

    SELECT s.zone_id INTO zone FROM vmotter.subnets s
    WHERE s.id=subnet AND s.vpc_id=target.vpc_id AND s.region_id=target.region_id AND NOT s.external_dhcp FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'Invalid VKS worker subnet' USING ERRCODE = '22023';
    END IF;
    SELECT t.* INTO sizing FROM vmotter.instance_templates t
    JOIN vmotter.vks_worker_releases r ON r.image=t.image
    WHERE t.id=template AND t.revision=template_rev AND t.enabled
      AND r.id=release AND r.enabled AND (
        r.kubernetes_version=target.kubernetes_version
        OR (current_group.id IS NOT NULL
            AND split_part(r.kubernetes_version,'.',2)=split_part(target.kubernetes_version,'.',2)
            AND split_part(r.kubernetes_version,'.',3)::numeric<split_part(target.kubernetes_version,'.',3)::numeric)
      );
    IF NOT FOUND THEN
        RAISE EXCEPTION 'Invalid VKS worker release or template' USING ERRCODE = '22023';
    END IF;
    delta := workers-coalesce(current_group.desired_count,0);
    IF delta>0 THEN
        SELECT * INTO budget FROM vmotter.project_compute_quotas q WHERE q.project_id=project;
        SELECT count(*) AS workers,coalesce(sum(a.vcpus),0) AS cpu,
               coalesce(sum(a.memory_mib),0) AS memory,coalesce(sum(a.root_disk_gib::bigint+a.data_disk_gib),0) AS disk
        INTO used FROM vmotter.project_compute_allocations a WHERE a.project_id=project;
        IF used.workers+delta>budget.vm_limit OR used.cpu+delta::bigint*sizing.vcpus>budget.vcpu_limit
           OR used.memory+delta::bigint*sizing.memory_mib>budget.memory_mib_limit
           OR used.disk+delta::bigint*(sizing.root_disk_gib::bigint+sizing.data_disk_gib)>budget.storage_gib_limit THEN
            RAISE EXCEPTION 'Project compute quota exceeded' USING ERRCODE = 'P7401', DETAIL = 'compute';
        END IF;
        PERFORM vmotter.reserve_vks_quota(cluster,ARRAY[zone]);
    END IF;

    IF current_group.id IS NULL THEN
        INSERT INTO vmotter.vks_worker_groups(cluster_id,project_id,name,subnet_id,release_id,template_id,
            template_revision,desired_count,vcpus,memory_mib,root_disk_gib,data_disk_gib)
        VALUES (cluster,project,group_name,subnet,release,template,template_rev,workers,
                sizing.vcpus,sizing.memory_mib,sizing.root_disk_gib,sizing.data_disk_gib)
        RETURNING * INTO current_group;
    ELSE
        UPDATE vmotter.vks_worker_groups g SET desired_count=workers,revision=g.revision+1
        WHERE g.id=current_group.id RETURNING * INTO current_group;
    END IF;

    FOR i IN 1..delta LOOP
        worker := gen_random_uuid();
        port := vmotter.reserve_vm_address(subnet,worker);
        IF port IS NULL THEN
            RAISE EXCEPTION 'VKS worker subnet has no available address' USING ERRCODE = 'P7403';
        END IF;
        INSERT INTO vmotter.vks_worker_reservations(id,group_id,project_id,port_id)
        VALUES (worker,current_group.id,project,port);
    END LOOP;
    RETURN QUERY SELECT current_group.id,current_group.revision;
END;
$$;

CREATE OR REPLACE FUNCTION vmotter.protect_vks_worker_port()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.released_at IS DISTINCT FROM OLD.released_at
        AND EXISTS (SELECT 1 FROM vmotter.vks_worker_reservations r WHERE r.port_id=OLD.id AND r.state<>'released') THEN
        RAISE EXCEPTION 'VKS worker reservation still holds this port' USING ERRCODE = '23514';
    END IF;
    RETURN NEW;
END;
$$;
DROP TRIGGER IF EXISTS protect_vks_worker_port ON vmotter.network_ports;
CREATE TRIGGER protect_vks_worker_port
    BEFORE UPDATE OF released_at,withdrawn_at ON vmotter.network_ports
    FOR EACH ROW EXECUTE FUNCTION vmotter.protect_vks_worker_port();
-- vmotter-query: postgresql/079_vks_worker_vm_jobs.sql
ALTER TABLE vmotter.jobs
    ADD COLUMN IF NOT EXISTS managed_vks_worker_id uuid UNIQUE REFERENCES vmotter.vks_worker_reservations(id)
        CHECK (managed_vks_worker_id IS NULL OR
            (worker_group_id IS NULL AND worker_release_id IS NULL AND monitoring_slot IS NULL
             AND network_port_id IS NOT NULL AND internal_only AND NOT automatic
             AND public_hostname IS NULL AND public_http_port IS NULL AND NOT ssh_tls_enabled));
ALTER TABLE vmotter.vks_worker_reservations ADD COLUMN IF NOT EXISTS fleet_host_id uuid REFERENCES vmotter.fleet_hosts(id);

-- A worker reservation continues to own its budget after materialization.
CREATE OR REPLACE VIEW vmotter.project_compute_allocations AS
    SELECT j.project_id,j.vcpus,j.memory_mib,j.root_disk_gib,j.data_disk_gib
    FROM vmotter.jobs j WHERE j.monitoring_slot IS NULL AND j.deletion_state IS DISTINCT FROM 'deleted'
      AND j.managed_vks_worker_id IS NULL
    UNION ALL
    SELECT r.project_id,g.vcpus,g.memory_mib,g.root_disk_gib,g.data_disk_gib
    FROM vmotter.vks_worker_reservations r
    JOIN vmotter.vks_worker_groups g ON g.id=r.group_id AND g.project_id=r.project_id
    WHERE r.state<>'released';

ALTER TABLE vmotter.vks_worker_reservations
    ADD COLUMN IF NOT EXISTS rollout_release_id text REFERENCES vmotter.vks_worker_releases(id),
    ADD COLUMN IF NOT EXISTS rollout_template_id uuid REFERENCES vmotter.instance_templates(id);

CREATE OR REPLACE FUNCTION vmotter.materialize_vks_worker(id uuid, worker text, private_label text, public_label text)
RETURNS uuid LANGUAGE plpgsql AS $$
DECLARE
    worker_record record;
    node_name text := 'w-' || replace(id::text,'-','');
BEGIN
    SELECT r.project_id,r.port_id,coalesce(r.rollout_template_id,g.template_id) AS template_id,g.vcpus,g.memory_mib,g.root_disk_gib,g.data_disk_gib,
           image.image,h.id AS fleet_host
    INTO worker_record
    FROM vmotter.vks_worker_reservations r
    JOIN vmotter.vks_worker_groups g ON g.id=r.group_id AND g.project_id=r.project_id
    JOIN vmotter.vks_clusters c ON c.id=g.cluster_id AND c.project_id=g.project_id
    JOIN vmotter.vks_worker_releases image ON image.id=coalesce(r.rollout_release_id,g.release_id)
      AND split_part(image.kubernetes_version,'.',2)=split_part(c.kubernetes_version,'.',2)
      AND split_part(image.kubernetes_version,'.',3)::numeric<=split_part(c.kubernetes_version,'.',3)::numeric
    JOIN vmotter.network_ports p ON p.id=r.port_id AND p.subnet_id=g.subnet_id AND p.request_id=r.id
    JOIN vmotter.subnets s ON s.id=p.subnet_id AND s.vpc_id=c.vpc_id AND s.region_id=c.region_id
    JOIN vmotter.fleet_sites site ON site.zone_id=s.zone_id
    JOIN vmotter.fleet_hosts h ON h.site_id=site.id AND h.worker_name=worker
    WHERE r.id=materialize_vks_worker.id AND r.state='awaiting_host'
      AND c.kind='managed' AND c.desired_state='present' AND c.observed_state='ready'
      AND g.retired_at IS NULL AND g.retirement_requested_at IS NULL AND image.enabled
      AND NOT EXISTS (SELECT 1 FROM vmotter.vks_worker_retirements t WHERE t.reservation_id=r.id)
      AND p.released_at IS NULL AND p.withdrawn_at IS NULL AND NOT s.external_dhcp
    FOR UPDATE OF r,c,g,p,h;
    IF NOT FOUND THEN
        RETURN NULL;
    END IF;
    IF EXISTS (SELECT 1 FROM vmotter.jobs j WHERE j.host=worker AND j.status IN ('queued','running')) THEN
        -- Let the provisioner account for the worker's current in-flight VM first.
        RETURN NULL;
    END IF;
    INSERT INTO vmotter.jobs(id,request_id,host,name,worker_name,image,private_dns_label,public_dns_label,
                            template_id,vcpus,memory_mib,root_disk_gib,data_disk_gib,project_id,
                            internal_only,network_port_id,managed_vks_worker_id)
    VALUES (id,id,worker,node_name,node_name,worker_record.image,private_label,public_label,
            worker_record.template_id,worker_record.vcpus,worker_record.memory_mib,worker_record.root_disk_gib,
            worker_record.data_disk_gib,worker_record.project_id,true,worker_record.port_id,id);

    UPDATE vmotter.vks_worker_reservations r SET state='provisioning',fleet_host_id=worker_record.fleet_host
    WHERE r.id=materialize_vks_worker.id;
    RETURN id;
END;
$$;

-- A controller predating managed VKS cannot safely create or remove its VMs.
CREATE OR REPLACE FUNCTION vmotter.guard_vks_vm_job_dispatch()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.managed_vks_worker_id IS NOT NULL AND
       (NEW.status,NEW.deletion_state,NEW.creation_attempts,NEW.deletion_attempts)
           IS DISTINCT FROM (OLD.status,OLD.deletion_state,OLD.creation_attempts,OLD.deletion_attempts)
       AND current_setting('vmotter.vks_vm_dispatch',true) IS DISTINCT FROM OLD.id::text THEN
        RAISE EXCEPTION 'Managed VKS VM lifecycle requires the VKS-aware executor' USING ERRCODE = '23514';
    END IF;
    RETURN NEW;
END;
$$;
DROP TRIGGER IF EXISTS guard_vks_vm_job_dispatch ON vmotter.jobs;
CREATE TRIGGER guard_vks_vm_job_dispatch
    BEFORE UPDATE OF status,deletion_state,creation_attempts,deletion_attempts ON vmotter.jobs
    FOR EACH ROW EXECUTE FUNCTION vmotter.guard_vks_vm_job_dispatch();
-- vmotter-query: postgresql/080_vks_worker_join.sql
ALTER TABLE vmotter.vks_worker_reservations
    ADD COLUMN IF NOT EXISTS node_uid uuid,
    ADD COLUMN IF NOT EXISTS join_token_id text CHECK (join_token_id ~ '^[a-z0-9]{6}$'),
    ADD COLUMN IF NOT EXISTS join_retry_after timestamptz NOT NULL DEFAULT now(),
    ADD COLUMN IF NOT EXISTS join_checked_at timestamptz,
    ADD COLUMN IF NOT EXISTS join_failure_code text;
CREATE INDEX IF NOT EXISTS vks_workers_pending_join ON vmotter.vks_worker_reservations(join_retry_after,id)
    WHERE state='joining';
-- vmotter-query: postgresql/081_vks_api_routes.sql
ALTER TABLE vmotter.vks_clusters
    ADD COLUMN IF NOT EXISTS api_hostname text UNIQUE,
    ADD COLUMN IF NOT EXISTS api_tls_generation bigint
        CHECK (api_tls_generation IS NULL OR (api_hostname IS NOT NULL AND api_tls_generation>0));
-- vmotter-query: postgresql/082_vks_api_credentials.sql
CREATE TABLE IF NOT EXISTS vmotter.vks_api_credentials (
    id uuid PRIMARY KEY,
    cluster_id uuid NOT NULL,
    project_id text NOT NULL,
    principal_id uuid NOT NULL REFERENCES vmotter.users(id),
    cluster_generation bigint NOT NULL CHECK (cluster_generation>0),
    role text NOT NULL CHECK (role IN ('viewer','operator')),
    requested_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz,
    state text NOT NULL DEFAULT 'requested' CHECK (state IN ('requested','issued','failed','revoked')),
    FOREIGN KEY (cluster_id,project_id) REFERENCES vmotter.vks_clusters(id,project_id),
    CHECK (state <> 'issued' OR expires_at IS NOT NULL)
);
-- vmotter-query: postgresql/083_vks_retirement.sql
ALTER TABLE vmotter.vks_worker_groups
    ADD COLUMN IF NOT EXISTS retirement_requested_at timestamptz;
ALTER TABLE vmotter.vks_cluster_operations
    ADD COLUMN IF NOT EXISTS preserve_data boolean;

CREATE TABLE IF NOT EXISTS vmotter.vks_worker_retirements (
    reservation_id uuid PRIMARY KEY REFERENCES vmotter.vks_worker_reservations(id),
    cluster_id uuid NOT NULL REFERENCES vmotter.vks_clusters(id),
    cluster_generation bigint NOT NULL CHECK (cluster_generation>0),
    requested_by uuid NOT NULL REFERENCES vmotter.users(id),
    phase text NOT NULL CHECK (phase IN ('awaiting_provisioning','awaiting_drain','inspect_vm','awaiting_port','released')),
    requested_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);

-- A reserved address must be marked before it is included in an Edge DHCP offer.
-- Accept the existing authenticated withdrawal acknowledgement for a retiring
-- worker. Unrelated deletions and early IPAM releases still fail closed.
CREATE OR REPLACE FUNCTION vmotter.protect_vks_worker_port()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.released_at IS DISTINCT FROM OLD.released_at
        AND EXISTS (
            SELECT 1 FROM vmotter.vks_worker_reservations r
            LEFT JOIN vmotter.vks_worker_retirements t ON t.reservation_id=r.id
            WHERE r.port_id=OLD.id AND r.state<>'released'
              AND NOT (r.state='reclaiming' AND coalesce(t.phase='awaiting_port',false)
                AND OLD.edge_withdrawal_required AND OLD.edge_withdrawn_at IS NULL
                AND OLD.edge_withdrawal_offer IS NOT NULL AND NEW.edge_withdrawn_at IS NOT NULL
                AND NEW.released_at IS NOT NULL AND OLD.withdrawn_at<now()-interval '1 hour')
        ) THEN
        RAISE EXCEPTION 'VKS worker reservation still holds this port' USING ERRCODE = '23514';
    END IF;
    RETURN NEW;
END;
$$;

-- All callers lock the cluster and the group before selecting victims.
CREATE OR REPLACE FUNCTION vmotter.plan_vks_worker_retirement(
    actor uuid, group_ref uuid, cluster_ref uuid, epoch bigint, amount integer
) RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    target record;
    selected integer := 0;
    phase text;
BEGIN
    FOR target IN
        SELECT r.id,r.port_id,r.state,j.id AS job_id,p.edge_withdrawal_required,
               EXISTS (SELECT 1 FROM vmotter.network_port_bindings b WHERE b.port_id=p.id) AS has_binding
        FROM vmotter.vks_worker_reservations r
        JOIN vmotter.network_ports p ON p.id=r.port_id
        LEFT JOIN vmotter.jobs j ON j.managed_vks_worker_id=r.id
        LEFT JOIN vmotter.vks_worker_retirements retired ON retired.reservation_id=r.id
        WHERE r.group_id=group_ref AND r.state<>'released' AND retired.reservation_id IS NULL
        ORDER BY CASE r.state WHEN 'awaiting_host' THEN 0 WHEN 'failed' THEN 1 WHEN 'provisioning' THEN 2
                 WHEN 'joining' THEN 3 ELSE 4 END,r.created_at DESC,r.id
        LIMIT amount FOR UPDATE OF r,p
    LOOP
        selected := selected+1;
        phase := CASE
            WHEN target.state='awaiting_host' AND target.job_id IS NULL AND NOT target.has_binding
                THEN CASE WHEN target.edge_withdrawal_required THEN 'awaiting_port' ELSE 'released' END
            WHEN target.state='provisioning' THEN 'awaiting_provisioning'
            WHEN target.state='failed' OR target.job_id IS NULL THEN 'inspect_vm'
            ELSE 'awaiting_drain' END;
        INSERT INTO vmotter.vks_worker_retirements(reservation_id,cluster_id,cluster_generation,requested_by,phase)
        VALUES (target.id,cluster_ref,epoch,actor,phase);
        IF phase='released' THEN
            UPDATE vmotter.vks_worker_reservations SET state='released' WHERE id=target.id;
            UPDATE vmotter.network_ports SET withdrawn_at=now(),released_at=now() WHERE id=target.port_id;
        ELSIF phase='awaiting_port' THEN
            UPDATE vmotter.vks_worker_reservations SET state='reclaiming' WHERE id=target.id;
            UPDATE vmotter.network_ports SET withdrawn_at=coalesce(withdrawn_at,now()) WHERE id=target.port_id;
        ELSIF phase NOT IN ('awaiting_provisioning','awaiting_drain') THEN
            UPDATE vmotter.vks_worker_reservations SET state='reclaiming' WHERE id=target.id;
        END IF;
        -- Keep live worker state for diagnostics and permit the VM execution
        -- to finish. A retirement record fences out new placement and joins.
    END LOOP;
    IF selected<>amount THEN
        RAISE EXCEPTION 'VKS worker inventory changed before retirement' USING ERRCODE = 'P7402';
    END IF;
END;
$$;

CREATE OR REPLACE FUNCTION vmotter.request_vks_worker_scale_in(
    actor uuid, project text, cluster uuid, group_name text, expected_group uuid, workers integer,
    expected_revision bigint, remove_group boolean
) RETURNS TABLE (group_id uuid, revision bigint)
LANGUAGE plpgsql AS $$
DECLARE
    target vmotter.vks_clusters%ROWTYPE;
    grp vmotter.vks_worker_groups%ROWTYPE;
BEGIN
    IF workers IS NULL OR workers<0 OR expected_revision IS NULL OR expected_group IS NULL
       OR remove_group IS NULL OR (remove_group AND workers<>0) THEN
        RAISE EXCEPTION 'Invalid VKS retirement scope' USING ERRCODE = '22023';
    END IF;
    PERFORM 1 FROM vmotter.vks_quota_policies p WHERE p.scope='global' AND p.target='' FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'VKS installation quota is missing' USING ERRCODE = '55000';
    END IF;
    PERFORM 1 FROM vmotter.users u JOIN vmotter.project_members m ON m.user_id=u.id
    WHERE u.id=actor AND u.enabled AND m.project_id=project AND m.role='operator' FOR SHARE OF u,m;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'VKS requires an active project operator' USING ERRCODE = '42501';
    END IF;
    PERFORM 1 FROM vmotter.projects p WHERE p.id=project FOR UPDATE;
    SELECT * INTO target FROM vmotter.vks_clusters c
    WHERE c.id=cluster AND c.project_id=project AND c.kind='managed'
      AND c.desired_state='present' AND c.observed_state='ready' FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'Managed VKS cluster is unavailable' USING ERRCODE = 'P7403';
    END IF;
    SELECT * INTO grp FROM vmotter.vks_worker_groups g
    WHERE g.cluster_id=cluster AND g.project_id=project AND g.name=group_name
      AND g.id=expected_group AND g.retired_at IS NULL FOR UPDATE;
    IF NOT FOUND OR workers>grp.desired_count OR (grp.retirement_requested_at IS NOT NULL AND NOT remove_group) THEN
        RAISE EXCEPTION 'VKS worker retirement scope changed' USING ERRCODE = 'P7402';
    END IF;
    IF workers=grp.desired_count AND (NOT remove_group OR grp.retirement_requested_at IS NOT NULL) THEN
        RETURN QUERY SELECT grp.id,grp.revision;
        RETURN;
    END IF;
    IF grp.revision<>expected_revision THEN
        RAISE EXCEPTION 'VKS worker group revision changed' USING ERRCODE = 'P7402';
    END IF;
    PERFORM vmotter.plan_vks_worker_retirement(actor,grp.id,cluster,target.generation,grp.desired_count-workers);
    UPDATE vmotter.vks_worker_groups g SET desired_count=workers,revision=g.revision+1,
        retirement_requested_at=CASE WHEN remove_group THEN now() END
    WHERE g.id=grp.id RETURNING * INTO grp;
    RETURN QUERY SELECT grp.id,grp.revision;
END;
$$;

CREATE OR REPLACE FUNCTION vmotter.request_vks_cluster_deletion(
    actor uuid, project text, cluster uuid, expected_generation bigint,
    request_key text, confirmation uuid, retain boolean
) RETURNS uuid LANGUAGE plpgsql AS $$
DECLARE
    target vmotter.vks_clusters%ROWTYPE;
    grp record;
    previous record;
    op_id uuid;
    digest bytea;
    next_generation bigint;
BEGIN
    IF cluster IS NULL OR confirmation IS DISTINCT FROM cluster OR retain IS NULL
       OR expected_generation IS NULL OR request_key IS NULL OR length(request_key) NOT BETWEEN 1 AND 128 THEN
        RAISE EXCEPTION 'Invalid VKS deletion scope' USING ERRCODE = '22023';
    END IF;
    PERFORM 1 FROM vmotter.vks_quota_policies p WHERE p.scope='global' AND p.target='' FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'VKS installation quota is missing' USING ERRCODE = '55000';
    END IF;
    PERFORM 1 FROM vmotter.users u JOIN vmotter.project_members m ON m.user_id=u.id
    WHERE u.id=actor AND u.enabled AND m.project_id=project AND m.role='operator' FOR SHARE OF u,m;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'VKS requires an active project operator' USING ERRCODE = '42501';
    END IF;
    PERFORM 1 FROM vmotter.projects p WHERE p.id=project FOR UPDATE;
    SELECT * INTO target FROM vmotter.vks_clusters c
    WHERE c.id=cluster AND c.project_id=project AND c.kind='managed' AND c.owner_user_id=actor FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'Only the managed cluster owner may request deletion' USING ERRCODE = '42501';
    END IF;
    digest := sha256(convert_to(jsonb_build_object('cluster',cluster,'generation',expected_generation,'retain',retain)::text,'UTF8'));
    SELECT op.id,op.actor_user_id,op.kind,op.request_hash INTO previous
    FROM vmotter.vks_cluster_operations op WHERE op.project_id=project AND op.idempotency_key=request_key;
    IF FOUND THEN
        IF previous.actor_user_id<>actor OR previous.kind<>'delete' OR previous.request_hash<>digest THEN
            RAISE EXCEPTION 'VKS idempotency key already used' USING ERRCODE = 'P7402';
        END IF;
        RETURN previous.id;
    END IF;
    IF target.generation<>expected_generation OR target.desired_state<>'present'
        OR EXISTS (SELECT 1 FROM vmotter.vks_cluster_operations op
            WHERE op.cluster_id=cluster AND op.state IN ('queued','running'))
        OR EXISTS (SELECT 1 FROM vmotter.vks_worker_retirements t
            JOIN vmotter.jobs j ON j.managed_vks_worker_id=t.reservation_id
            WHERE t.cluster_id=cluster AND j.deletion_state='running') THEN
        RAISE EXCEPTION 'VKS cluster changed or has a running operation' USING ERRCODE = 'P7402';
    END IF;

    next_generation := target.generation+1;
    UPDATE vmotter.vks_clusters SET desired_state='absent',observed_state='retiring',generation=next_generation
    WHERE id=cluster;
    UPDATE vmotter.vks_quota_claims SET state='reclaiming' WHERE cluster_id=cluster;
    UPDATE vmotter.vks_worker_retirements SET cluster_generation=next_generation,updated_at=now()
    WHERE cluster_id=cluster AND phase<>'released';

    FOR grp IN SELECT id,desired_count FROM vmotter.vks_worker_groups
        WHERE cluster_id=cluster AND retired_at IS NULL ORDER BY id FOR UPDATE
    LOOP
        PERFORM vmotter.plan_vks_worker_retirement(actor,grp.id,cluster,next_generation,grp.desired_count);
        UPDATE vmotter.vks_worker_groups SET desired_count=0,revision=revision+1,
            retirement_requested_at=coalesce(retirement_requested_at,now()) WHERE id=grp.id;
    END LOOP;

    INSERT INTO vmotter.vks_cluster_operations(cluster_id,project_id,actor_user_id,idempotency_key,
        request_hash,generation,kind,preserve_data)
    VALUES (cluster,project,actor,request_key,digest,next_generation,'delete',retain)
    RETURNING id INTO op_id;
    RETURN op_id;
END;
$$;

CREATE OR REPLACE FUNCTION vmotter.advance_vks_retirement_ledger()
RETURNS void LANGUAGE plpgsql AS $$
BEGIN
    PERFORM 1 FROM vmotter.vks_quota_policies p WHERE p.scope='global' AND p.target='' FOR UPDATE;
    IF NOT FOUND THEN RETURN; END IF;

    UPDATE vmotter.vks_worker_retirements t
    SET phase=CASE WHEN j.status='failed' THEN 'inspect_vm' ELSE 'awaiting_drain' END,updated_at=now()
    FROM vmotter.jobs j, vmotter.vks_clusters c
    WHERE t.phase='awaiting_provisioning' AND t.reservation_id=j.managed_vks_worker_id
      AND c.id=t.cluster_id AND c.generation=t.cluster_generation
      AND j.status IN ('succeeded','failed');

    WITH proven AS (
        SELECT t.reservation_id
        FROM vmotter.vks_worker_retirements t
        JOIN vmotter.vks_clusters c ON c.id=t.cluster_id AND c.generation=t.cluster_generation
        JOIN vmotter.vks_worker_reservations r ON r.id=t.reservation_id AND r.state='reclaiming'
        JOIN vmotter.network_ports p ON p.id=r.port_id
        WHERE t.phase='awaiting_port' AND p.released_at IS NOT NULL
          AND (NOT p.edge_withdrawal_required OR p.edge_withdrawn_at >= p.withdrawn_at)
          AND NOT EXISTS (SELECT 1 FROM vmotter.network_port_bindings b WHERE b.port_id=p.id)
          AND NOT EXISTS (SELECT 1 FROM vmotter.jobs j WHERE j.network_port_id=p.id AND j.deletion_state IS DISTINCT FROM 'deleted')
        FOR UPDATE OF t,r,p
    ), released AS (
        UPDATE vmotter.vks_worker_reservations r SET state='released' FROM proven
        WHERE r.id=proven.reservation_id RETURNING r.id
    )
    UPDATE vmotter.vks_worker_retirements t SET phase='released',updated_at=now()
    FROM released WHERE t.reservation_id=released.id;

    UPDATE vmotter.vks_worker_groups g SET retired_at=now()
    WHERE g.retired_at IS NULL AND g.retirement_requested_at IS NOT NULL
      AND NOT EXISTS (SELECT 1 FROM vmotter.vks_worker_reservations r WHERE r.group_id=g.id AND r.state<>'released');

    -- Retain all cluster claims during full teardown. For a live cluster,
    -- return only worker-only zones whose last reservation was recovered.
    WITH empty_zone AS (
        SELECT p.cluster_id,p.zone_id
        FROM vmotter.vks_cluster_placements p JOIN vmotter.vks_clusters c ON c.id=p.cluster_id
        JOIN vmotter.vks_control_plane_reservations master ON master.cluster_id=c.id
        JOIN vmotter.vks_control_plane_hosts h ON h.id=master.host_id
        WHERE c.desired_state='present' AND p.zone_id<>h.zone_id
            AND NOT EXISTS (
                SELECT 1 FROM vmotter.vks_worker_groups g
                JOIN vmotter.subnets s ON s.id=g.subnet_id
                JOIN vmotter.vks_worker_reservations r ON r.group_id=g.id
                WHERE g.cluster_id=c.id AND s.zone_id=p.zone_id AND r.state<>'released'
            )
    ), withdrawn AS (
        DELETE FROM vmotter.vks_cluster_placements p USING empty_zone z
        WHERE p.cluster_id=z.cluster_id AND p.zone_id=z.zone_id RETURNING p.cluster_id,p.zone_id
    )
    DELETE FROM vmotter.vks_quota_claims q USING withdrawn w
    WHERE q.cluster_id=w.cluster_id AND q.scope='zone' AND q.target=w.zone_id::text;
END;
$$;
-- vmotter-query: postgresql/084_vks_worker_drain.sql
ALTER TABLE vmotter.vks_worker_retirements
    ADD COLUMN IF NOT EXISTS node_drained_at timestamptz,
    ADD COLUMN IF NOT EXISTS vm_removed_at timestamptz,
    ADD COLUMN IF NOT EXISTS node_removed_at timestamptz,
    ADD COLUMN IF NOT EXISTS edge_checked_at timestamptz,
    ADD COLUMN IF NOT EXISTS blocked_reason text;

-- A drain offer must be confirmed on the currently applied Edge generation.
-- Refuse to delete with a stale report, or while the address is still routed.
CREATE OR REPLACE VIEW vmotter.ready_vks_worker_deletions AS
SELECT j.id,j.created_at
FROM vmotter.jobs j
JOIN vmotter.vks_worker_reservations r ON r.id=j.managed_vks_worker_id AND r.project_id=j.project_id
JOIN vmotter.vks_worker_retirements t ON t.reservation_id=r.id AND t.phase='awaiting_drain'
JOIN vmotter.vks_clusters c ON c.id=t.cluster_id AND c.generation=t.cluster_generation
JOIN vmotter.network_ports p ON p.id=r.port_id AND p.id=j.network_port_id
CROSS JOIN vmotter.edge_policy e
LEFT JOIN vmotter.gateway_applied gateway ON gateway.id AND gateway.generation=e.generation
WHERE e.id AND c.desired_state='present' AND j.status='succeeded' AND j.deletion_edge_generation IS NOT NULL
  AND (j.deletion_state IN ('queued','running')
       OR (j.deletion_state='failed' AND j.last_finished_at<now()-interval '60 seconds'))
  AND r.node_uid IS NOT NULL AND r.join_token_id IS NULL
  AND (
      (p.withdrawn_at IS NOT NULL AND t.node_drained_at IS NOT NULL AND t.vm_removed_at IS NOT NULL AND t.node_removed_at IS NOT NULL
       AND NOT EXISTS (SELECT 1 FROM vmotter.network_port_bindings b WHERE b.port_id=p.id))
      OR
      (p.withdrawn_at IS NULL AND e.generation>=j.deletion_edge_generation AND e.status->>'applied'='true'
       AND p.id=ANY(gateway.drained_ports) AND gateway.complete_until>extract(epoch FROM clock_timestamp())
       AND NOT EXISTS (
           SELECT 1 FROM jsonb_each(gateway.routes) AS route
           CROSS JOIN LATERAL jsonb_array_elements_text(route.value->'targets') AS target(socket)
           WHERE split_part(target.socket,':',1)=host(p.address)
       ))
  );
-- vmotter-query: postgresql/085_vks_api_drain.sql
ALTER TABLE vmotter.vks_cluster_operations
    ADD COLUMN IF NOT EXISTS api_drained_at timestamptz,
    ADD COLUMN IF NOT EXISTS api_drain_edge_generation bigint;

-- Keep the API socket fenced while its exclusive host reservation exists.
CREATE OR REPLACE VIEW vmotter.vks_api_drain_targets AS
SELECT op.id AS operation_id,c.api_hostname,h.management_address,op.created_at
FROM vmotter.vks_cluster_operations op
JOIN vmotter.vks_clusters c ON c.id=op.cluster_id AND c.generation=op.generation
JOIN vmotter.vks_control_plane_reservations r ON r.cluster_id=c.id
JOIN vmotter.vks_control_plane_hosts h ON h.id=r.host_id
WHERE op.kind='delete'
  AND c.kind='managed' AND c.desired_state='absent' AND c.observed_state='retiring'
  AND c.api_tls_generation=c.generation-1
  AND op.created_at<=clock_timestamp()-interval '65 seconds';
-- vmotter-query: postgresql/086_vks_retire_credentials.sql
ALTER TABLE vmotter.vks_cluster_operations
    ADD COLUMN IF NOT EXISTS credentials_retired_at timestamptz;

CREATE OR REPLACE VIEW vmotter.vks_retirement_preflight_hosts AS
SELECT op.id AS deletion_id, jsonb_build_object(
    'operation_id',initial.id,'cluster_id',c.id,'project_id',c.project_id,
    'generation',initial.generation,'vpc_id',c.vpc_id,'host_id',h.id,
    'machine_id',h.machine_id,'management_address',host(h.management_address),
    'host_key_fingerprint',h.host_key_fingerprint,'kubernetes_version',c.kubernetes_version,
    'host_revision',h.revision,'phase','verify','attempt',initial.attempts,'mode','apply',
    'retire_credentials',jsonb_build_object('deletion_id',op.id,'generation',op.generation,
        'ca_fingerprint',c.control_plane_ca_fingerprint)
) || CASE WHEN c.api_hostname IS NULL THEN '{}'::jsonb
          ELSE jsonb_build_object('api_hostname',c.api_hostname) END AS work
FROM vmotter.vks_cluster_operations op
JOIN vmotter.vks_clusters c ON c.id=op.cluster_id AND c.generation=op.generation
JOIN vmotter.vks_cluster_operations initial
  ON initial.cluster_id=c.id AND initial.generation=c.generation-1
     AND initial.kind='create' AND initial.state='succeeded' AND initial.attempts>0
JOIN vmotter.vks_control_plane_reservations r ON r.cluster_id=c.id
JOIN vmotter.vks_control_plane_hosts h ON h.id=r.host_id
  AND h.state='eligible' AND h.revision=initial.execution_host_revision
JOIN vmotter.edge_policy e ON e.id
WHERE op.kind='delete' AND op.state IN ('queued','running')
  AND c.kind='managed' AND c.desired_state='absent' AND c.observed_state='retiring'
  AND c.control_plane_ca_fingerprint IS NOT NULL
  AND ((c.api_hostname IS NULL AND c.api_tls_generation IS NULL)
       OR (c.api_hostname IS NOT NULL AND c.api_tls_generation=c.generation-1
           AND op.api_drain_edge_generation=e.generation
           AND op.api_drained_at >= clock_timestamp()-interval '45 seconds'));

CREATE OR REPLACE VIEW vmotter.vks_credential_retirement_work AS
SELECT w.deletion_id,w.work
FROM vmotter.vks_retirement_preflight_hosts w
JOIN vmotter.vks_cluster_operations op ON op.id=w.deletion_id
WHERE op.credentials_retired_at IS NULL;
-- vmotter-query: postgresql/087_vks_retirement_backup.sql
ALTER TABLE vmotter.vks_cluster_operations
    ADD COLUMN IF NOT EXISTS backup_verified_at timestamptz,
    ADD COLUMN IF NOT EXISTS backup_evidence jsonb;

CREATE OR REPLACE VIEW vmotter.vks_retirement_preflight_work AS
SELECT deletion_id,work FROM vmotter.vks_credential_retirement_work
UNION ALL
SELECT w.deletion_id,(w.work-'retire_credentials')
    || jsonb_build_object('backup',w.work->'retire_credentials')
FROM vmotter.vks_retirement_preflight_hosts w
JOIN vmotter.vks_cluster_operations op ON op.id=w.deletion_id
WHERE op.credentials_retired_at IS NOT NULL AND op.backup_verified_at IS NULL;
-- vmotter-query: postgresql/088_vks_cluster_worker_reclamation.sql
-- The installation generation identifies the physical Master even after the
-- desired-state generation changes to fence further placement and issuance.
CREATE OR REPLACE VIEW vmotter.vks_worker_retirement_scope AS
SELECT c.id AS cluster_id,c.generation,c.generation AS installation_generation,NULL::uuid AS deletion_id
FROM vmotter.vks_clusters c
WHERE c.kind='managed' AND c.desired_state='present'
UNION ALL
SELECT op.cluster_id,op.generation,op.generation-1,op.id
FROM vmotter.vks_cluster_operations op
JOIN vmotter.vks_retirement_preflight_hosts host ON host.deletion_id=op.id
WHERE op.credentials_retired_at IS NOT NULL AND op.backup_verified_at IS NOT NULL
  AND op.backup_evidence IS NOT NULL;

CREATE OR REPLACE VIEW vmotter.ready_vks_worker_deletions AS
SELECT j.id,j.created_at
FROM vmotter.jobs j
JOIN vmotter.vks_worker_reservations r ON r.id=j.managed_vks_worker_id AND r.project_id=j.project_id
JOIN vmotter.vks_worker_retirements t ON t.reservation_id=r.id AND t.phase='awaiting_drain'
JOIN vmotter.vks_worker_retirement_scope c ON c.cluster_id=t.cluster_id AND c.generation=t.cluster_generation
JOIN vmotter.network_ports p ON p.id=r.port_id AND p.id=j.network_port_id
CROSS JOIN vmotter.edge_policy e
LEFT JOIN vmotter.gateway_applied gateway ON gateway.id AND gateway.generation=e.generation
WHERE e.id AND j.status='succeeded' AND j.deletion_edge_generation IS NOT NULL
  AND (j.deletion_state IN ('queued','running')
       OR (j.deletion_state='failed' AND j.last_finished_at<now()-interval '60 seconds'))
  AND r.node_uid IS NOT NULL AND r.join_token_id IS NULL
  AND (
      (p.withdrawn_at IS NOT NULL AND t.node_drained_at IS NOT NULL AND t.vm_removed_at IS NOT NULL AND t.node_removed_at IS NOT NULL
       AND NOT EXISTS (SELECT 1 FROM vmotter.network_port_bindings b WHERE b.port_id=p.id))
      OR
      (p.withdrawn_at IS NULL AND e.generation>=j.deletion_edge_generation AND e.status->>'applied'='true'
       AND p.id=ANY(gateway.drained_ports) AND gateway.complete_until>extract(epoch FROM clock_timestamp())
       AND NOT EXISTS (
           SELECT 1 FROM jsonb_each(gateway.routes) AS route
           CROSS JOIN LATERAL jsonb_array_elements_text(route.value->'targets') AS target(socket)
           WHERE split_part(target.socket,':',1)=host(p.address)
       ))
  );

-- Resource recovery begins with a verified, fully drained worker inventory.
-- A port that remains reserved, or a worker with unknown ownership, holds this gate.
CREATE OR REPLACE VIEW vmotter.vks_reclaimed_cluster_workers AS
SELECT c.id AS cluster_id
FROM vmotter.vks_clusters c
WHERE c.desired_state='absent' AND c.observed_state='retiring'
  AND NOT EXISTS (
      SELECT 1 FROM vmotter.vks_worker_groups g
      JOIN vmotter.vks_worker_reservations r ON r.group_id=g.id AND r.project_id=g.project_id
      LEFT JOIN vmotter.network_ports p ON p.id=r.port_id
      WHERE g.cluster_id=c.id
        AND (r.state<>'released' OR p.released_at IS NULL
          OR EXISTS (SELECT 1 FROM vmotter.network_port_bindings b WHERE b.port_id=r.port_id)
          OR EXISTS (SELECT 1 FROM vmotter.jobs j
                     WHERE j.managed_vks_worker_id=r.id AND j.deletion_state IS DISTINCT FROM 'deleted'))
  )
  AND NOT EXISTS (
      SELECT 1 FROM vmotter.vks_worker_retirements t
      WHERE t.cluster_id=c.id AND t.phase<>'released'
  );

CREATE OR REPLACE VIEW vmotter.vks_clusters_ready_for_master_retirement AS
SELECT scope.cluster_id,scope.generation,scope.deletion_id,scope.installation_generation
FROM vmotter.vks_worker_retirement_scope scope
JOIN vmotter.vks_reclaimed_cluster_workers reclaimed USING(cluster_id)
WHERE scope.deletion_id IS NOT NULL;
-- vmotter-query: postgresql/089_vks_master_quarantine.sql
ALTER TABLE vmotter.vks_cluster_operations
    ADD COLUMN IF NOT EXISTS master_quarantined_at timestamptz;

CREATE OR REPLACE VIEW vmotter.vks_retirement_preflight_work AS
SELECT deletion_id,work FROM vmotter.vks_credential_retirement_work
UNION ALL
SELECT w.deletion_id,(w.work-'retire_credentials')
    || jsonb_build_object('backup',w.work->'retire_credentials')
FROM vmotter.vks_retirement_preflight_hosts w
JOIN vmotter.vks_cluster_operations op ON op.id=w.deletion_id
WHERE op.credentials_retired_at IS NOT NULL AND op.backup_verified_at IS NULL
UNION ALL
SELECT w.deletion_id,(w.work-'retire_credentials')
    || jsonb_build_object('quarantine',w.work->'retire_credentials','expected_backup',op.backup_evidence)
FROM vmotter.vks_retirement_preflight_hosts w
JOIN vmotter.vks_clusters_ready_for_master_retirement ready ON ready.deletion_id=w.deletion_id
JOIN vmotter.vks_cluster_operations op ON op.id=w.deletion_id
WHERE op.master_quarantined_at IS NULL;

CREATE OR REPLACE FUNCTION vmotter.record_vks_master_quarantine(op_id uuid, token uuid, checked_work jsonb)
RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
    changed record;
    owner uuid;
BEGIN
    -- Take the host lock before rechecking the work's revision and prerequisites.
    PERFORM 1 FROM vmotter.vks_control_plane_hosts h
    WHERE h.id=(checked_work->>'host_id')::uuid FOR UPDATE;

    UPDATE vmotter.vks_cluster_operations op
    SET master_quarantined_at=clock_timestamp(),updated_at=clock_timestamp()
    FROM vmotter.vks_retirement_preflight_work w
    WHERE op.id=op_id AND op.lease_token=token AND op.lease_until>clock_timestamp()
      AND w.deletion_id=op.id AND w.work=checked_work AND w.work ? 'quarantine'
    RETURNING op.actor_user_id INTO owner;
    IF NOT FOUND THEN RETURN false; END IF;

    UPDATE vmotter.vks_control_plane_hosts h
    SET state='quarantined',revision=revision+1,verified_by=NULL,verified_at=NULL,verification_reference=NULL
    WHERE h.id=(checked_work->>'host_id')::uuid AND h.revision=(checked_work->>'host_revision')::bigint
    RETURNING h.id,h.revision INTO changed;
    IF NOT FOUND THEN RAISE EXCEPTION 'VKS Master revision changed during quarantine'; END IF;

    INSERT INTO vmotter.vks_control_plane_host_events(host_id,revision,state,actor_id,reference)
    VALUES (changed.id,changed.revision,'quarantined',owner,'Deletion operation '||op_id::text);
    RETURN true;
END;
$$;
-- vmotter-query: postgresql/090_vks_master_replacement.sql
CREATE TABLE IF NOT EXISTS vmotter.vks_control_plane_reimages (
    operation_id uuid PRIMARY KEY REFERENCES vmotter.vks_cluster_operations(id),
    host_id uuid NOT NULL REFERENCES vmotter.vks_control_plane_hosts(id),
    previous_revision bigint NOT NULL,
    previous_machine_id uuid NOT NULL,
    previous_host_key_fingerprint text NOT NULL,
    replacement_machine_id uuid NOT NULL,
    replacement_host_key_fingerprint text NOT NULL,
    verified_by uuid NOT NULL,
    reference text NOT NULL CHECK (length(btrim(reference)) BETWEEN 1 AND 512),
    completed_at timestamptz NOT NULL DEFAULT clock_timestamp()
);

CREATE OR REPLACE VIEW vmotter.vks_returnable_master_hosts AS
SELECT h.id AS host_id, h.revision, h.machine_id, h.host_key_fingerprint, h.management_address,
       c.id AS cluster_id,c.project_id,c.generation,c.vpc_id,h.kubernetes_version,op.id AS operation_id
FROM vmotter.vks_control_plane_hosts h
JOIN vmotter.vks_control_plane_reservations r ON r.host_id=h.id
JOIN vmotter.vks_clusters c ON c.id=r.cluster_id
JOIN vmotter.vks_reclaimed_cluster_workers reclaimed ON reclaimed.cluster_id=c.id
JOIN vmotter.vks_cluster_operations op ON op.cluster_id=c.id AND op.generation=c.generation
JOIN vmotter.edge_policy e ON e.id
WHERE c.kind='managed' AND h.state='quarantined' AND op.kind='delete' AND op.state IN ('queued','running')
  AND op.credentials_retired_at IS NOT NULL AND op.master_quarantined_at IS NOT NULL
  AND op.backup_verified_at IS NOT NULL AND op.backup_evidence IS NOT NULL
  AND ((c.api_hostname IS NULL AND c.api_tls_generation IS NULL)
       OR (c.api_hostname IS NOT NULL AND c.api_tls_generation=c.generation-1
           AND op.api_drain_edge_generation=e.generation
           AND op.api_drained_at>=clock_timestamp()-interval '45 seconds'));

CREATE OR REPLACE FUNCTION vmotter.return_reimaged_vks_host(
    target_host uuid, expected_revision bigint, expected_operation uuid,
    replacement_machine uuid,replacement_key text,actor uuid,reimage_reference text
) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
    host record;
    new_revision bigint;
BEGIN
    -- Serialize release with quota allocation before locking cluster and host.
    PERFORM 1 FROM vmotter.vks_quota_policies p WHERE p.scope='global' AND p.target='' FOR UPDATE;
    IF NOT FOUND THEN RAISE EXCEPTION 'VKS quota is missing'; END IF;
    PERFORM 1 FROM vmotter.vks_clusters c
    JOIN vmotter.vks_cluster_operations op ON op.cluster_id=c.id
    WHERE op.id=expected_operation FOR UPDATE OF c;
    PERFORM 1 FROM vmotter.vks_control_plane_hosts h WHERE h.id=target_host FOR UPDATE;

    SELECT * INTO host FROM vmotter.vks_returnable_master_hosts h
    WHERE h.host_id=target_host AND h.revision=expected_revision AND h.operation_id=expected_operation
      AND NOT EXISTS (SELECT 1 FROM vmotter.vks_internal_master_vms vm WHERE vm.host_id=target_host);
    IF NOT FOUND OR replacement_machine IS NULL OR replacement_machine=host.machine_id
       OR replacement_machine='00000000-0000-0000-0000-000000000000'
       OR replacement_key IS NULL OR replacement_key=host.host_key_fingerprint THEN
        RAISE EXCEPTION 'VKS Master replacement is stale or incomplete' USING ERRCODE='P7402';
    END IF;

    INSERT INTO vmotter.vks_control_plane_reimages(
        operation_id,host_id,previous_revision,previous_machine_id,previous_host_key_fingerprint,
        replacement_machine_id,replacement_host_key_fingerprint,verified_by,reference)
    VALUES (expected_operation,target_host,expected_revision,host.machine_id,host.host_key_fingerprint,
        replacement_machine,replacement_key,actor,reimage_reference);

    UPDATE vmotter.vks_control_plane_hosts h
    SET machine_id=replacement_machine,host_key_fingerprint=replacement_key,revision=h.revision+1,
        state='eligible',verified_by=actor,verified_at=clock_timestamp(),verification_reference=reimage_reference
    WHERE h.id=target_host RETURNING h.revision INTO new_revision;
    INSERT INTO vmotter.vks_control_plane_host_events(host_id,revision,state,actor_id,reference)
    VALUES (target_host,new_revision,'eligible',actor,reimage_reference);

    DELETE FROM vmotter.vks_control_plane_reservations r WHERE r.host_id=target_host AND r.cluster_id=host.cluster_id;
    DELETE FROM vmotter.vks_cluster_placements p WHERE p.cluster_id=host.cluster_id;
    DELETE FROM vmotter.vks_quota_claims q WHERE q.cluster_id=host.cluster_id;
    UPDATE vmotter.vks_clusters c SET observed_state='absent' WHERE c.id=host.cluster_id;
    UPDATE vmotter.vks_cluster_operations op
    SET state='succeeded',phase='complete',updated_at=clock_timestamp(),lease_token=NULL,lease_until=NULL
    WHERE op.id=expected_operation;
    RETURN new_revision;
END;
$$;
-- vmotter-query: postgresql/091_vks_worker_retirement_observation.sql
ALTER TABLE vmotter.vks_worker_retirements
    ADD COLUMN IF NOT EXISTS node_checked_at timestamptz;

CREATE OR REPLACE VIEW vmotter.vks_worker_retirement_observations AS
SELECT r.id AS reservation_id,j.id AS job_id,b.port_id,t.requested_at,t.node_checked_at,
    jsonb_build_object(
        'operation_id',op.id,'cluster_id',c.id,'project_id',c.project_id,
        'generation',scope.installation_generation,'vpc_id',c.vpc_id,'host_id',h.id,'machine_id',h.machine_id,
        'management_address',host(h.management_address),'host_key_fingerprint',h.host_key_fingerprint,
        'kubernetes_version',c.kubernetes_version,'host_revision',h.revision,'phase','verify','mode','apply','attempt',op.attempts,
        'retirement',jsonb_build_object('action','observe','node',j.name,'vm_id',b.vm_id,
            'node_uid',r.node_uid,'subnet_id',g.subnet_id,'ca_fingerprint',c.control_plane_ca_fingerprint,
            'join_token_id',r.join_token_id) || CASE WHEN scope.deletion_id IS NULL THEN '{}'::jsonb ELSE
            jsonb_build_object('cluster_deletion',jsonb_build_object('id',scope.deletion_id,'generation',scope.generation)) END
    ) AS work
FROM vmotter.vks_worker_retirements t
JOIN vmotter.vks_worker_reservations r ON r.id=t.reservation_id
JOIN vmotter.vks_worker_groups g ON g.id=r.group_id AND g.project_id=r.project_id AND g.cluster_id=t.cluster_id
JOIN vmotter.vks_clusters c ON c.id=g.cluster_id AND c.project_id=g.project_id AND c.generation=t.cluster_generation
JOIN vmotter.vks_worker_retirement_scope scope ON scope.cluster_id=c.id AND scope.generation=c.generation
JOIN vmotter.vks_cluster_operations op ON op.cluster_id=c.id AND op.generation=scope.installation_generation
    AND op.kind='create' AND op.state='succeeded'
JOIN vmotter.vks_control_plane_reservations master ON master.cluster_id=c.id
JOIN vmotter.vks_control_plane_hosts h ON h.id=master.host_id AND h.state='eligible' AND h.revision=op.execution_host_revision
JOIN vmotter.jobs j ON j.managed_vks_worker_id=r.id AND j.id=r.id AND j.project_id=r.project_id
JOIN vmotter.network_ports p ON p.id=r.port_id AND p.id=j.network_port_id AND p.subnet_id=g.subnet_id
JOIN vmotter.network_port_bindings b ON b.port_id=p.id AND b.host_id=r.fleet_host_id AND b.vm_id::text=j.result->>'id'
WHERE t.phase IN ('awaiting_drain','inspect_vm') AND (r.node_uid IS NULL OR r.join_token_id IS NOT NULL)
  AND j.status='succeeded' AND j.deletion_state IS NULL
  AND r.state IN ('joining','ready','reclaiming','failed')
  AND p.withdrawn_at IS NULL AND p.released_at IS NULL AND c.control_plane_ca_fingerprint IS NOT NULL
  AND j.worker_node_uid IS NOT DISTINCT FROM r.node_uid::text
  AND ((b.cluster_id IS NULL AND b.node_uid IS NULL AND r.node_uid IS NULL)
       OR (b.cluster_id=c.id::text AND b.node_uid=r.node_uid));

CREATE OR REPLACE FUNCTION vmotter.record_vks_retiring_node(
    reservation uuid, expected_work jsonb, observed_node uuid
) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
    target record;
BEGIN
    PERFORM 1 FROM vmotter.vks_clusters c
    JOIN vmotter.vks_worker_retirements t ON t.cluster_id=c.id AND t.cluster_generation=c.generation
    WHERE t.reservation_id=reservation FOR UPDATE OF c;
    PERFORM 1 FROM vmotter.vks_worker_retirements t
    JOIN vmotter.vks_worker_reservations r ON r.id=t.reservation_id
    JOIN vmotter.jobs j ON j.managed_vks_worker_id=r.id
    JOIN vmotter.network_ports p ON p.id=r.port_id
    JOIN vmotter.network_port_bindings b ON b.port_id=p.id
    WHERE t.reservation_id=reservation FOR UPDATE OF t,r,j,p,b;

    SELECT * INTO target FROM vmotter.vks_worker_retirement_observations w
    WHERE w.reservation_id=reservation AND w.work=expected_work;
    IF NOT FOUND THEN RETURN false; END IF;
    IF observed_node IS NULL THEN
        UPDATE vmotter.vks_worker_retirements t
        SET blocked_reason='worker_node_not_observed',node_checked_at=clock_timestamp()
        WHERE t.reservation_id=reservation;
        RETURN false;
    END IF;
    IF observed_node='00000000-0000-0000-0000-000000000000'::uuid OR (
        expected_work#>>'{retirement,node_uid}' IS NOT NULL
        AND expected_work#>>'{retirement,node_uid}'<>observed_node::text
    ) THEN RETURN false; END IF;

    UPDATE vmotter.vks_worker_reservations r SET node_uid=observed_node,join_token_id=NULL
    WHERE r.id=reservation;
    UPDATE vmotter.network_port_bindings b SET node_uid=observed_node,cluster_id=expected_work->>'cluster_id'
    WHERE b.port_id=target.port_id;
    UPDATE vmotter.jobs j SET worker_node_uid=observed_node::text,worker_node_ready=false WHERE j.id=target.job_id;
    UPDATE vmotter.vks_worker_retirements t
    SET phase='awaiting_drain',blocked_reason=NULL,node_checked_at=clock_timestamp(),updated_at=clock_timestamp()
    WHERE t.reservation_id=reservation;
    RETURN true;
END;
$$;
-- vmotter-query: postgresql/092_vks_web_hostname.sql
ALTER TABLE vmotter.vks_clusters
    ADD COLUMN IF NOT EXISTS web_hostname text UNIQUE
        CHECK (web_hostname IS NULL OR (
            kind='managed' AND length(web_hostname)<=253
            AND web_hostname LIKE 'vks-'||replace(id::text,'-','')||'.%'
        ));
-- vmotter-query: postgresql/093_vks_web_targets.sql
ALTER TABLE vmotter.vks_clusters ADD COLUMN IF NOT EXISTS web_checked_at timestamptz;

CREATE TABLE IF NOT EXISTS vmotter.vks_web_targets (
    port_id uuid PRIMARY KEY REFERENCES vmotter.network_ports(id),
    cluster_id uuid NOT NULL REFERENCES vmotter.vks_clusters(id),
    generation bigint NOT NULL,
    vm_id uuid NOT NULL,
    node_uid uuid NOT NULL,
    node_port integer NOT NULL CHECK (node_port BETWEEN 30000 AND 32767),
    observed_until bigint NOT NULL,
    bridge_until bigint NOT NULL DEFAULT 0
);

CREATE OR REPLACE VIEW vmotter.vks_web_inventory AS
SELECT c.id AS cluster_id,c.generation,c.web_hostname,g.subnet_id,p.id AS port_id,
       p.address,b.vm_id,b.node_uid,b.tap,lease.expires_at
FROM vmotter.vks_clusters c
JOIN vmotter.vks_control_plane_reservations master ON master.cluster_id=c.id
JOIN vmotter.vks_control_plane_hosts host ON host.id=master.host_id AND host.state='eligible'
JOIN vmotter.vks_cluster_operations op ON op.cluster_id=c.id AND op.generation=c.generation
 AND op.kind='create' AND op.state='succeeded' AND op.execution_host_revision=host.revision
JOIN vmotter.vks_worker_groups g ON g.cluster_id=c.id AND g.project_id=c.project_id
JOIN vmotter.vks_worker_reservations r ON r.group_id=g.id AND r.project_id=g.project_id
JOIN vmotter.network_ports p ON p.id=r.port_id AND p.subnet_id=g.subnet_id
JOIN vmotter.network_port_bindings b ON b.port_id=p.id AND b.host_id=r.fleet_host_id
  AND b.cluster_id=c.id::text AND b.node_uid=r.node_uid
JOIN vmotter.jobs j ON j.managed_vks_worker_id=r.id AND j.project_id=r.project_id AND j.network_port_id=p.id
  AND j.result->>'id'=b.vm_id::text AND j.worker_node_uid=b.node_uid::text
JOIN vmotter.active_edge_leases lease ON lease.port_id=p.id
WHERE c.desired_state='present' AND c.observed_state='ready' AND c.web_hostname IS NOT NULL
  AND r.state='ready' AND j.status='succeeded' AND j.deletion_state IS NULL
  AND g.retired_at IS NULL AND p.released_at IS NULL AND p.withdrawn_at IS NULL
  AND NOT EXISTS (SELECT 1 FROM vmotter.vks_worker_retirements t WHERE t.reservation_id=r.id);
-- vmotter-query: postgresql/094_vks_never_joined_worker.sql
-- Reservations seen by an older controller have unknown join history.
ALTER TABLE vmotter.vks_worker_reservations
    ADD COLUMN IF NOT EXISTS join_may_have_started boolean NOT NULL DEFAULT true;
ALTER TABLE vmotter.vks_worker_reservations ALTER COLUMN join_may_have_started SET DEFAULT false;

CREATE OR REPLACE FUNCTION vmotter.remember_vks_worker_join_intent()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP='UPDATE' AND OLD.join_may_have_started THEN
        NEW.join_may_have_started := true;
    END IF;
    IF NEW.join_token_id IS NOT NULL OR NEW.node_uid IS NOT NULL THEN
        NEW.join_may_have_started := true;
    END IF;
    RETURN NEW;
END;
$$;

DROP TRIGGER IF EXISTS remember_vks_worker_join_intent ON vmotter.vks_worker_reservations;
CREATE TRIGGER remember_vks_worker_join_intent
    BEFORE INSERT OR UPDATE OF join_token_id,node_uid,join_may_have_started ON vmotter.vks_worker_reservations
    FOR EACH ROW EXECUTE FUNCTION vmotter.remember_vks_worker_join_intent();

CREATE OR REPLACE VIEW vmotter.ready_vks_worker_deletions AS
SELECT j.id,j.created_at
FROM vmotter.jobs j
JOIN vmotter.vks_worker_reservations r ON r.id=j.managed_vks_worker_id AND r.project_id=j.project_id
JOIN vmotter.vks_worker_retirements t ON t.reservation_id=r.id AND t.phase='awaiting_drain'
JOIN vmotter.vks_worker_retirement_scope c ON c.cluster_id=t.cluster_id AND c.generation=t.cluster_generation
JOIN vmotter.network_ports p ON p.id=r.port_id AND p.id=j.network_port_id
CROSS JOIN vmotter.edge_policy e
LEFT JOIN vmotter.gateway_applied gateway ON gateway.id AND gateway.generation=e.generation
WHERE e.id AND j.status='succeeded' AND j.deletion_edge_generation IS NOT NULL
  AND (j.deletion_state IN ('queued','running')
       OR (j.deletion_state='failed' AND j.last_finished_at<now()-interval '60 seconds'))
  AND r.join_token_id IS NULL AND (r.node_uid IS NOT NULL OR NOT r.join_may_have_started)
  AND (
      (p.withdrawn_at IS NOT NULL AND t.node_drained_at IS NOT NULL AND t.vm_removed_at IS NOT NULL AND t.node_removed_at IS NOT NULL
       AND NOT EXISTS (SELECT 1 FROM vmotter.network_port_bindings b WHERE b.port_id=p.id))
      OR
      (p.withdrawn_at IS NULL AND e.generation>=j.deletion_edge_generation AND e.status->>'applied'='true'
       AND p.id=ANY(gateway.drained_ports) AND gateway.complete_until>extract(epoch FROM clock_timestamp())
       AND NOT EXISTS (
           SELECT 1 FROM jsonb_each(gateway.routes) AS route
           CROSS JOIN LATERAL jsonb_array_elements_text(route.value->'targets') AS target(socket)
           WHERE split_part(target.socket,':',1)=host(p.address)
       ))
  );
-- vmotter-query: postgresql/095_vks_vacant_failure.sql
CREATE OR REPLACE VIEW vmotter.vks_vacant_worker_candidates AS
SELECT r.id AS reservation_id,j.host AS worker,j.worker_name,t.cluster_generation,t.node_checked_at,
       p.id AS port_id,p.subnet_id,p.mac::text AS mac,r.fleet_host_id
FROM vmotter.vks_worker_retirements t
JOIN vmotter.vks_worker_retirement_scope scope ON scope.cluster_id=t.cluster_id AND scope.generation=t.cluster_generation
JOIN vmotter.vks_worker_reservations r ON r.id=t.reservation_id
JOIN vmotter.vks_worker_groups g ON g.id=r.group_id AND g.project_id=r.project_id AND g.cluster_id=t.cluster_id
JOIN vmotter.jobs j ON j.managed_vks_worker_id=r.id AND j.id=r.id AND j.project_id=r.project_id
JOIN vmotter.fleet_hosts h ON h.id=r.fleet_host_id AND h.worker_name=j.host
JOIN vmotter.network_ports p ON p.id=r.port_id AND p.id=j.network_port_id AND p.subnet_id=g.subnet_id
LEFT JOIN vmotter.network_port_bindings b ON b.port_id=p.id
WHERE t.phase='inspect_vm' AND r.state IN ('failed','reclaiming')
  AND NOT r.join_may_have_started AND r.node_uid IS NULL AND r.join_token_id IS NULL
  AND j.status='failed' AND j.result IS NULL AND j.deletion_state IS NULL AND j.worker_node_uid IS NULL
  AND j.worker_name='w-'||replace(r.id::text,'-','') AND p.released_at IS NULL AND p.withdrawn_at IS NULL
  AND (b.port_id IS NULL OR (b.host_id=r.fleet_host_id AND b.node_uid IS NULL AND b.cluster_id IS NULL));

CREATE OR REPLACE FUNCTION vmotter.record_vks_vacant_worker(
    reservation uuid, expected_worker text, expected_name text, expected_generation bigint
) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
    target record;
BEGIN
    PERFORM 1 FROM vmotter.vks_clusters c
    JOIN vmotter.vks_worker_retirements t ON t.cluster_id=c.id AND t.cluster_generation=c.generation
    WHERE t.reservation_id=reservation FOR UPDATE OF c;
    SELECT p.id AS port_id,p.edge_withdrawal_required INTO target
    FROM vmotter.vks_vacant_worker_candidates candidate
    JOIN vmotter.vks_worker_retirements t USING(reservation_id)
    JOIN vmotter.vks_worker_reservations r ON r.id=candidate.reservation_id
    JOIN vmotter.jobs j ON j.id=r.id
    JOIN vmotter.network_ports p ON p.id=r.port_id
    WHERE candidate.reservation_id=reservation AND candidate.worker=expected_worker
      AND candidate.worker_name=expected_name AND candidate.cluster_generation=expected_generation
      AND NOT EXISTS (SELECT 1 FROM vmotter.network_port_bindings b WHERE b.port_id=p.id)
    FOR UPDATE OF t,r,j,p;
    IF NOT FOUND THEN RETURN false; END IF;

    PERFORM set_config('vmotter.vks_vm_dispatch',reservation::text,true);
    UPDATE vmotter.jobs SET deletion_state='deleted',last_finished_at=clock_timestamp() WHERE id=reservation;
    UPDATE vmotter.vks_worker_reservations SET state=CASE WHEN target.edge_withdrawal_required
        THEN 'reclaiming' ELSE 'released' END WHERE id=reservation;
    UPDATE vmotter.vks_worker_retirements t
    SET phase=CASE WHEN target.edge_withdrawal_required THEN 'awaiting_port' ELSE 'released' END,
        blocked_reason=NULL,updated_at=clock_timestamp()
    WHERE t.reservation_id=reservation;
    UPDATE vmotter.network_ports SET withdrawn_at=clock_timestamp(),
        released_at=CASE WHEN target.edge_withdrawal_required THEN NULL ELSE clock_timestamp() END
    WHERE id=target.port_id;
    RETURN true;
END;
$$;

CREATE OR REPLACE FUNCTION vmotter.adopt_vks_failed_worker(
    reservation uuid, expected_worker text, expected_name text, expected_generation bigint,
    discovered_vm uuid, actual_bridge text, actual_tap text, expected_mac text
) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
    target record;
BEGIN
    PERFORM 1 FROM vmotter.vks_clusters c
    JOIN vmotter.vks_worker_retirements t ON t.cluster_id=c.id AND t.cluster_generation=c.generation
    WHERE t.reservation_id=reservation FOR UPDATE OF c;
    SELECT candidate.* INTO target FROM vmotter.vks_vacant_worker_candidates candidate
    JOIN vmotter.vks_worker_retirements t USING(reservation_id)
    JOIN vmotter.vks_worker_reservations r ON r.id=candidate.reservation_id
    JOIN vmotter.jobs j ON j.id=r.id
    JOIN vmotter.network_ports p ON p.id=r.port_id
    WHERE candidate.reservation_id=reservation AND candidate.worker=expected_worker
      AND candidate.worker_name=expected_name AND candidate.cluster_generation=expected_generation
      AND candidate.mac=expected_mac
    FOR UPDATE OF t,r,j,p;
    IF NOT FOUND OR discovered_vm IS NULL OR discovered_vm='00000000-0000-0000-0000-000000000000'
       OR actual_bridge !~ '^vmo_[a-zA-Z0-9_]{1,11}$'
       OR actual_tap<>'vmp_'||left(replace(target.port_id::text,'-',''),11) THEN
        RETURN false;
    END IF;

    INSERT INTO vmotter.network_port_bindings(port_id,host_id,vm_id,bridge,tap)
    VALUES (target.port_id,target.fleet_host_id,discovered_vm,actual_bridge,actual_tap)
    ON CONFLICT (port_id) DO UPDATE SET tap=excluded.tap
    WHERE vmotter.network_port_bindings.host_id=excluded.host_id
      AND vmotter.network_port_bindings.vm_id=excluded.vm_id
      AND vmotter.network_port_bindings.bridge=excluded.bridge
      AND vmotter.network_port_bindings.tap=excluded.tap
      AND vmotter.network_port_bindings.node_uid IS NULL AND vmotter.network_port_bindings.cluster_id IS NULL;
    IF NOT FOUND THEN RETURN false; END IF;
    PERFORM set_config('vmotter.vks_vm_dispatch',reservation::text,true);
    UPDATE vmotter.jobs SET status='succeeded',result=jsonb_build_object('id',discovered_vm,'private_mac',expected_mac),
        last_finished_at=clock_timestamp()
    WHERE id=reservation;
    UPDATE vmotter.vks_worker_reservations SET state='reclaiming' WHERE id=reservation;
    UPDATE vmotter.vks_worker_retirements t SET phase='awaiting_drain',blocked_reason=NULL,updated_at=clock_timestamp()
    WHERE t.reservation_id=reservation;
    RETURN true;
END;
$$;
-- vmotter-query: postgresql/096_vks_internal_master_vm.sql
CREATE TABLE IF NOT EXISTS vmotter.vks_internal_master_vms (
    host_id uuid PRIMARY KEY REFERENCES vmotter.vks_control_plane_hosts(id),
    job_id uuid NOT NULL UNIQUE REFERENCES vmotter.jobs(id),
    vm_id uuid NOT NULL UNIQUE,
    port_id uuid NOT NULL UNIQUE REFERENCES vmotter.network_ports(id),
    edge_checked_at timestamptz,
    retired_at timestamptz
);

ALTER TABLE vmotter.vks_control_plane_hosts ADD COLUMN IF NOT EXISTS retired_at timestamptz;
ALTER TABLE vmotter.vks_control_plane_hosts DROP CONSTRAINT IF EXISTS vks_control_plane_hosts_management_address_key;
CREATE UNIQUE INDEX IF NOT EXISTS vks_control_plane_active_management_address
    ON vmotter.vks_control_plane_hosts(management_address) WHERE retired_at IS NULL;

CREATE OR REPLACE FUNCTION vmotter.bind_vks_internal_master(target_host uuid, vm_job uuid)
RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
    target record;
BEGIN
    SELECT j.id,(j.result->>'id')::uuid AS vm_id,p.id AS port_id INTO target
    FROM vmotter.vks_control_plane_hosts h
    JOIN vmotter.jobs j ON j.id=vm_job
    JOIN vmotter.network_ports p ON p.id=j.network_port_id AND p.address=h.management_address
    JOIN vmotter.network_port_bindings b ON b.port_id=p.id AND b.vm_id::text=j.result->>'id'
    JOIN vmotter.fleet_hosts fleet ON fleet.id=b.host_id AND fleet.worker_name=j.host
    JOIN vmotter.subnets s ON s.id=p.subnet_id
    JOIN vmotter.vpcs v ON v.id=s.vpc_id AND v.project_id=j.project_id
    WHERE h.id=target_host AND h.state='registered' AND j.project_id='default'
      AND j.internal_only AND j.status='succeeded' AND j.deletion_state IS NULL
      AND j.managed_vks_worker_id IS NULL AND j.worker_group_id IS NULL AND j.worker_release_id IS NULL
      AND j.monitoring_slot IS NULL AND p.withdrawn_at IS NULL AND p.released_at IS NULL
    FOR UPDATE OF h,j,p,b;
    IF NOT FOUND THEN RETURN false; END IF;
    INSERT INTO vmotter.vks_internal_master_vms(host_id,job_id,vm_id,port_id)
    VALUES (target_host,target.id,target.vm_id,target.port_id);
    RETURN true;
END;
$$;

CREATE OR REPLACE FUNCTION vmotter.protect_vks_internal_master_vm()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.deletion_state IS DISTINCT FROM NEW.deletion_state
       AND NEW.deletion_state='queued' AND OLD.deletion_state IS DISTINCT FROM 'running'
       AND EXISTS (SELECT 1 FROM vmotter.vks_internal_master_vms vm WHERE vm.job_id=OLD.id)
       AND current_setting('vmotter.vks_master_retirement',true) IS DISTINCT FROM OLD.id::text THEN
        RAISE EXCEPTION 'Retire this VM through its VKS control plane' USING ERRCODE='P7402';
    END IF;
    RETURN NEW;
END;
$$;

DROP TRIGGER IF EXISTS protect_vks_internal_master_vm ON vmotter.jobs;
CREATE TRIGGER protect_vks_internal_master_vm BEFORE UPDATE OF deletion_state ON vmotter.jobs
    FOR EACH ROW EXECUTE FUNCTION vmotter.protect_vks_internal_master_vm();

CREATE OR REPLACE VIEW vmotter.vks_internal_master_retirements AS
SELECT ready.host_id,ready.revision,ready.cluster_id,ready.operation_id,vm.job_id,vm.vm_id,vm.port_id,
       j.deletion_state,p.released_at,host(p.address) AS address
FROM vmotter.vks_returnable_master_hosts ready
JOIN vmotter.vks_internal_master_vms vm ON vm.host_id=ready.host_id AND vm.retired_at IS NULL
JOIN vmotter.jobs j ON j.id=vm.job_id AND j.result->>'id'=vm.vm_id::text AND j.network_port_id=vm.port_id
JOIN vmotter.network_ports p ON p.id=vm.port_id
WHERE j.status='succeeded' AND (j.deletion_state='deleted' OR j.deletion_state IN ('queued','running')
      OR (j.deletion_state='failed' AND j.last_finished_at<now()-interval '1 minute')
      OR (j.deletion_state IS NULL AND EXISTS (
          SELECT 1 FROM vmotter.network_port_bindings b WHERE b.port_id=p.id AND b.vm_id=vm.vm_id
      )));

CREATE OR REPLACE VIEW vmotter.ready_vks_internal_master_deletions AS
SELECT j.id,j.created_at
FROM vmotter.vks_internal_master_retirements r
JOIN vmotter.jobs j ON j.id=r.job_id
JOIN vmotter.network_ports p ON p.id=r.port_id
JOIN vmotter.edge_policy e ON e.id
LEFT JOIN vmotter.gateway_applied gateway ON gateway.id AND gateway.generation=e.generation
WHERE j.deletion_state IN ('queued','running') AND (
    (p.withdrawn_at IS NOT NULL AND NOT EXISTS (SELECT 1 FROM vmotter.network_port_bindings b WHERE b.port_id=p.id))
    OR (e.generation>=j.deletion_edge_generation AND e.status->>'applied'='true'
        AND p.id=ANY(gateway.drained_ports) AND gateway.complete_until>extract(epoch FROM clock_timestamp())
        AND NOT EXISTS (
            SELECT 1 FROM jsonb_each(gateway.routes) AS route
            CROSS JOIN LATERAL jsonb_array_elements_text(route.value->'targets') AS target(socket)
            WHERE split_part(target.socket,':',1)=host(p.address)
        ))
);

CREATE OR REPLACE FUNCTION vmotter.finish_vks_internal_master_retirement(target_host uuid)
RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
    target record;
BEGIN
    PERFORM 1 FROM vmotter.vks_quota_policies p WHERE p.scope='global' AND p.target='' FOR UPDATE;
    IF NOT FOUND THEN RETURN false; END IF;
    SELECT * INTO target FROM vmotter.vks_internal_master_retirements r
    WHERE r.host_id=target_host AND r.deletion_state='deleted' AND r.released_at IS NOT NULL;
    IF NOT FOUND THEN RETURN false; END IF;
    PERFORM 1 FROM vmotter.vks_clusters c WHERE c.id=target.cluster_id FOR UPDATE;
    UPDATE vmotter.vks_internal_master_vms vm SET retired_at=clock_timestamp()
    WHERE vm.host_id=target_host AND vm.retired_at IS NULL;
    IF NOT FOUND THEN RETURN false; END IF;
    UPDATE vmotter.vks_control_plane_hosts SET retired_at=clock_timestamp() WHERE id=target_host;

    DELETE FROM vmotter.vks_control_plane_reservations r WHERE r.host_id=target_host AND r.cluster_id=target.cluster_id;
    DELETE FROM vmotter.vks_cluster_placements p WHERE p.cluster_id=target.cluster_id;
    DELETE FROM vmotter.vks_quota_claims q WHERE q.cluster_id=target.cluster_id;
    UPDATE vmotter.vks_clusters c SET observed_state='absent' WHERE c.id=target.cluster_id;
    UPDATE vmotter.vks_cluster_operations op
    SET state='succeeded',phase='complete',updated_at=clock_timestamp(),lease_token=NULL,lease_until=NULL
    WHERE op.id=target.operation_id;
    RETURN true;
END;
$$;
-- vmotter-query: postgresql/097_vks_preflight_retry.sql
CREATE TABLE IF NOT EXISTS vmotter.vks_preflight_retry_events (
    operation_id uuid NOT NULL REFERENCES vmotter.vks_cluster_operations(id),
    failed_attempt integer NOT NULL CHECK (failed_attempt>0),
    actor_user_id uuid NOT NULL REFERENCES vmotter.users(id),
    requested_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (operation_id,failed_attempt)
);

CREATE OR REPLACE FUNCTION vmotter.retry_vks_preflight(
    actor uuid, project text, cluster uuid, operation uuid, expected_generation bigint, expected_attempt integer
) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
    target record;
BEGIN
    PERFORM 1 FROM vmotter.users u JOIN vmotter.project_members m ON m.user_id=u.id
    WHERE u.id=actor AND u.enabled AND m.project_id=project AND m.role='operator' FOR SHARE OF u,m;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'VKS requires an active project operator' USING ERRCODE='42501';
    END IF;

    SELECT o.attempts,o.state,o.phase,c.observed_state INTO target
    FROM vmotter.vks_cluster_operations o
    JOIN vmotter.vks_clusters c ON c.id=o.cluster_id AND c.project_id=o.project_id
    JOIN vmotter.vks_control_plane_reservations r ON r.cluster_id=c.id
    JOIN vmotter.vks_control_plane_hosts h ON h.id=r.host_id
    WHERE o.id=operation AND o.cluster_id=cluster AND o.project_id=project AND o.generation=expected_generation
      AND c.generation=o.generation AND c.kind='managed' AND c.desired_state='present'
      AND o.kind='create' AND h.state='eligible'
      AND h.revision=o.execution_host_revision
    FOR UPDATE OF o,c,h;
    IF NOT FOUND THEN
        RETURN false;
    END IF;

    IF EXISTS (
        SELECT 1 FROM vmotter.vks_preflight_retry_events e
        WHERE e.operation_id=operation AND e.failed_attempt=expected_attempt
    ) THEN
        RETURN true;
    END IF;
    IF target.state<>'failed' OR target.phase<>'preflight' OR target.observed_state<>'degraded'
       OR expected_attempt IS DISTINCT FROM target.attempts
       OR NOT EXISTS (
            SELECT 1 FROM vmotter.vks_operation_attempts a
            WHERE a.operation_id=operation AND a.attempt=target.attempts AND a.result='blocked'
       ) THEN
        RETURN false;
    END IF;

    INSERT INTO vmotter.vks_preflight_retry_events(operation_id,failed_attempt,actor_user_id)
    VALUES (operation,target.attempts,actor);
    UPDATE vmotter.vks_cluster_operations
    SET state='queued',failure_code=NULL,retry_after=now(),updated_at=now()
    WHERE id=operation;
    UPDATE vmotter.vks_clusters SET observed_state='provisioning' WHERE id=cluster;
    RETURN true;
END;
$$;
-- vmotter-query: postgresql/098_vks_legacy_retirement_scheduler.sql
ALTER TABLE vmotter.worker_group ADD COLUMN IF NOT EXISTS retirement_checked_at timestamptz;
-- vmotter-query: postgresql/099_vks_node_observations.sql
ALTER TABLE vmotter.vks_clusters ADD COLUMN IF NOT EXISTS nodes_checked_at timestamptz;

CREATE TABLE IF NOT EXISTS vmotter.vks_node_observations (
    cluster_id uuid PRIMARY KEY REFERENCES vmotter.vks_clusters(id),
    generation bigint NOT NULL CHECK (generation>0),
    checked_at timestamptz NOT NULL,
    nodes jsonb NOT NULL CHECK (jsonb_typeof(nodes)='array' AND jsonb_array_length(nodes)<=64)
);
-- vmotter-query: postgresql/100_vks_credential_reconciliation.sql
ALTER TABLE vmotter.vks_api_credentials ADD COLUMN IF NOT EXISTS revocation_checked_at timestamptz;

CREATE INDEX IF NOT EXISTS vks_api_active_credentials
    ON vmotter.vks_api_credentials (revocation_checked_at,expires_at,id) WHERE state='issued';
-- vmotter-query: postgresql/101_vks_control_plane_patches.sql
CREATE TABLE IF NOT EXISTS vmotter.vks_control_plane_patches (
    id uuid PRIMARY KEY,
    cluster_id uuid NOT NULL REFERENCES vmotter.vks_clusters(id),
    actor_id uuid NOT NULL REFERENCES vmotter.users(id),
    generation bigint NOT NULL,
    host_id uuid NOT NULL REFERENCES vmotter.vks_control_plane_hosts(id),
    host_revision bigint NOT NULL,
    source_version text NOT NULL,
    target_version text NOT NULL,
    run_at timestamptz NOT NULL,
    state text NOT NULL DEFAULT 'queued' CHECK (state IN ('queued','backing_up','prepared','inspecting','succeeded','cancelled')),
    next_check timestamptz NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now(),
    backup jsonb
);
CREATE UNIQUE INDEX IF NOT EXISTS vks_one_control_plane_patch ON vmotter.vks_control_plane_patches(cluster_id)
WHERE state IN ('queued','backing_up','prepared','inspecting');

CREATE OR REPLACE FUNCTION vmotter.guard_vks_patch_lifecycle()
RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE target uuid;
BEGIN
    IF TG_TABLE_NAME='vks_clusters' THEN
        IF (NEW.desired_state,NEW.generation) IS NOT DISTINCT FROM (OLD.desired_state,OLD.generation) THEN
            RETURN NEW;
        END IF;
        target := NEW.id;
    ELSE
        target := NEW.cluster_id;
    END IF;
    IF EXISTS (SELECT 1 FROM vmotter.vks_control_plane_patches WHERE cluster_id=target AND state IN ('backing_up','prepared','inspecting')) THEN
        RAISE EXCEPTION 'A VKS control plane patch is active' USING ERRCODE='P7402';
    END IF;
    IF TG_TABLE_NAME='vks_clusters' THEN
        IF NEW.desired_state='absent' THEN
            UPDATE vmotter.vks_control_plane_patches SET state='cancelled',updated_at=now()
            WHERE cluster_id=target AND state='queued';
        END IF;
    END IF;
    RETURN NEW;
END;
$$;
DROP TRIGGER IF EXISTS guard_vks_patch_lifecycle ON vmotter.vks_clusters;
CREATE TRIGGER guard_vks_patch_lifecycle BEFORE UPDATE OF desired_state,generation ON vmotter.vks_clusters
FOR EACH ROW EXECUTE FUNCTION vmotter.guard_vks_patch_lifecycle();
DROP TRIGGER IF EXISTS guard_vks_patch_groups ON vmotter.vks_worker_groups;
CREATE TRIGGER guard_vks_patch_groups BEFORE INSERT OR UPDATE OF desired_count,retirement_requested_at
ON vmotter.vks_worker_groups FOR EACH ROW EXECUTE FUNCTION vmotter.guard_vks_patch_lifecycle();
-- vmotter-query: postgresql/102_managed_vks_worker_rollouts.sql
CREATE TABLE IF NOT EXISTS vmotter.vks_managed_worker_rollouts (
    id uuid PRIMARY KEY,
    cluster_id uuid NOT NULL REFERENCES vmotter.vks_clusters(id),
    group_id uuid NOT NULL REFERENCES vmotter.vks_worker_groups(id),
    actor_id uuid NOT NULL REFERENCES vmotter.users(id),
    generation bigint NOT NULL,
    group_revision bigint NOT NULL,
    release_id text NOT NULL REFERENCES vmotter.vks_worker_releases(id),
    template_id uuid NOT NULL REFERENCES vmotter.instance_templates(id),
    template_revision integer NOT NULL,
    victim uuid REFERENCES vmotter.vks_worker_reservations(id),
    replacement uuid REFERENCES vmotter.vks_worker_reservations(id),
    state text NOT NULL DEFAULT 'waiting' CHECK (state IN ('waiting','joining','draining','reverting','succeeded','failed','cancelled')),
    reason text,
    updated_at timestamptz NOT NULL DEFAULT now(),
    CHECK ((victim IS NULL)=(replacement IS NULL))
);
CREATE UNIQUE INDEX IF NOT EXISTS vks_one_managed_worker_rollout ON vmotter.vks_managed_worker_rollouts(cluster_id)
WHERE state IN ('waiting','joining','draining','reverting');

CREATE OR REPLACE FUNCTION vmotter.guard_managed_worker_rollout()
RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE active boolean;
BEGIN
    IF TG_TABLE_NAME='vks_clusters' THEN
        active := (NEW.desired_state,NEW.generation) IS DISTINCT FROM (OLD.desired_state,OLD.generation)
            AND EXISTS (SELECT 1 FROM vmotter.vks_managed_worker_rollouts w WHERE w.cluster_id=NEW.id
                AND w.state IN ('waiting','joining','draining','reverting'));
    ELSE
        active := EXISTS (SELECT 1 FROM vmotter.vks_managed_worker_rollouts w WHERE w.group_id=NEW.id
                AND w.state IN ('waiting','joining','draining','reverting'));
    END IF;
    IF active THEN
        RAISE EXCEPTION 'A managed VKS worker rollout is active' USING ERRCODE='P7402';
    END IF;
    RETURN NEW;
END;
$$;
DROP TRIGGER IF EXISTS vks_managed_worker_rollout_cluster_guard ON vmotter.vks_clusters;
CREATE TRIGGER vks_managed_worker_rollout_cluster_guard BEFORE UPDATE OF desired_state,generation ON vmotter.vks_clusters
FOR EACH ROW EXECUTE FUNCTION vmotter.guard_managed_worker_rollout();
DROP TRIGGER IF EXISTS vks_managed_worker_rollout_group_guard ON vmotter.vks_worker_groups;
CREATE TRIGGER vks_managed_worker_rollout_group_guard BEFORE UPDATE OF desired_count,retirement_requested_at
ON vmotter.vks_worker_groups FOR EACH ROW EXECUTE FUNCTION vmotter.guard_managed_worker_rollout();

CREATE OR REPLACE FUNCTION vmotter.advance_managed_worker_rollout(allowed_subnets uuid[])
RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    work record;
    victim_id uuid;
    replacement_id uuid;
    surge_port uuid;
    confirmed bigint;
    budget record;
BEGIN
    PERFORM 1 FROM vmotter.vks_quota_policies WHERE scope='global' AND target='' FOR UPDATE;
    IF NOT FOUND THEN RETURN; END IF;
    SELECT w.*,g.project_id,g.subnet_id,g.desired_count,g.vcpus,g.memory_mib,g.root_disk_gib,g.data_disk_gib,
           c.kubernetes_version,c.observed_state
    INTO work
    FROM vmotter.vks_managed_worker_rollouts w
    JOIN vmotter.vks_clusters c ON c.id=w.cluster_id AND c.generation=w.generation AND c.desired_state='present'
    JOIN vmotter.vks_worker_groups g ON g.id=w.group_id AND g.cluster_id=c.id AND g.revision=w.group_revision
    WHERE w.state IN ('waiting','joining','draining','reverting') AND g.subnet_id=ANY(allowed_subnets)
    ORDER BY w.updated_at,w.id LIMIT 1 FOR UPDATE OF c,g,w SKIP LOCKED;
    IF NOT FOUND THEN RETURN; END IF;
    UPDATE vmotter.vks_managed_worker_rollouts SET updated_at=clock_timestamp() WHERE id=work.id;
    IF work.observed_state<>'ready' THEN RETURN; END IF;

    IF work.state='reverting' THEN
        IF EXISTS (SELECT 1 FROM vmotter.vks_worker_retirements WHERE reservation_id=work.replacement AND phase='released') THEN
            UPDATE vmotter.vks_managed_worker_rollouts SET state='failed',reason='replacement_failed' WHERE id=work.id;
        END IF;
        RETURN;
    END IF;
    IF work.state='draining' THEN
        IF EXISTS (SELECT 1 FROM vmotter.vks_worker_retirements WHERE reservation_id=work.victim AND phase='released') THEN
            UPDATE vmotter.vks_managed_worker_rollouts SET state='waiting',victim=NULL,replacement=NULL,reason=NULL WHERE id=work.id;
        END IF;
        RETURN;
    END IF;
    SELECT count(DISTINCT r.node_uid) INTO confirmed
    FROM vmotter.vks_worker_reservations r
    JOIN vmotter.vks_node_observations o ON o.cluster_id=work.cluster_id AND o.generation=work.generation
         AND o.checked_at>now()-interval '90 seconds'
    WHERE r.group_id=work.group_id AND r.state='ready'
      AND EXISTS (
        SELECT 1 FROM jsonb_to_recordset(o.nodes) AS n(uid uuid,ready boolean,master boolean)
        WHERE n.uid=r.node_uid AND n.ready AND NOT n.master
      );

    IF work.state='joining' THEN
        IF EXISTS (SELECT 1 FROM vmotter.vks_worker_reservations WHERE id=work.replacement AND state='failed') THEN
            INSERT INTO vmotter.vks_worker_retirements(reservation_id,cluster_id,cluster_generation,requested_by,phase)
            VALUES (work.replacement,work.cluster_id,work.generation,work.actor_id,'inspect_vm') ON CONFLICT DO NOTHING;
            UPDATE vmotter.vks_worker_reservations SET state='reclaiming' WHERE id=work.replacement AND state='failed';
            UPDATE vmotter.vks_managed_worker_rollouts SET state='reverting',reason='replacement_failed' WHERE id=work.id;
            RETURN;
        END IF;
        IF confirmed < work.desired_count::bigint+1 OR NOT EXISTS (
            SELECT 1 FROM vmotter.vks_worker_reservations r
            JOIN vmotter.vks_node_observations o ON o.cluster_id=work.cluster_id AND o.generation=work.generation
              AND o.checked_at>now()-interval '90 seconds'
            WHERE r.id=work.replacement AND r.state='ready' AND EXISTS (
                SELECT 1 FROM jsonb_to_recordset(o.nodes) AS n(uid uuid,ready boolean,master boolean)
                WHERE n.uid=r.node_uid AND n.ready AND NOT n.master
            )
        ) THEN
            UPDATE vmotter.vks_managed_worker_rollouts SET reason='replacement_not_confirmed' WHERE id=work.id;
            RETURN;
        END IF;
        INSERT INTO vmotter.vks_worker_retirements(reservation_id,cluster_id,cluster_generation,requested_by,phase)
        SELECT r.id,work.cluster_id,work.generation,work.actor_id,'awaiting_drain'
        FROM vmotter.vks_worker_reservations r WHERE r.id=work.victim AND r.state='ready' AND r.node_uid IS NOT NULL
        ON CONFLICT DO NOTHING;
        IF FOUND THEN
            UPDATE vmotter.vks_managed_worker_rollouts SET state='draining',reason=NULL WHERE id=work.id;
        END IF;
        RETURN;
    END IF;

    IF NOT EXISTS (
        SELECT 1 FROM vmotter.vks_worker_releases l JOIN vmotter.instance_templates t ON t.image=l.image
        WHERE l.id=work.release_id AND l.enabled AND l.kubernetes_version=work.kubernetes_version
          AND t.id=work.template_id AND t.revision=work.template_revision AND t.enabled
          AND (t.vcpus,t.memory_mib,t.root_disk_gib,t.data_disk_gib)=
              (work.vcpus,work.memory_mib,work.root_disk_gib,work.data_disk_gib)
    ) THEN
        UPDATE vmotter.vks_managed_worker_rollouts SET reason='release_changed' WHERE id=work.id;
        RETURN;
    END IF;
    SELECT r.id INTO victim_id FROM vmotter.vks_worker_reservations r
    WHERE r.group_id=work.group_id AND r.state<>'released' AND r.rollout_release_id IS DISTINCT FROM work.release_id
    ORDER BY r.created_at,r.id LIMIT 1 FOR UPDATE;
    IF NOT FOUND THEN
        UPDATE vmotter.vks_worker_groups SET release_id=work.release_id,template_id=work.template_id,
            template_revision=work.template_revision,revision=revision+1 WHERE id=work.group_id;
        UPDATE vmotter.vks_managed_worker_rollouts SET state='succeeded',reason=NULL WHERE id=work.id;
        RETURN;
    END IF;
    IF confirmed < work.desired_count OR EXISTS (
       SELECT 1 FROM vmotter.vks_worker_reservations r WHERE r.group_id=work.group_id AND r.state NOT IN ('ready','released')
    ) THEN
        UPDATE vmotter.vks_managed_worker_rollouts SET reason='workers_not_confirmed' WHERE id=work.id;
        RETURN;
    END IF;
    PERFORM 1 FROM vmotter.projects WHERE id=work.project_id FOR UPDATE;
    SELECT q.vm_limit,q.vcpu_limit,q.memory_mib_limit,q.storage_gib_limit,
       count(a.project_id) AS workers,coalesce(sum(a.vcpus),0) AS cpu,
       coalesce(sum(a.memory_mib),0) AS memory,coalesce(sum(a.root_disk_gib::bigint+a.data_disk_gib),0) AS disk
    INTO budget FROM vmotter.project_compute_quotas q
    LEFT JOIN vmotter.project_compute_allocations a ON a.project_id=q.project_id
    WHERE q.project_id=work.project_id GROUP BY q.project_id;
    IF NOT FOUND OR budget.workers+1>budget.vm_limit OR budget.cpu+work.vcpus>budget.vcpu_limit
       OR budget.memory+work.memory_mib>budget.memory_mib_limit
       OR budget.disk+work.root_disk_gib+work.data_disk_gib>budget.storage_gib_limit THEN
        UPDATE vmotter.vks_managed_worker_rollouts SET reason='surge_budget_unavailable' WHERE id=work.id;
        RETURN;
    END IF;
    replacement_id := gen_random_uuid();
    surge_port := vmotter.reserve_vm_address(work.subnet_id,replacement_id);
    IF surge_port IS NULL THEN
        UPDATE vmotter.vks_managed_worker_rollouts SET reason='surge_address_unavailable' WHERE id=work.id;
        RETURN;
    END IF;
    INSERT INTO vmotter.vks_worker_reservations(id,group_id,project_id,port_id,rollout_release_id,rollout_template_id)
    VALUES (replacement_id,work.group_id,work.project_id,surge_port,work.release_id,work.template_id);
    UPDATE vmotter.vks_managed_worker_rollouts SET state='joining',victim=victim_id,
        replacement=replacement_id,reason=NULL WHERE id=work.id;
END;
$$;
-- vmotter-query: postgresql/103_vks_minor_upgrades.sql
ALTER TABLE vmotter.vks_control_plane_patches
    ADD COLUMN IF NOT EXISTS upgrade_stage text NOT NULL DEFAULT 'upgrade'
        CHECK (upgrade_stage IN ('drain','upgrade','restore','workers')),
    ADD COLUMN IF NOT EXISTS worker_plan jsonb NOT NULL DEFAULT '[]';

ALTER TABLE vmotter.vks_managed_worker_rollouts
    ADD COLUMN IF NOT EXISTS control_plane_upgrade_id uuid REFERENCES vmotter.vks_control_plane_patches(id);

-- A previous minor can continue running while its worker group rolls forward.
-- Its existing reservations must be replaced before another minor transition.
CREATE OR REPLACE FUNCTION vmotter.vks_workers_on_minor(cluster uuid, source_minor text)
RETURNS boolean LANGUAGE sql STABLE AS $$
    SELECT NOT EXISTS (
        SELECT 1
        FROM vmotter.vks_worker_groups g
        JOIN vmotter.vks_worker_reservations r ON r.group_id=g.id AND r.project_id=g.project_id
        JOIN vmotter.vks_worker_releases l ON l.id=coalesce(r.rollout_release_id,g.release_id)
        WHERE g.cluster_id=cluster AND r.state<>'released'
          AND split_part(l.kubernetes_version,'.',2) IS DISTINCT FROM source_minor
    );
$$;

CREATE OR REPLACE FUNCTION vmotter.vks_minor_worker_plan(cluster uuid, version text, worker_images jsonb)
RETURNS jsonb LANGUAGE sql STABLE AS $$
    SELECT coalesce(jsonb_agg(to_jsonb(candidate) ORDER BY candidate.group_id),'[]'::jsonb)
    FROM vmotter.vks_worker_groups g
    CROSS JOIN LATERAL (
        SELECT g.id AS group_id,l.id AS release_id,t.id AS template_id,t.revision AS template_revision
        FROM vmotter.vks_worker_releases l
        JOIN vmotter.instance_templates t ON t.image=l.image AND t.enabled
        WHERE l.enabled AND l.kubernetes_version=version AND (worker_images->g.subnet_id::text) ? l.image
          AND (t.vcpus,t.memory_mib,t.root_disk_gib,t.data_disk_gib)=(g.vcpus,g.memory_mib,g.root_disk_gib,g.data_disk_gib)
        ORDER BY (g.template_id=t.id) DESC,l.id,t.id LIMIT 1
    ) candidate
    WHERE g.cluster_id=cluster AND g.retired_at IS NULL AND g.desired_count>0;
$$;

CREATE OR REPLACE FUNCTION vmotter.vks_minor_upgrade_ready(
    cluster uuid, source_version text, target_version text, worker_images jsonb
) RETURNS boolean LANGUAGE sql STABLE AS $$
    SELECT vmotter.vks_workers_on_minor(cluster,split_part(source_version,'.',2))
      AND jsonb_array_length(vmotter.vks_minor_worker_plan(cluster,target_version,worker_images))
          =(SELECT count(*) FROM vmotter.vks_worker_groups g
            WHERE g.cluster_id=cluster AND g.retired_at IS NULL AND g.desired_count>0);
$$;

CREATE OR REPLACE FUNCTION vmotter.advance_vks_minor_worker_plan()
RETURNS void LANGUAGE plpgsql AS $$
DECLARE work record;
DECLARE group_plan record;
BEGIN
    -- Use the same lock order as worker rollout and reservations.
    PERFORM 1 FROM vmotter.vks_quota_policies policy WHERE policy.scope='global' AND policy.target='' FOR UPDATE;
    IF NOT FOUND THEN RETURN; END IF;
    SELECT p.id,p.cluster_id,p.generation,p.actor_id,p.worker_plan INTO work
    FROM vmotter.vks_control_plane_patches p
    JOIN vmotter.vks_clusters c ON c.id=p.cluster_id AND c.generation=p.generation
      AND c.kubernetes_version=p.target_version AND c.desired_state='present' AND c.observed_state='ready'
    WHERE p.state='prepared' AND p.upgrade_stage='workers'
    ORDER BY p.updated_at,p.id LIMIT 1 FOR UPDATE OF p,c SKIP LOCKED;
    IF NOT FOUND THEN RETURN; END IF;
    UPDATE vmotter.vks_control_plane_patches SET updated_at=now() WHERE id=work.id;
    IF EXISTS (SELECT 1 FROM vmotter.vks_managed_worker_rollouts r
        WHERE r.cluster_id=work.cluster_id AND r.state IN ('waiting','joining','draining','reverting')) THEN
        RETURN;
    END IF;

    SELECT plan.*,g.revision INTO group_plan
    FROM jsonb_to_recordset(work.worker_plan) AS plan(group_id uuid,release_id text,template_id uuid,template_revision integer)
    JOIN vmotter.vks_worker_groups g ON g.id=plan.group_id AND g.cluster_id=work.cluster_id
    WHERE (g.release_id,g.template_id,g.template_revision) IS DISTINCT FROM
          (plan.release_id,plan.template_id,plan.template_revision)
    ORDER BY g.id LIMIT 1 FOR UPDATE OF g;
    IF NOT FOUND THEN
        UPDATE vmotter.vks_control_plane_patches SET state='succeeded',updated_at=now() WHERE id=work.id;
        RETURN;
    END IF;

    INSERT INTO vmotter.vks_managed_worker_rollouts(
        id,cluster_id,group_id,actor_id,generation,group_revision,release_id,template_id,template_revision,control_plane_upgrade_id
    )
    SELECT gen_random_uuid(),work.cluster_id,group_plan.group_id,work.actor_id,work.generation,group_plan.revision,
           group_plan.release_id,group_plan.template_id,group_plan.template_revision,work.id
    WHERE NOT EXISTS (
        SELECT 1 FROM vmotter.vks_managed_worker_rollouts r
        WHERE r.control_plane_upgrade_id=work.id AND r.group_id=group_plan.group_id
          AND r.state IN ('failed','cancelled')
    )
    ON CONFLICT DO NOTHING;
END;
$$;
-- vmotter-query: postgresql/104_dedicated_compute_hosts.sql
CREATE TABLE IF NOT EXISTS vmotter.dedicated_compute_hosts (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    name text NOT NULL CHECK (length(name) BETWEEN 1 AND 63),
    project_id text NOT NULL REFERENCES vmotter.projects(id),
    zone_id uuid NOT NULL REFERENCES vmotter.network_zones(id),
    machine_id uuid NOT NULL UNIQUE,
    management_address inet NOT NULL UNIQUE
        CHECK (family(management_address)=4 AND masklen(management_address)=32),
    host_key_fingerprint text NOT NULL UNIQUE
        CHECK (host_key_fingerprint ~ '^SHA256:[A-Za-z0-9+/]{43}$'),
    registered_by uuid NOT NULL REFERENCES vmotter.users(id),
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (id, project_id),
    UNIQUE (project_id, name)
);

-- This is an exclusive reservation for preflight. It does not count as a VM or a Ready Node.
CREATE TABLE IF NOT EXISTS vmotter.dedicated_compute_reservations (
    host_id uuid PRIMARY KEY,
    project_id text NOT NULL,
    cluster_id uuid NOT NULL,
    requested_by uuid NOT NULL REFERENCES vmotter.users(id),
    created_at timestamptz NOT NULL DEFAULT now(),
    FOREIGN KEY (host_id, project_id) REFERENCES vmotter.dedicated_compute_hosts(id, project_id),
    FOREIGN KEY (cluster_id, project_id) REFERENCES vmotter.vks_clusters(id, project_id)
);
-- vmotter-query: postgresql/105_dedicated_compute_preflight.sql
ALTER TABLE vmotter.dedicated_compute_reservations
    ADD COLUMN IF NOT EXISTS preflight_attempt uuid,
    ADD COLUMN IF NOT EXISTS preflight_started_at timestamptz,
    ADD COLUMN IF NOT EXISTS preflight_completed_at timestamptz,
    ADD COLUMN IF NOT EXISTS preflight_observation jsonb;
-- vmotter-query: postgresql/106_dedicated_compute_api_preflight.sql
ALTER TABLE vmotter.dedicated_compute_reservations
    ADD COLUMN IF NOT EXISTS preflight_cluster_generation bigint;
-- vmotter-query: postgresql/107_vks_control_plane_zone_quota.sql
-- Keep worker placement and control-plane capacity on separate ledgers.
LOCK TABLE vmotter.vks_clusters, vmotter.vks_control_plane_hosts,
    vmotter.vks_control_plane_reservations, vmotter.vks_quota_claims IN SHARE ROW EXCLUSIVE MODE;

DO $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM vmotter.vks_clusters c
        LEFT JOIN vmotter.vks_control_plane_reservations r ON r.cluster_id=c.id
        LEFT JOIN vmotter.vks_control_plane_hosts h ON h.id=r.host_id
        WHERE c.kind='managed' AND c.observed_state<>'absent' AND NOT EXISTS (
            SELECT 1 FROM vmotter.vks_quota_claims q
            JOIN vmotter.vks_quota_claims g ON g.cluster_id=q.cluster_id AND g.scope='global'
            JOIN vmotter.vks_quota_claims u ON u.cluster_id=q.cluster_id AND u.scope='user'
                AND u.target=c.owner_user_id::text
            JOIN vmotter.vks_cluster_placements p ON p.cluster_id=q.cluster_id AND p.zone_id=h.zone_id
            WHERE q.cluster_id=c.id AND q.scope='zone' AND q.target=h.zone_id::text
                AND q.state=g.state AND q.state=u.state AND h.region_id=c.region_id
        )
    ) THEN
        RAISE EXCEPTION 'Cannot identify VKS control plane quota for an active cluster' USING ERRCODE = '23514';
    END IF;
END;
$$;

DROP TRIGGER IF EXISTS vks_check_zone_claim ON vmotter.vks_quota_claims;

DELETE FROM vmotter.vks_quota_claims q
USING vmotter.vks_clusters c, vmotter.vks_control_plane_reservations r, vmotter.vks_control_plane_hosts h
WHERE c.kind='managed' AND c.observed_state<>'absent'
  AND q.cluster_id=c.id AND r.cluster_id=c.id AND h.id=r.host_id
  AND q.scope='zone' AND q.target<>h.zone_id::text;

CREATE UNIQUE INDEX IF NOT EXISTS vks_one_control_plane_zone
    ON vmotter.vks_quota_claims(cluster_id) WHERE scope='zone';

-- Admission creates the host reservation and claims in the same transaction.
-- Final retirement removes both. Check the resulting ledger at commit.
CREATE OR REPLACE FUNCTION vmotter.check_vks_control_plane_zone_claim()
RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    cluster uuid := CASE WHEN TG_OP='DELETE' THEN OLD.cluster_id ELSE NEW.cluster_id END;
BEGIN
    IF EXISTS (SELECT 1 FROM vmotter.vks_quota_claims q WHERE q.cluster_id=cluster)
       AND NOT EXISTS (
           SELECT 1 FROM vmotter.vks_control_plane_reservations r
           JOIN vmotter.vks_control_plane_hosts h ON h.id=r.host_id
           JOIN vmotter.vks_quota_claims q ON q.cluster_id=r.cluster_id
               AND q.scope='zone' AND q.target=h.zone_id::text
           WHERE r.cluster_id=cluster
       ) THEN
        RAISE EXCEPTION 'VKS quota needs a claim in the reserved control plane zone' USING ERRCODE='23514';
    END IF;
    RETURN NULL;
END;
$$;

CREATE CONSTRAINT TRIGGER vks_check_zone_claim
    AFTER INSERT OR UPDATE OR DELETE ON vmotter.vks_quota_claims
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION vmotter.check_vks_control_plane_zone_claim();

DROP TRIGGER IF EXISTS vks_check_reserved_zone ON vmotter.vks_control_plane_reservations;
CREATE CONSTRAINT TRIGGER vks_check_reserved_zone
    AFTER INSERT OR UPDATE OR DELETE ON vmotter.vks_control_plane_reservations
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION vmotter.check_vks_control_plane_zone_claim();

CREATE OR REPLACE FUNCTION vmotter.keep_vks_control_plane_host_location()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'VKS control plane host location is immutable' USING ERRCODE='23514';
END;
$$;
DROP TRIGGER IF EXISTS vks_keep_host_location ON vmotter.vks_control_plane_hosts;
CREATE TRIGGER vks_keep_host_location BEFORE UPDATE OF zone_id,region_id
    ON vmotter.vks_control_plane_hosts FOR EACH ROW
    WHEN ((OLD.region_id,OLD.zone_id) IS DISTINCT FROM (NEW.region_id,NEW.zone_id))
    EXECUTE FUNCTION vmotter.keep_vks_control_plane_host_location();

-- Use the same scope, override and occupancy rules for the placement picker
-- and serialized admission. Only admission holds the lock and consumes slots.
CREATE OR REPLACE FUNCTION vmotter.vks_control_plane_limits(
    account text, actor uuid, region uuid, network uuid, zone uuid
) RETURNS TABLE(scope text, target text, maximum bigint, occupied bigint)
LANGUAGE sql STABLE AS $$
    SELECT t.scope,t.target,coalesce(exact.maximum,defaults.maximum),
           (SELECT count(*) FROM vmotter.vks_quota_claims c WHERE c.scope=t.scope AND c.target=t.target)
    FROM (VALUES ('global',''), ('project',account), ('user',actor::text),
                 ('region',region::text), ('vpc',network::text), ('zone',zone::text)) t(scope,target)
    LEFT JOIN vmotter.vks_quota_policies exact ON exact.scope=t.scope AND exact.target=t.target
    LEFT JOIN vmotter.vks_quota_policies defaults ON defaults.scope=t.scope AND defaults.target='';
$$;

CREATE OR REPLACE FUNCTION vmotter.reserve_vks_control_plane_quota(cluster uuid)
RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    entry vmotter.vks_clusters%ROWTYPE;
    exceeded record;
    control_plane_zone uuid;
BEGIN
    IF current_setting('transaction_isolation') <> 'read committed' THEN
        RAISE EXCEPTION 'VKS reservations require read committed isolation' USING ERRCODE = '25000';
    END IF;
    PERFORM 1 FROM vmotter.vks_quota_policies WHERE scope='global' AND target='' FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'VKS installation quota is missing' USING ERRCODE = '55000';
    END IF;

    SELECT * INTO entry FROM vmotter.vks_clusters
    WHERE id=cluster AND kind='managed' AND desired_state='present'
      AND observed_state IN ('unknown','provisioning','ready','degraded') FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'Invalid managed VKS cluster' USING ERRCODE = '22023';
    END IF;
    SELECT h.zone_id INTO control_plane_zone
    FROM vmotter.vks_control_plane_reservations r
    JOIN vmotter.vks_control_plane_hosts h ON h.id=r.host_id
    WHERE r.cluster_id=cluster AND h.region_id=entry.region_id AND EXISTS (
        SELECT 1 FROM vmotter.subnets s
        WHERE s.zone_id=h.zone_id AND s.vpc_id=entry.vpc_id AND s.region_id=entry.region_id
    );
    IF NOT FOUND THEN
        RAISE EXCEPTION 'Invalid VKS control plane placement' USING ERRCODE = '22023';
    END IF;

    -- New claims participate together. An exception rolls back all of them.
    WITH requested AS (
        SELECT * FROM vmotter.vks_control_plane_limits(entry.project_id,entry.owner_user_id,
                                                       entry.region_id,entry.vpc_id,control_plane_zone)
    ), added AS (
        INSERT INTO vmotter.vks_quota_claims(cluster_id,scope,target)
        SELECT cluster,r.scope,r.target FROM requested r
        ON CONFLICT (cluster_id,scope,target) DO NOTHING
        RETURNING scope,target
    )
    SELECT a.scope,a.target INTO exceeded FROM added a JOIN requested r USING (scope,target)
    WHERE r.occupied >= r.maximum
    ORDER BY a.scope,a.target LIMIT 1;

    IF FOUND THEN
        RAISE EXCEPTION 'VKS cluster quota exceeded for %', exceeded.scope USING ERRCODE = 'P7401', DETAIL = exceeded.scope;
    END IF;

    INSERT INTO vmotter.vks_cluster_placements(cluster_id,zone_id)
    VALUES (cluster,control_plane_zone) ON CONFLICT DO NOTHING;
END;
$$;

-- Admission for a managed control plane with zero workers. Operator verification
-- is persisted separately. This transaction never makes an infrastructure call.
CREATE OR REPLACE FUNCTION vmotter.admit_vks_cluster(
    actor uuid, project text, request_key text, cluster_name text,
    region uuid, vpc uuid, version text, fixed_zone uuid
) RETURNS TABLE (cluster_id uuid, operation_id uuid)
LANGUAGE plpgsql AS $$
DECLARE
    candidate record;
    previous record;
    digest bytea;
    selected_cluster uuid;
    selected_operation uuid;
    rejected_scope text;
BEGIN
    IF current_setting('transaction_isolation') <> 'read committed' THEN
        RAISE EXCEPTION 'VKS admission requires read committed isolation' USING ERRCODE = '25000';
    END IF;
    IF actor IS NULL OR project IS NULL OR request_key IS NULL OR cluster_name IS NULL
        OR region IS NULL OR vpc IS NULL OR version IS NULL
        OR length(request_key) NOT BETWEEN 1 AND 128 OR length(btrim(cluster_name)) NOT BETWEEN 1 AND 63
        OR version !~ '^[0-9]+\.[0-9]+\.[0-9]+$' THEN
        RAISE EXCEPTION 'Invalid VKS create request' USING ERRCODE = '22023';
    END IF;

    PERFORM 1 FROM vmotter.vks_quota_policies p WHERE p.scope='global' AND p.target='' FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'VKS installation quota is missing' USING ERRCODE = '55000';
    END IF;
    PERFORM 1 FROM vmotter.users u JOIN vmotter.project_members m ON m.user_id=u.id
    WHERE u.id=actor AND u.enabled AND m.project_id=project AND m.role='operator' FOR SHARE OF u,m;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'VKS requires an active project operator' USING ERRCODE = '42501';
    END IF;

    digest := sha256(convert_to(jsonb_build_object(
        'name',btrim(cluster_name),'region',region,'vpc',vpc,'version',version,'zone',fixed_zone
    )::text,'UTF8'));
    SELECT op.id,op.cluster_id,op.kind,op.request_hash,c.owner_user_id INTO previous
    FROM vmotter.vks_cluster_operations op JOIN vmotter.vks_clusters c ON c.id=op.cluster_id
    WHERE op.project_id=project AND op.idempotency_key=request_key;
    IF FOUND THEN
        IF previous.kind <> 'create' OR previous.owner_user_id <> actor OR previous.request_hash <> digest THEN
            RAISE EXCEPTION 'VKS idempotency key already used' USING ERRCODE = 'P7402';
        END IF;
        RETURN QUERY SELECT previous.cluster_id,previous.id;
        RETURN;
    END IF;

    PERFORM 1 FROM vmotter.vpcs v WHERE v.id=vpc AND v.project_id=project AND v.region_id=region FOR KEY SHARE;
    IF NOT FOUND OR (fixed_zone IS NOT NULL AND NOT EXISTS (
        SELECT 1 FROM vmotter.subnets s WHERE s.vpc_id=vpc AND s.region_id=region AND s.zone_id=fixed_zone
    )) THEN
        RAISE EXCEPTION 'Invalid VKS network placement' USING ERRCODE = '22023';
    END IF;

    FOR candidate IN
        SELECT h.id,h.zone_id FROM vmotter.vks_control_plane_hosts h
        WHERE h.region_id=region AND (fixed_zone IS NULL OR h.zone_id=fixed_zone)
          AND h.kubernetes_version=version AND h.state='eligible'
          AND h.verified_at > now()-interval '24 hours'
          AND EXISTS (SELECT 1 FROM vmotter.subnets s
              WHERE s.vpc_id=vpc AND s.region_id=region AND s.zone_id=h.zone_id)
          AND NOT EXISTS (SELECT 1 FROM vmotter.vks_control_plane_reservations r WHERE r.host_id=h.id)
        ORDER BY h.zone_id,h.id FOR UPDATE OF h
    LOOP
        BEGIN
            INSERT INTO vmotter.vks_clusters(kind,name,project_id,owner_user_id,region_id,vpc_id,kubernetes_version,desired_state)
            VALUES ('managed',btrim(cluster_name),project,actor,region,vpc,version,'present')
            RETURNING id INTO selected_cluster;
            INSERT INTO vmotter.vks_control_plane_reservations(cluster_id,host_id)
            VALUES (selected_cluster,candidate.id);
            PERFORM vmotter.reserve_vks_control_plane_quota(selected_cluster);
            INSERT INTO vmotter.vks_cluster_operations(cluster_id,project_id,actor_user_id,idempotency_key,request_hash,generation,kind)
            VALUES (selected_cluster,project,actor,request_key,digest,1,'create') RETURNING id INTO selected_operation;
            RETURN QUERY SELECT selected_cluster,selected_operation;
            RETURN;
        EXCEPTION WHEN SQLSTATE 'P7401' THEN
            GET STACKED DIAGNOSTICS rejected_scope = PG_EXCEPTION_DETAIL;
            -- The failed candidate's cluster and claims were rolled back with the subtransaction.
            IF rejected_scope IS DISTINCT FROM 'zone' THEN
                RAISE;
            END IF;
        END;
    END LOOP;
    IF rejected_scope IS NOT NULL THEN
        RAISE EXCEPTION 'VKS cluster quota exceeded for zone' USING ERRCODE = 'P7401', DETAIL = 'zone';
    END IF;
    IF EXISTS (
        SELECT 1 FROM vmotter.vks_control_plane_hosts h
        WHERE h.region_id=region AND (fixed_zone IS NULL OR h.zone_id=fixed_zone)
          AND h.kubernetes_version=version AND h.state IN ('registered','eligible')
          AND (h.verified_at IS NULL OR h.verified_at <= now()-interval '24 hours')
          AND EXISTS (SELECT 1 FROM vmotter.subnets s
              WHERE s.vpc_id=vpc AND s.region_id=region AND s.zone_id=h.zone_id)
          AND NOT EXISTS (SELECT 1 FROM vmotter.vks_control_plane_reservations r WHERE r.host_id=h.id)
    ) THEN
        RAISE EXCEPTION 'VKS control plane host evidence is unavailable' USING ERRCODE = '55000';
    END IF;
    RAISE EXCEPTION 'No eligible VKS control plane host available' USING ERRCODE = 'P7403';
END;
$$;

CREATE OR REPLACE FUNCTION vmotter.reserve_vks_worker_group(
    actor uuid, project text, cluster uuid, group_name text, subnet uuid,
    release text, template uuid, template_rev integer, workers integer, expected_revision bigint
) RETURNS TABLE (group_id uuid, revision bigint)
LANGUAGE plpgsql AS $$
DECLARE
    target vmotter.vks_clusters%ROWTYPE;
    sizing vmotter.instance_templates%ROWTYPE;
    current_group vmotter.vks_worker_groups%ROWTYPE;
    budget vmotter.project_compute_quotas%ROWTYPE;
    used record;
    delta integer;
    worker uuid;
    zone uuid;
    port uuid;
BEGIN
    IF current_setting('transaction_isolation') <> 'read committed' THEN
        RAISE EXCEPTION 'VKS reservations require read committed isolation' USING ERRCODE = '25000';
    END IF;
    IF workers IS NULL OR workers<0 OR group_name IS NULL
       OR group_name !~ '^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$' THEN
        RAISE EXCEPTION 'Invalid VKS worker group' USING ERRCODE = '22023';
    END IF;
    PERFORM 1 FROM vmotter.vks_quota_policies p WHERE p.scope='global' AND p.target='' FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'VKS installation quota is missing' USING ERRCODE = '55000';
    END IF;
    PERFORM 1 FROM vmotter.users u JOIN vmotter.project_members m ON m.user_id=u.id
    WHERE u.id=actor AND u.enabled AND m.project_id=project AND m.role='operator' FOR SHARE OF u,m;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'VKS requires an active project operator' USING ERRCODE = '42501';
    END IF;
    PERFORM 1 FROM vmotter.projects p WHERE p.id=project FOR UPDATE;
    SELECT * INTO target FROM vmotter.vks_clusters c
    WHERE c.id=cluster AND c.project_id=project AND c.kind='managed'
      AND c.desired_state='present' AND c.observed_state='ready' FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'Managed VKS cluster is unavailable' USING ERRCODE = 'P7403';
    END IF;

    SELECT * INTO current_group FROM vmotter.vks_worker_groups g
    WHERE g.cluster_id=cluster AND g.name=group_name AND g.retired_at IS NULL FOR UPDATE;
    IF FOUND THEN
        IF current_group.retirement_requested_at IS NOT NULL THEN
            RAISE EXCEPTION 'VKS worker group is retiring' USING ERRCODE = 'P7402';
        END IF;
        IF (current_group.subnet_id,current_group.release_id,current_group.template_id,current_group.template_revision)
            IS DISTINCT FROM (subnet,release,template,template_rev) THEN
            RAISE EXCEPTION 'VKS worker group placement or release changed' USING ERRCODE = 'P7402';
        END IF;
        IF workers=current_group.desired_count THEN
            RETURN QUERY SELECT current_group.id,current_group.revision;
            RETURN;
        END IF;
        IF current_group.revision IS DISTINCT FROM expected_revision THEN
            RAISE EXCEPTION 'VKS worker group revision changed' USING ERRCODE = 'P7402';
        END IF;
        IF workers<current_group.desired_count THEN
            RAISE EXCEPTION 'VKS worker scale-in requires retirement' USING ERRCODE = 'P7402';
        END IF;
    ELSIF expected_revision IS NOT NULL THEN
        RAISE EXCEPTION 'VKS worker group no longer exists' USING ERRCODE = 'P7402';
    END IF;

    SELECT s.zone_id INTO zone FROM vmotter.subnets s
    WHERE s.id=subnet AND s.vpc_id=target.vpc_id AND s.region_id=target.region_id AND NOT s.external_dhcp FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'Invalid VKS worker subnet' USING ERRCODE = '22023';
    END IF;
    SELECT t.* INTO sizing FROM vmotter.instance_templates t
    JOIN vmotter.vks_worker_releases r ON r.image=t.image
    WHERE t.id=template AND t.revision=template_rev AND t.enabled
      AND r.id=release AND r.enabled AND (
        r.kubernetes_version=target.kubernetes_version
        OR (current_group.id IS NOT NULL
            AND split_part(r.kubernetes_version,'.',2)=split_part(target.kubernetes_version,'.',2)
            AND split_part(r.kubernetes_version,'.',3)::numeric<split_part(target.kubernetes_version,'.',3)::numeric)
      );
    IF NOT FOUND THEN
        RAISE EXCEPTION 'Invalid VKS worker release or template' USING ERRCODE = '22023';
    END IF;
    delta := workers-coalesce(current_group.desired_count,0);
    IF delta>0 THEN
        SELECT * INTO budget FROM vmotter.project_compute_quotas q WHERE q.project_id=project;
        SELECT count(*) AS workers,coalesce(sum(a.vcpus),0) AS cpu,
               coalesce(sum(a.memory_mib),0) AS memory,coalesce(sum(a.root_disk_gib::bigint+a.data_disk_gib),0) AS disk
        INTO used FROM vmotter.project_compute_allocations a WHERE a.project_id=project;
        IF used.workers+delta>budget.vm_limit OR used.cpu+delta::bigint*sizing.vcpus>budget.vcpu_limit
           OR used.memory+delta::bigint*sizing.memory_mib>budget.memory_mib_limit
           OR used.disk+delta::bigint*(sizing.root_disk_gib::bigint+sizing.data_disk_gib)>budget.storage_gib_limit THEN
            RAISE EXCEPTION 'Project compute quota exceeded' USING ERRCODE = 'P7401', DETAIL = 'compute';
        END IF;
        INSERT INTO vmotter.vks_cluster_placements(cluster_id,zone_id)
        VALUES (cluster,zone) ON CONFLICT DO NOTHING;
    END IF;

    IF current_group.id IS NULL THEN
        INSERT INTO vmotter.vks_worker_groups(cluster_id,project_id,name,subnet_id,release_id,template_id,
            template_revision,desired_count,vcpus,memory_mib,root_disk_gib,data_disk_gib)
        VALUES (cluster,project,group_name,subnet,release,template,template_rev,workers,
                sizing.vcpus,sizing.memory_mib,sizing.root_disk_gib,sizing.data_disk_gib)
        RETURNING * INTO current_group;
    ELSE
        UPDATE vmotter.vks_worker_groups g SET desired_count=workers,revision=g.revision+1
        WHERE g.id=current_group.id RETURNING * INTO current_group;
    END IF;

    FOR i IN 1..delta LOOP
        worker := gen_random_uuid();
        port := vmotter.reserve_vm_address(subnet,worker);
        IF port IS NULL THEN
            RAISE EXCEPTION 'VKS worker subnet has no available address' USING ERRCODE = 'P7403';
        END IF;
        INSERT INTO vmotter.vks_worker_reservations(id,group_id,project_id,port_id)
        VALUES (worker,current_group.id,project,port);
    END LOOP;
    RETURN QUERY SELECT current_group.id,current_group.revision;
END;
$$;


CREATE OR REPLACE FUNCTION vmotter.advance_vks_retirement_ledger()
RETURNS void LANGUAGE plpgsql AS $$
BEGIN
    PERFORM 1 FROM vmotter.vks_quota_policies p WHERE p.scope='global' AND p.target='' FOR UPDATE;
    IF NOT FOUND THEN RETURN; END IF;

    UPDATE vmotter.vks_worker_retirements t
    SET phase=CASE WHEN j.status='failed' THEN 'inspect_vm' ELSE 'awaiting_drain' END,updated_at=now()
    FROM vmotter.jobs j, vmotter.vks_clusters c
    WHERE t.phase='awaiting_provisioning' AND t.reservation_id=j.managed_vks_worker_id
      AND c.id=t.cluster_id AND c.generation=t.cluster_generation
      AND j.status IN ('succeeded','failed');

    WITH proven AS (
        SELECT t.reservation_id
        FROM vmotter.vks_worker_retirements t
        JOIN vmotter.vks_clusters c ON c.id=t.cluster_id AND c.generation=t.cluster_generation
        JOIN vmotter.vks_worker_reservations r ON r.id=t.reservation_id AND r.state='reclaiming'
        JOIN vmotter.network_ports p ON p.id=r.port_id
        WHERE t.phase='awaiting_port' AND p.released_at IS NOT NULL
          AND (NOT p.edge_withdrawal_required OR p.edge_withdrawn_at >= p.withdrawn_at)
          AND NOT EXISTS (SELECT 1 FROM vmotter.network_port_bindings b WHERE b.port_id=p.id)
          AND NOT EXISTS (SELECT 1 FROM vmotter.jobs j WHERE j.network_port_id=p.id AND j.deletion_state IS DISTINCT FROM 'deleted')
        FOR UPDATE OF t,r,p
    ), released AS (
        UPDATE vmotter.vks_worker_reservations r SET state='released' FROM proven
        WHERE r.id=proven.reservation_id RETURNING r.id
    )
    UPDATE vmotter.vks_worker_retirements t SET phase='released',updated_at=now()
    FROM released WHERE t.reservation_id=released.id;

    UPDATE vmotter.vks_worker_groups g SET retired_at=now()
    WHERE g.retired_at IS NULL AND g.retirement_requested_at IS NOT NULL
      AND NOT EXISTS (SELECT 1 FROM vmotter.vks_worker_reservations r WHERE r.group_id=g.id AND r.state<>'released');

    -- Remove placement history for worker-only zones after their reservations are released.
    WITH empty_zone AS (
        SELECT p.cluster_id,p.zone_id
        FROM vmotter.vks_cluster_placements p JOIN vmotter.vks_clusters c ON c.id=p.cluster_id
        JOIN vmotter.vks_control_plane_reservations master ON master.cluster_id=c.id
        JOIN vmotter.vks_control_plane_hosts h ON h.id=master.host_id
        WHERE c.desired_state='present' AND p.zone_id<>h.zone_id
            AND NOT EXISTS (
                SELECT 1 FROM vmotter.vks_worker_groups g
                JOIN vmotter.subnets s ON s.id=g.subnet_id
                JOIN vmotter.vks_worker_reservations r ON r.group_id=g.id
                WHERE g.cluster_id=c.id AND s.zone_id=p.zone_id AND r.state<>'released'
            )
            AND NOT EXISTS (
                SELECT 1 FROM vmotter.dedicated_compute_reservations r
                JOIN vmotter.dedicated_compute_hosts h ON h.id=r.host_id
                WHERE r.cluster_id=c.id AND h.zone_id=p.zone_id
            )
    )
    DELETE FROM vmotter.vks_cluster_placements p USING empty_zone z
    WHERE p.cluster_id=z.cluster_id AND p.zone_id=z.zone_id;
END;
$$;

DROP FUNCTION vmotter.reserve_vks_quota(uuid, uuid[]);
-- vmotter-query: postgresql/108_vks_web_alias_requests.sql
CREATE TABLE IF NOT EXISTS vmotter.vks_web_alias_requests (
    cluster_id uuid NOT NULL REFERENCES vmotter.vks_clusters(id) ON DELETE CASCADE,
    hostname text NOT NULL CHECK (length(hostname) BETWEEN 3 AND 253),
    cluster_generation bigint NOT NULL CHECK (cluster_generation > 0),
    route_uid uuid NOT NULL,
    route_name text NOT NULL CHECK (length(route_name) BETWEEN 1 AND 57),
    route_generation bigint NOT NULL CHECK (route_generation > 0),
    observed_until timestamptz NOT NULL,
    ownership_challenge uuid NOT NULL DEFAULT gen_random_uuid(),
    PRIMARY KEY (cluster_id, hostname, route_uid)
);

-- vmotter-query: postgresql/109_vks_web_alias_dns.sql
ALTER TABLE vmotter.vks_web_alias_requests
    ADD COLUMN IF NOT EXISTS dns_checked_at timestamptz;

CREATE TABLE IF NOT EXISTS vmotter.vks_web_alias_owners (
    hostname text PRIMARY KEY,
    cluster_id uuid NOT NULL,
    route_uid uuid NOT NULL,
    cluster_generation bigint NOT NULL,
    route_generation bigint NOT NULL,
    verified_until timestamptz NOT NULL
);

-- vmotter-query: postgresql/110_vks_web_alias_targets.sql
ALTER TABLE vmotter.vks_web_alias_owners ADD COLUMN IF NOT EXISTS gateway_checked_at timestamptz;

CREATE TABLE IF NOT EXISTS vmotter.vks_web_alias_targets (
    hostname text NOT NULL REFERENCES vmotter.vks_web_alias_owners(hostname),
    port_id uuid NOT NULL REFERENCES vmotter.network_ports(id),
    cluster_id uuid NOT NULL REFERENCES vmotter.vks_clusters(id),
    cluster_generation bigint NOT NULL,
    route_uid uuid NOT NULL,
    route_generation bigint NOT NULL,
    vm_id uuid NOT NULL,
    node_uid uuid NOT NULL,
    address inet NOT NULL,
    node_port integer NOT NULL CHECK (node_port BETWEEN 30000 AND 32767),
    observed_until bigint NOT NULL,
    bridge_until bigint NOT NULL DEFAULT 0,
    PRIMARY KEY (hostname, port_id)
);

CREATE OR REPLACE VIEW vmotter.vks_web_live_alias_targets AS
SELECT t.*, i.subnet_id, least(t.observed_until,i.expires_at,
    floor(extract(epoch FROM least(a.observed_until,o.verified_until)))::bigint) AS valid_until
FROM vmotter.vks_web_alias_targets t
JOIN vmotter.vks_web_alias_owners o ON
    (o.hostname,o.cluster_id,o.cluster_generation,o.route_uid,o.route_generation)=
    (t.hostname,t.cluster_id,t.cluster_generation,t.route_uid,t.route_generation)
JOIN vmotter.vks_web_alias_requests a ON
    (a.hostname,a.cluster_id,a.cluster_generation,a.route_uid,a.route_generation)=
    (o.hostname,o.cluster_id,o.cluster_generation,o.route_uid,o.route_generation)
JOIN vmotter.vks_web_inventory i ON
    (i.port_id,i.cluster_id,i.generation,i.vm_id,i.node_uid,i.address)=
    (t.port_id,t.cluster_id,t.cluster_generation,t.vm_id,t.node_uid,t.address)
WHERE NOT EXISTS (
    SELECT 1 FROM vmotter.vks_web_alias_requests b
    WHERE (b.cluster_id,b.hostname,b.cluster_generation)=(a.cluster_id,a.hostname,a.cluster_generation)
        AND b.route_uid<>a.route_uid AND b.observed_until>clock_timestamp()
);

-- vmotter-query: postgresql/111_personal_accounts.sql
-- Existing shared accounts keep their membership and resources.
ALTER TABLE vmotter.projects ADD COLUMN IF NOT EXISTS personal_owner_id uuid
    UNIQUE REFERENCES vmotter.users(id) ON DELETE RESTRICT;
CREATE OR REPLACE VIEW vmotter.resource_owners AS
SELECT p.id, COALESCE(u.username, CASE WHEN p.id='default' THEN 'admin' ELSE p.id END) AS name,
       p.personal_owner_id IS NOT NULL AS personal
FROM vmotter.projects p LEFT JOIN vmotter.users u ON u.id=p.personal_owner_id;
-- vmotter-query: postgresql/schema_after_dns_backfill.sql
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
-- vmotter-query: postgresql/schema_before_dns_backfill.sql
-- 001 jobs
CREATE SCHEMA IF NOT EXISTS vmotter;

CREATE TABLE IF NOT EXISTS vmotter.jobs (
    id uuid PRIMARY KEY,
    request_id uuid NOT NULL UNIQUE,
    host text NOT NULL CHECK (length(host) > 0),
    name text NOT NULL CHECK (length(name) > 0),
    image text NOT NULL CHECK (length(image) > 0),
    status text NOT NULL DEFAULT 'queued'
        CHECK (status IN ('queued', 'running', 'succeeded', 'failed')),
    created_at timestamptz NOT NULL DEFAULT now()
);

-- 002 job result
ALTER TABLE vmotter.jobs ADD COLUMN IF NOT EXISTS result jsonb;

-- 003 job placement
ALTER TABLE vmotter.jobs
    ADD COLUMN IF NOT EXISTS vcpus integer NOT NULL DEFAULT 2 CHECK (vcpus > 0),
    ADD COLUMN IF NOT EXISTS memory_mib integer NOT NULL DEFAULT 4096 CHECK (memory_mib >= 1024),
    ADD COLUMN IF NOT EXISTS automatic boolean NOT NULL DEFAULT false,
    ADD COLUMN IF NOT EXISTS error text,
    ADD COLUMN IF NOT EXISTS lan boolean NOT NULL DEFAULT false,
    ADD COLUMN IF NOT EXISTS dns_alias text;
CREATE UNIQUE INDEX IF NOT EXISTS jobs_dns_alias_unique ON vmotter.jobs(dns_alias) WHERE dns_alias IS NOT NULL;

-- 004 edge policy
CREATE TABLE IF NOT EXISTS vmotter.edge_policy (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    generation bigint NOT NULL DEFAULT 0,
    policy jsonb NOT NULL DEFAULT '{"http":[],"tcp":[]}'::jsonb,
    status jsonb,
    reported_at timestamptz
);
INSERT INTO vmotter.edge_policy (id) VALUES (true) ON CONFLICT DO NOTHING;

-- 005 instance deletion
ALTER TABLE vmotter.jobs
    ADD COLUMN IF NOT EXISTS deletion_state TEXT
        CHECK (deletion_state IN ('queued', 'running', 'failed', 'deleted')),
    ADD COLUMN IF NOT EXISTS deletion_error TEXT,
    ADD COLUMN IF NOT EXISTS deletion_edge_generation BIGINT;

-- 006 worker cpu allocation
CREATE TABLE IF NOT EXISTS vmotter.worker_cpu_allocation (
    worker text PRIMARY KEY,
    percent smallint NOT NULL CHECK (percent BETWEEN 100 AND 200)
);

-- 007 instance domains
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

-- 008 admin password
CREATE TABLE IF NOT EXISTS vmotter.admin_password (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    password_hash text
);

INSERT INTO vmotter.admin_password (id) VALUES (true) ON CONFLICT (id) DO NOTHING;

-- 009 admin sessions
CREATE TABLE IF NOT EXISTS vmotter.admin_sessions (
    token_hash bytea PRIMARY KEY CHECK (octet_length(token_hash) = 32),
    expires_at timestamptz NOT NULL
);

-- 010 instance endpoint labels
ALTER TABLE vmotter.jobs ADD COLUMN IF NOT EXISTS endpoint_label text;

UPDATE vmotter.jobs SET endpoint_label = replace(id::text, '-', '') WHERE endpoint_label IS NULL;

ALTER TABLE vmotter.jobs
    ALTER COLUMN endpoint_label SET NOT NULL,
    ALTER COLUMN endpoint_label SET DEFAULT replace(gen_random_uuid()::text, '-', '');

CREATE UNIQUE INDEX IF NOT EXISTS jobs_endpoint_label_unique ON vmotter.jobs(endpoint_label);

-- 011 separate dns labels
ALTER TABLE vmotter.jobs
    ADD COLUMN IF NOT EXISTS private_dns_label text,
    ADD COLUMN IF NOT EXISTS public_dns_label text;

CREATE UNIQUE INDEX IF NOT EXISTS jobs_private_dns_label_unique ON vmotter.jobs(private_dns_label);
CREATE UNIQUE INDEX IF NOT EXISTS jobs_public_dns_label_unique ON vmotter.jobs(public_dns_label);
-- vmotter-query: postgresql/installation_inventory.sql
SELECT p.id, p.name, p.roles, h.id AS worker_id, h.worker_name,
       extract(epoch FROM h.installed_at)::bigint AS installed_at, h.version,
       r.id AS region_id, r.name AS region, z.id AS zone_id, z.name AS zone,
       s.id AS site_id, s.name AS site
FROM vmotter.physical_servers p
LEFT JOIN vmotter.fleet_hosts h ON h.id=p.worker_id
LEFT JOIN vmotter.fleet_sites s ON s.id=coalesce(h.site_id,p.site_id)
LEFT JOIN vmotter.network_zones z ON z.id=s.zone_id
LEFT JOIN vmotter.network_regions r ON r.id=z.region_id
-- vmotter-query: postgresql/site_inventory.sql
WITH machines AS (
    SELECT id,name,roles,worker_id,worker_name,site,zone,region FROM (
__INSTALLATION_INVENTORY__
    ) inventory
    WHERE $1::text IS NULL OR coalesce(region_id::text,'unassigned')=$1
), allocations AS (
    SELECT j.host,count(*) FILTER (WHERE j.worker_release_id IS NULL AND j.monitoring_slot IS NULL) AS instances,
           count(*) FILTER (WHERE j.worker_release_id IS NOT NULL) AS workers,
           count(*) FILTER (WHERE j.monitoring_slot IS NOT NULL) AS monitoring,
           sum(j.root_disk_gib::bigint+j.data_disk_gib) AS disk_gib
    FROM vmotter.jobs j
    WHERE j.status='succeeded' AND j.deletion_state IS DISTINCT FROM 'deleted' AND j.result->>'id' IS NOT NULL
    GROUP BY j.host
)
SELECT jsonb_build_object(
    'servers',coalesce((SELECT jsonb_agg(to_jsonb(m)||jsonb_build_object('allocation',a) ORDER BY m.name)
        FROM machines m LEFT JOIN allocations a ON a.host=m.worker_name),'[]'::jsonb),
    'external',(SELECT jsonb_build_object('vpc',v.name,'subnet',s.name,'prefix',s.prefix::text,'zone',z.name,'region',r.name)
        FROM vmotter.subnets s JOIN vmotter.vpcs v ON v.id=s.vpc_id
        JOIN vmotter.network_zones z ON z.id=s.zone_id JOIN vmotter.network_regions r ON r.id=s.region_id
        WHERE s.external_dhcp AND ($1::text IS NULL OR r.id::text=$1)))
-- vmotter-query: postgresql/vks_cleanup.sql
-- Only the shared control plane has worker groups in this schema.
-- This query describes Master records. Missing IDs do not prove absence on a host.
WITH targets AS (
    SELECT g.resource_id, g.cluster_id, g.id, g.project_id, coalesce(g.display_name, g.id) AS name,
           g.desired_count, g.retirement_requested_at, g.retired_at, g.retirement_error, g.retirement_checked_at,
           g.subnet_id, j.id AS job_id, coalesce(j.id, '00000000-0000-0000-0000-000000000000'::uuid) AS job_key
    FROM vmotter.worker_group g
    LEFT JOIN vmotter.jobs j ON j.worker_group_id=g.id AND j.project_id=g.project_id
       AND j.vks_cluster_id=g.cluster_id
    WHERE ($1::text IS NULL OR g.project_id=$1)
      AND ($2::uuid IS NULL OR g.resource_id=$2)
      AND ($3::uuid IS NULL OR (g.resource_id, coalesce(j.id, '00000000-0000-0000-0000-000000000000'::uuid)) > ($3, $4::uuid))
    ORDER BY g.resource_id, job_key
    LIMIT $5
), evidence AS (
    SELECT t.*, r.id AS rollout_id,
           j.status, j.deletion_state, j.request_id, j.host, j.result->>'id' AS vm_id,
           j.worker_node_uid, j.worker_node_ready, j.network_port_id,
           j.root_disk_gib, j.data_disk_gib, j.dns_alias, j.public_hostname,
           j.last_finished_at, j.deletion_edge_generation,
           host(p.address) AS address, p.released_at AS port_released_at,
           edge.generation AS edge_generation, edge.reported_at AS edge_reported_at,
           binding.vm_id AS port_bound_vm, binding.node_uid AS port_bound_node,
           observed.state AS port_observation_state, observed.observed_at AS port_observed_at,
           EXISTS (
               SELECT 1 FROM vmotter.jobs other_job
               JOIN vmotter.worker_group other_group ON other_group.id=other_job.worker_group_id
                 AND other_group.project_id=other_job.project_id
               WHERE other_group.project_id=t.project_id
                 AND other_group.retirement_requested_at IS NOT NULL
                 AND other_job.id IS DISTINCT FROM j.id
                 AND other_job.deletion_state IN ('queued','running')
           ) AS project_delete_pending,
           EXISTS (
               SELECT 1 FROM vmotter.jobs other_job
               WHERE other_job.worker_group_id=t.id AND other_job.project_id=t.project_id
                 AND other_job.id IS DISTINCT FROM j.id AND other_job.deletion_state='failed'
           ) AS group_delete_failed
    FROM targets t
    LEFT JOIN vmotter.jobs j ON j.id=t.job_id
    LEFT JOIN vmotter.network_ports p ON p.id=j.network_port_id
    LEFT JOIN vmotter.network_port_bindings binding ON binding.port_id=p.id
    LEFT JOIN vmotter.network_port_evidence observed ON observed.binding_id=binding.id
    LEFT JOIN vmotter.worker_rollouts r ON r.group_id=t.id AND NOT r.completed
    LEFT JOIN vmotter.edge_policy edge ON edge.id
), classified AS (
    SELECT e.*, CASE
        WHEN deletion_state='failed' THEN 'deletion_failed'
        WHEN deletion_state='deleted' AND address IS NOT NULL AND port_released_at IS NULL
            THEN 'port_still_reserved'
        WHEN deletion_state='deleted' THEN 'deletion_recorded'
        WHEN status='failed' THEN 'provisioning_failed'
        WHEN rollout_id IS NOT NULL THEN 'active_rollout'
        WHEN deletion_state IN ('queued','running') THEN 'deletion_in_progress'
        WHEN retired_at IS NOT NULL AND job_id IS NULL THEN 'retirement_recorded'
        WHEN retirement_requested_at IS NULL THEN 'retirement_not_requested'
        WHEN status IN ('queued','running') THEN 'provisioning_in_progress'
        WHEN retirement_error IS NOT NULL THEN 'retirement_blocked'
        WHEN group_delete_failed THEN 'group_delete_failed'
        WHEN project_delete_pending THEN 'project_delete_pending'
        WHEN job_id IS NOT NULL AND vm_id IS NULL THEN 'missing_vm_identity'
        WHEN job_id IS NULL THEN 'no_job_record'
        ELSE 'awaiting_retirement'
    END AS state
    FROM evidence e
)
SELECT resource_id, job_key, jsonb_build_object(
    'cluster_id', cluster_id, 'project', project_id, 'group_id', resource_id, 'group', name, 'desired_workers', desired_count,
    'retirement_requested_at', retirement_requested_at, 'retirement_checked_at',retirement_checked_at,'retired_at', retired_at,
    'job_id', job_id, 'request_id', request_id, 'rollout_id', rollout_id,
    'provisioning_state', status, 'deletion_state', deletion_state,
    'host', host, 'vm_id', vm_id, 'node_uid', worker_node_uid, 'last_recorded_node_ready', worker_node_ready,
    'port_id', network_port_id, 'address', address, 'port_released_at', port_released_at, 'subnet_id', subnet_id,
    'port_bound_vm', port_bound_vm, 'port_bound_node', port_bound_node,
    'port_observation_state', port_observation_state, 'port_observed_at', port_observed_at,
    'compute_charged', CASE WHEN job_id IS NULL THEN NULL
        ELSE deletion_state IS DISTINCT FROM 'deleted' END,
    'dns_alias', dns_alias, 'public_hostname', public_hostname,
    'requested_root_disk_gib', root_disk_gib, 'requested_data_disk_gib', data_disk_gib,
    'job_last_finished_at', last_finished_at, 'deletion_edge_generation', deletion_edge_generation,
    'edge_generation', edge_generation, 'edge_reported_at', edge_reported_at,
    'state', state, 'next_action', CASE
        WHEN state IN ('deletion_failed','provisioning_failed','missing_vm_identity',
                       'retirement_blocked','port_still_reserved','group_delete_failed') THEN 'verify_target_resources'
        WHEN state='active_rollout' THEN 'review_rollout'
        WHEN state='project_delete_pending' THEN 'review_project_deletions'
        WHEN state='retirement_not_requested' THEN 'review_retirement_scope'
        WHEN state IN ('deletion_recorded','retirement_recorded','no_job_record') THEN 'verify_resource_absence'
        ELSE 'wait_for_reconciler'
    END
)
FROM classified
ORDER BY resource_id, job_key
-- vmotter-query: postgresql/vks_inventory.sql
SELECT jsonb_build_object(
    'id',c.id,'name',c.name,'project',c.project_id,'region',region.name,'vpc',vpc.name,
    'owner',owner.name,'created_by',creator.username,
    'zones',coalesce(placement.zones,'[]'::jsonb),'version',c.kubernetes_version,
    'state',c.observed_state,'phase',op.phase,'operation_state',op.state,'failure',op.failure_code,
    'observed_at',c.observed_at,'created_at',c.created_at,'operation_at',op.updated_at,
    'master_type',CASE WHEN master.host_id IS NULL THEN NULL WHEN internal.host_id IS NULL THEN 'external' ELSE 'internal' END,
    'master_state',host.state,'desired_workers',coalesce(groups.desired,0),'active_groups',coalesce(groups.active,0),
    'reserved_workers',workers.reserved,'provisioned_workers',workers.provisioned,
    'recorded_ready',workers.ready,'confirmed_ready',CASE WHEN observation.checked_at>now()-interval '90 seconds' THEN workers.confirmed END,
    'nodes_observed_at',observation.checked_at,'reclaiming',workers.reclaiming,'failed_workers',workers.failed
)
FROM vmotter.vks_clusters c
LEFT JOIN vmotter.resource_owners owner ON owner.id=c.project_id
LEFT JOIN vmotter.users creator ON creator.id=c.owner_user_id
LEFT JOIN vmotter.vks_node_observations observation ON observation.cluster_id=c.id AND observation.generation=c.generation
LEFT JOIN vmotter.network_regions region ON region.id=c.region_id
LEFT JOIN vmotter.vpcs vpc ON vpc.id=c.vpc_id
LEFT JOIN vmotter.vks_cluster_operations op ON op.cluster_id=c.id AND op.generation=c.generation
LEFT JOIN vmotter.vks_control_plane_reservations master ON master.cluster_id=c.id
LEFT JOIN vmotter.vks_control_plane_hosts host ON host.id=master.host_id
LEFT JOIN vmotter.vks_internal_master_vms internal ON internal.host_id=master.host_id
LEFT JOIN LATERAL (
    SELECT sum(g.desired_count) AS desired,count(*) FILTER (WHERE g.retired_at IS NULL AND g.desired_count>0) AS active
    FROM vmotter.vks_worker_groups g WHERE g.cluster_id=c.id AND g.project_id=c.project_id AND g.retired_at IS NULL
) groups ON true
LEFT JOIN LATERAL (
    SELECT count(r.id) FILTER (WHERE r.state<>'released') AS reserved,
        count(DISTINCT b.vm_id) FILTER (WHERE j.deletion_state IS DISTINCT FROM 'deleted' AND r.state<>'released') AS provisioned,
        count(r.id) FILTER (WHERE r.state='ready' AND retire.reservation_id IS NULL) AS ready,
        count(r.id) FILTER (WHERE retire.reservation_id IS NULL AND EXISTS (
            SELECT 1 FROM jsonb_to_recordset(observation.nodes) AS node(uid uuid, ready boolean, master boolean)
            WHERE node.uid=r.node_uid AND node.ready AND NOT node.master
        )) AS confirmed,
        count(retire.reservation_id) FILTER (WHERE retire.phase<>'released') AS reclaiming,
        count(r.id) FILTER (WHERE r.state='failed') AS failed
    FROM vmotter.vks_worker_groups g
    JOIN vmotter.vks_worker_reservations r ON r.group_id=g.id AND r.project_id=g.project_id
    LEFT JOIN vmotter.jobs j ON j.id=r.id AND j.managed_vks_worker_id=r.id AND j.project_id=g.project_id
    LEFT JOIN vmotter.network_port_bindings b ON b.port_id=r.port_id AND b.host_id=r.fleet_host_id AND b.vm_id::text=j.result->>'id'
    LEFT JOIN vmotter.vks_worker_retirements retire ON retire.reservation_id=r.id
    WHERE g.cluster_id=c.id AND g.project_id=c.project_id
) workers ON true
LEFT JOIN LATERAL (
    SELECT jsonb_agg(z.name ORDER BY z.name,z.id) AS zones FROM vmotter.vks_cluster_placements p
    JOIN vmotter.network_zones z ON z.id=p.zone_id WHERE p.cluster_id=c.id
) placement ON true
WHERE c.kind='managed' AND (c.observed_state='absent')=$1
  AND ($2::text IS NULL OR position(lower($2) in lower(c.name))>0
    OR position(lower($2) in lower(c.project_id))>0 OR position(lower($2) in lower(region.name))>0
    OR position(lower($2) in lower(owner.name))>0 OR position(lower($2) in lower(creator.username))>0)
  AND ($3::uuid IS NULL OR (c.created_at,c.id)<(
        SELECT cursor_row.created_at,cursor_row.id FROM vmotter.vks_clusters cursor_row
        WHERE cursor_row.id=$3 AND cursor_row.kind='managed'))
ORDER BY c.created_at DESC,c.id DESC LIMIT 51
-- vmotter-query: postgresql/vks_quotas.sql
WITH usage AS (
    SELECT scope,target,
           count(*) FILTER (WHERE state='reserved') AS reserved,
           count(*) FILTER (WHERE state='in_use') AS in_use,
           count(*) FILTER (WHERE state='reclaiming') AS reclaiming
    FROM vmotter.vks_quota_claims GROUP BY scope,target
), directory(scope,target,label,parent) AS (
    SELECT 'user',id::text,username,NULL::text FROM vmotter.users WHERE enabled
    UNION ALL SELECT 'project',id,name,NULL FROM vmotter.resource_owners
    UNION ALL SELECT 'region',id::text,name,NULL FROM vmotter.network_regions
    UNION ALL SELECT 'vpc',v.id::text,v.name,r.name || ' / ' || owner.name
        FROM vmotter.vpcs v JOIN vmotter.network_regions r ON r.id=v.region_id
        JOIN vmotter.resource_owners owner ON owner.id=v.project_id
    UNION ALL SELECT 'zone',z.id::text,z.name,r.name
        FROM vmotter.network_zones z JOIN vmotter.network_regions r ON r.id=z.region_id
), targets AS (
    SELECT scope,target FROM vmotter.vks_quota_policies
    UNION SELECT scope,target FROM usage
    UNION SELECT scope,target FROM directory
    UNION SELECT scope,'' FROM (VALUES ('user'),('project'),('region'),('vpc'),('zone')) defaults(scope)
), listing AS (
    SELECT t.scope,t.target,info.label,info.parent,p.maximum AS configured_maximum,
           coalesce(p.maximum,d.maximum) AS maximum,
           CASE WHEN t.target='' AND t.scope<>'global' THEN NULL ELSE coalesce(u.reserved,0) END AS reserved,
           CASE WHEN t.target='' AND t.scope<>'global' THEN NULL ELSE coalesce(u.in_use,0) END AS in_use,
           CASE WHEN t.target='' AND t.scope<>'global' THEN NULL ELSE coalesce(u.reclaiming,0) END AS reclaiming,
           p.updated_at
    FROM targets t
    LEFT JOIN vmotter.vks_quota_policies p USING (scope,target)
    LEFT JOIN vmotter.vks_quota_policies d ON d.scope=t.scope AND d.target=''
    LEFT JOIN usage u ON u.scope=t.scope AND u.target=t.target
    LEFT JOIN directory info ON info.scope=t.scope AND info.target=t.target
), recent AS (
    SELECT * FROM vmotter.vks_quota_changes ORDER BY revision DESC LIMIT 50
)
SELECT jsonb_build_object(
    'zone_accounting', 'control_plane',
    'revision', g.revision, 'checked_at', now(),
    'policies', (SELECT jsonb_agg(to_jsonb(l) || jsonb_build_object(
        'remaining', CASE WHEN l.maximum IS NOT NULL AND l.reserved IS NOT NULL
            THEN greatest(0,l.maximum-l.reserved-l.in_use-l.reclaiming) END,
        'over_limit', CASE WHEN l.maximum IS NOT NULL AND l.reserved IS NOT NULL
            THEN greatest(0,l.reserved+l.in_use+l.reclaiming-l.maximum) END
        ) ORDER BY l.scope,l.target) FROM listing l),
    'changes', coalesce((SELECT jsonb_agg(to_jsonb(r) ORDER BY r.revision DESC) FROM recent r),'[]'::jsonb)
)
FROM vmotter.vks_quota_policies g WHERE g.scope='global' AND g.target=''
-- vmotter-query: postgresql/vks_supply.sql
-- Only the default managed cluster provisions worker groups. Other reports
-- describe external clusters and cannot prove delivery of these VMs.
WITH active AS (
    SELECT j.*, count(*) OVER (PARTITION BY j.result->>'id') AS copies
    FROM vmotter.jobs j
    WHERE j.status = 'succeeded' AND j.deletion_state IS NULL
      AND j.result->>'id' IS NOT NULL
), ready AS (
    SELECT item->>'uid' AS uid, item->>'vm_id' AS vm
    FROM jsonb_array_elements($1::jsonb) item
    WHERE item->'ready' = 'true'::jsonb
)
SELECT g.id, coalesce(g.display_name, g.id) AS name, g.project_id, g.desired_count,
       count(j.id) AS provisioned,
       CASE WHEN $1::jsonb IS NOT NULL THEN count(r.uid) END AS confirmed_ready,
       coalesce(sum(j.vcpus),0) AS cpu, coalesce(sum(j.memory_mib),0) AS memory,
       coalesce(sum(j.root_disk_gib::bigint + j.data_disk_gib),0)::bigint AS disk
FROM vmotter.worker_group g
LEFT JOIN active j ON j.worker_group_id=g.id AND j.project_id=g.project_id AND j.vks_cluster_id=g.cluster_id AND j.copies=1
LEFT JOIN ready r ON r.vm=j.result->>'id' AND r.uid=j.worker_node_uid
WHERE g.retired_at IS NULL
GROUP BY g.id, g.project_id, g.desired_count
ORDER BY g.project_id,g.id
-- vmotter-query: clickhouse/journal_installation_metrics.sql
ALTER TABLE observation_journal_v1 DROP CONSTRAINT IF EXISTS journal_kind;
ALTER TABLE observation_journal_v1 ADD CONSTRAINT journal_kind
    CHECK kind IN ('event', 'audit', 'traffic', 'installation_metric');
-- vmotter-query: clickhouse/journal_v1.sql
CREATE TABLE IF NOT EXISTS observation_journal_v1
(
    installation_id UUID,
    id Int64,
    kind LowCardinality(String),
    project_id Nullable(UUID),
    resource_id UUID,
    action LowCardinality(String),
    occurred_at_ms Int64,
    data Nullable(String),
    CONSTRAINT journal_kind CHECK kind IN ('event', 'audit', 'traffic', 'installation_metric')
)
ENGINE = MergeTree
ORDER BY (installation_id, id)
TTL fromUnixTimestamp64Milli(occurred_at_ms, 'UTC')
    + toIntervalDay(if(kind = 'audit', 365, 30)) DELETE;

CREATE TABLE IF NOT EXISTS observation_journal_checkpoint_v1
(
    installation_id UUID,
    checkpoint SimpleAggregateFunction(max, Int64)
)
ENGINE = AggregatingMergeTree
ORDER BY installation_id;

CREATE TABLE IF NOT EXISTS observation_traffic_fragments_v1
(
    installation_id UUID,
    project_id UUID,
    source_id LowCardinality(String),
    event_id UUID,
    balancer_id UUID,
    hostname LowCardinality(String),
    minute_ms UInt64,
    requests UInt64,
    errors_5xx UInt64,
    received_bytes UInt64,
    sent_bytes UInt64
)
ENGINE = MergeTree
ORDER BY (installation_id, project_id, balancer_id, minute_ms, source_id, event_id)
TTL fromUnixTimestamp64Milli(toInt64(minute_ms), 'UTC') + INTERVAL 2 DAY DELETE;
-- vmotter-query: clickhouse/logs_v1.sql
CREATE TABLE IF NOT EXISTS observation_serial_logs_v1
(
    installation_id UUID,
    project_id UUID,
    resource_id UUID,
    generation UInt64,
    event_id UUID,
    observed_at_ms UInt64,
    code LowCardinality(String),
    text Nullable(String)
)
ENGINE = MergeTree
ORDER BY (installation_id, project_id, resource_id, generation, observed_at_ms, event_id)
TTL toDateTime(intDiv(observed_at_ms, 1000)) + INTERVAL 3 DAY;
-- vmotter-query: clickhouse/metrics_range_v1.sql
-- Keep deduplication independent of background merges. Conflicting payloads
-- and competing event IDs at the same timestamp must never contribute to rates.
SELECT
    generation,
    sampled_at_ms,
    min(received_at_ms) AS first_received_at_ms,
    min(source_event_id) AS event_id,
    tupleElement(min(sample), 1) AS cpu_time_ns,
    tupleElement(min(sample), 2) AS vcpus,
    tupleElement(min(sample), 3) AS network_rx_bytes,
    tupleElement(min(sample), 4) AS network_tx_bytes,
    tupleElement(min(sample), 5) AS disk_read_bytes,
    tupleElement(min(sample), 6) AS disk_write_bytes,
    tupleElement(min(sample), 7) AS disk_read_requests,
    tupleElement(min(sample), 8) AS disk_write_requests,
    tupleElement(min(sample), 9) AS host_memory_total_bytes,
    tupleElement(min(sample), 10) AS host_memory_available_bytes,
    tupleElement(min(sample), 11) AS service_errors
FROM
(
    SELECT
        generation, sampled_at_ms, event_id AS source_event_id, received_at_ms,
        tuple(cpu_time_ns, vcpus, network_rx_bytes, network_tx_bytes,
              disk_read_bytes, disk_write_bytes, disk_read_requests, disk_write_requests, host_memory_total_bytes, host_memory_available_bytes, service_errors) AS sample
    FROM observation_metrics_v1
    WHERE installation_id = {installation_id:UUID}
      AND project_id = {project_id:UUID}
      AND kind = {kind:String}
      AND resource_id = {resource_id:UUID}
      AND generation IN {generations:Array(UInt64)}
      AND sampled_at_ms >= {from_ms:UInt64}
      AND sampled_at_ms < {to_ms:UInt64}
)
GROUP BY generation, sampled_at_ms
HAVING uniqExact(source_event_id) = 1 AND uniqExact(sample) = 1
ORDER BY sampled_at_ms, event_id
SETTINGS max_threads = 1,
         max_execution_time = 2,
         max_rows_to_read = 1000000,
         max_result_rows = 86402,
         output_format_json_quote_64bit_integers = 1
FORMAT JSONEachRow
-- vmotter-query: clickhouse/metrics_v1.sql
CREATE TABLE IF NOT EXISTS observation_metrics_v1
(
    installation_id UUID,
    project_id UUID,
    resource_id UUID,
    generation UInt64,
    kind Enum8('instance_metrics' = 1, 'host_metrics' = 2, 'service_metrics' = 3),
    source_id LowCardinality(String),
    event_id UUID,
    sampled_at_ms UInt64,
    received_at_ms UInt64,
    cpu_time_ns Nullable(UInt64),
    vcpus Nullable(UInt32),
    network_rx_bytes Nullable(UInt64),
    network_tx_bytes Nullable(UInt64),
    disk_read_bytes Nullable(UInt64),
    disk_write_bytes Nullable(UInt64),
    disk_read_requests Nullable(UInt64),
    disk_write_requests Nullable(UInt64),
    host_memory_total_bytes Nullable(UInt64),
    host_memory_available_bytes Nullable(UInt64),
    guest_memory_bytes Nullable(UInt64),
    service_requests Nullable(UInt64),
    service_errors Nullable(UInt64)
)
ENGINE = MergeTree
PARTITION BY toDate(fromUnixTimestamp64Milli(toInt64(sampled_at_ms), 'UTC'))
ORDER BY (installation_id, project_id, kind, resource_id, generation, sampled_at_ms, event_id)
TTL fromUnixTimestamp64Milli(toInt64(sampled_at_ms), 'UTC') + INTERVAL 2 DAY DELETE
-- vmotter-query: clickhouse/instance_samples.sql
CREATE DATABASE IF NOT EXISTS vmotter;

CREATE TABLE IF NOT EXISTS vmotter.instance_samples (
    project_id String,
    vm_id UUID,
    sampled_at_ms UInt64,
    cpu_time_ns Nullable(UInt64),
    vcpus Nullable(UInt32),
    network_rx_bytes Nullable(UInt64),
    network_tx_bytes Nullable(UInt64),
    disk_read_bytes Nullable(UInt64),
    disk_write_bytes Nullable(UInt64),
    disk_read_requests Nullable(UInt64),
    disk_write_requests Nullable(UInt64)
)
ENGINE = ReplacingMergeTree
PARTITION BY toYYYYMM(fromUnixTimestamp64Milli(toInt64(sampled_at_ms)))
ORDER BY (project_id, vm_id, sampled_at_ms)
TTL toDateTime(fromUnixTimestamp64Milli(toInt64(sampled_at_ms))) + INTERVAL 2 DAY;
-- vmotter-query: clickhouse/load_balancer_samples.sql
CREATE DATABASE IF NOT EXISTS vmotter;

CREATE TABLE IF NOT EXISTS vmotter.load_balancer_samples (
    project_id String,
    load_balancer_id UUID,
    hostname String,
    window_start UInt64,
    requests UInt64,
    received_bytes UInt64,
    sent_bytes UInt64,
    errors_5xx UInt64
)
ENGINE = ReplacingMergeTree
PARTITION BY toYYYYMM(toDateTime(window_start))
ORDER BY (project_id, load_balancer_id, hostname, window_start)
TTL toDateTime(window_start) + INTERVAL 2 DAY;
