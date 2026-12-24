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
