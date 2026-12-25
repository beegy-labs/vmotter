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
