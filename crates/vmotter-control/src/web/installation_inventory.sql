SELECT p.id, p.name, p.roles, h.id AS worker_id, h.worker_name,
       extract(epoch FROM h.installed_at)::bigint AS installed_at, h.version,
       r.id AS region_id, r.name AS region, z.id AS zone_id, z.name AS zone,
       s.id AS site_id, s.name AS site
FROM vmotter.physical_servers p
LEFT JOIN vmotter.fleet_hosts h ON h.id=p.worker_id
LEFT JOIN vmotter.fleet_sites s ON s.id=coalesce(h.site_id,p.site_id)
LEFT JOIN vmotter.network_zones z ON z.id=s.zone_id
LEFT JOIN vmotter.network_regions r ON r.id=z.region_id
