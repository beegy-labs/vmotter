ALTER TABLE vmotter.vks_cluster_operations
    ADD COLUMN IF NOT EXISTS master_quarantined_at timestamptz;

CREATE OR REPLACE VIEW vmotter.vks_retirement_preflight_work AS
SELECT deletion_id,work FROM vmotter.vks_credential_retirement_work
UNION ALL
SELECT w.deletion_id,(w.work-'retire_credentials')
    || jsonb_build_object('backup',w.work->'retire_credentials')
FROM vmotter.vks_retirement_preflight_hosts w
JOIN vmotter.vks_cluster_operations op ON op.id=w.deletion_id
WHERE op.credentials_retired_at IS NOT NULL AND op.backup_verified_at IS NULL
UNION ALL
SELECT w.deletion_id,(w.work-'retire_credentials')
    || jsonb_build_object('quarantine',w.work->'retire_credentials','expected_backup',op.backup_evidence)
FROM vmotter.vks_retirement_preflight_hosts w
JOIN vmotter.vks_clusters_ready_for_master_retirement ready ON ready.deletion_id=w.deletion_id
JOIN vmotter.vks_cluster_operations op ON op.id=w.deletion_id
WHERE op.master_quarantined_at IS NULL;

CREATE OR REPLACE FUNCTION vmotter.record_vks_master_quarantine(op_id uuid, token uuid, checked_work jsonb)
RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
    changed record;
    owner uuid;
BEGIN
    -- Take the host lock before rechecking the work's revision and prerequisites.
    PERFORM 1 FROM vmotter.vks_control_plane_hosts h
    WHERE h.id=(checked_work->>'host_id')::uuid FOR UPDATE;

    UPDATE vmotter.vks_cluster_operations op
    SET master_quarantined_at=clock_timestamp(),updated_at=clock_timestamp()
    FROM vmotter.vks_retirement_preflight_work w
    WHERE op.id=op_id AND op.lease_token=token AND op.lease_until>clock_timestamp()
      AND w.deletion_id=op.id AND w.work=checked_work AND w.work ? 'quarantine'
    RETURNING op.actor_user_id INTO owner;
    IF NOT FOUND THEN RETURN false; END IF;

    UPDATE vmotter.vks_control_plane_hosts h
    SET state='quarantined',revision=revision+1,verified_by=NULL,verified_at=NULL,verification_reference=NULL
    WHERE h.id=(checked_work->>'host_id')::uuid AND h.revision=(checked_work->>'host_revision')::bigint
    RETURNING h.id,h.revision INTO changed;
    IF NOT FOUND THEN RAISE EXCEPTION 'VKS Master revision changed during quarantine'; END IF;

    INSERT INTO vmotter.vks_control_plane_host_events(host_id,revision,state,actor_id,reference)
    VALUES (changed.id,changed.revision,'quarantined',owner,'Deletion operation '||op_id::text);
    RETURN true;
END;
$$;
