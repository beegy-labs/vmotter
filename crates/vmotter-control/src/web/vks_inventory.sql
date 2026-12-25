SELECT jsonb_build_object(
    'id',c.id,'name',c.name,'project',c.project_id,'region',region.name,'vpc',vpc.name,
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
    OR position(lower($2) in lower(c.project_id))>0 OR position(lower($2) in lower(region.name))>0)
  AND ($3::uuid IS NULL OR (c.created_at,c.id)<(
        SELECT cursor_row.created_at,cursor_row.id FROM vmotter.vks_clusters cursor_row
        WHERE cursor_row.id=$3 AND cursor_row.kind='managed'))
ORDER BY c.created_at DESC,c.id DESC LIMIT 51
