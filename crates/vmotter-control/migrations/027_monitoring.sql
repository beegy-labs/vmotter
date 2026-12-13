ALTER TABLE vmotter.jobs ADD COLUMN IF NOT EXISTS monitoring_slot integer;
CREATE UNIQUE INDEX IF NOT EXISTS monitoring_slot_unique
    ON vmotter.jobs (dns_region, monitoring_slot)
    WHERE monitoring_slot IS NOT NULL;

CREATE TABLE IF NOT EXISTS vmotter.monitoring (
    region text PRIMARY KEY,
    vm_count integer NOT NULL CHECK (vm_count >= 0)
);

ALTER TABLE vmotter.monitoring
    ADD COLUMN IF NOT EXISTS applied_vm_count integer,
    ADD COLUMN IF NOT EXISTS applied_manifest jsonb,
    ADD COLUMN IF NOT EXISTS deployment_error text;
