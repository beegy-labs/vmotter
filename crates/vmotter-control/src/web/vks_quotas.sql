WITH usage AS (
    SELECT scope,target,
           count(*) FILTER (WHERE state='reserved') AS reserved,
           count(*) FILTER (WHERE state='in_use') AS in_use,
           count(*) FILTER (WHERE state='reclaiming') AS reclaiming
    FROM vmotter.vks_quota_claims GROUP BY scope,target
), directory(scope,target,label,parent) AS (
    SELECT 'user',id::text,username,NULL::text FROM vmotter.users WHERE enabled
    UNION ALL SELECT 'project',id,id,NULL FROM vmotter.projects
    UNION ALL SELECT 'region',id::text,name,NULL FROM vmotter.network_regions
    UNION ALL SELECT 'vpc',v.id::text,v.name,r.name || ' / ' || v.project_id
        FROM vmotter.vpcs v JOIN vmotter.network_regions r ON r.id=v.region_id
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
