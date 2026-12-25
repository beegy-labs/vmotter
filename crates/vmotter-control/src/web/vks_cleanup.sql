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
