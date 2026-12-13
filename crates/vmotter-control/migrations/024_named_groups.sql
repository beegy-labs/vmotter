DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM information_schema.columns WHERE table_schema = 'vmotter'
               AND table_name = 'worker_group' AND column_name = 'id' AND data_type = 'boolean') THEN
        ALTER TABLE vmotter.worker_group DROP CONSTRAINT worker_group_id_check,
            ALTER COLUMN id DROP DEFAULT;
        ALTER TABLE vmotter.worker_group ALTER COLUMN id TYPE text USING 'default'::text;
        ALTER TABLE vmotter.worker_group ALTER COLUMN id SET DEFAULT 'default';
    END IF;
END $$;
ALTER TABLE vmotter.jobs ADD COLUMN IF NOT EXISTS worker_group_id text REFERENCES vmotter.worker_group(id);
UPDATE vmotter.jobs SET worker_group_id = 'default'
WHERE worker_release_id IS NOT NULL AND worker_group_id IS NULL;
ALTER TABLE vmotter.worker_rollouts ADD COLUMN IF NOT EXISTS group_id text NOT NULL DEFAULT 'default'
    REFERENCES vmotter.worker_group(id);
