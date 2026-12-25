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
