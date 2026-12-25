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
