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
