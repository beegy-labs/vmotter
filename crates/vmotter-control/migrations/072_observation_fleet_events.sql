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
