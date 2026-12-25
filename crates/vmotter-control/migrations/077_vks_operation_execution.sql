ALTER TABLE vmotter.vks_cluster_operations
    ADD COLUMN IF NOT EXISTS phase text NOT NULL DEFAULT 'preflight'
        CHECK (phase IN ('preflight','bootstrap','verify','complete')),
    ADD COLUMN IF NOT EXISTS lease_token uuid,
    ADD COLUMN IF NOT EXISTS lease_until timestamptz,
    ADD COLUMN IF NOT EXISTS retry_after timestamptz NOT NULL DEFAULT now(),
    ADD COLUMN IF NOT EXISTS attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    ADD COLUMN IF NOT EXISTS execution_host_revision bigint,
    ADD COLUMN IF NOT EXISTS failure_code text,
    ADD COLUMN IF NOT EXISTS updated_at timestamptz NOT NULL DEFAULT now();

ALTER TABLE vmotter.vks_clusters
    ADD COLUMN IF NOT EXISTS control_plane_ca_fingerprint text
        CHECK (control_plane_ca_fingerprint ~ '^SHA256:[A-Za-z0-9+/]{43}$');

CREATE INDEX IF NOT EXISTS vks_cluster_operations_pending
    ON vmotter.vks_cluster_operations(retry_after,created_at,id)
    WHERE kind='create' AND state IN ('queued','running');

CREATE TABLE IF NOT EXISTS vmotter.vks_operation_attempts (
    operation_id uuid NOT NULL REFERENCES vmotter.vks_cluster_operations(id),
    attempt integer NOT NULL CHECK (attempt > 0),
    phase text NOT NULL,
    mode text NOT NULL CHECK (mode IN ('apply','inspect')),
    host_revision bigint NOT NULL,
    started_at timestamptz NOT NULL DEFAULT now(),
    ended_at timestamptz,
    result text CHECK (result IN ('complete','blocked','inspection_required','lease_expired')),
    PRIMARY KEY (operation_id,attempt)
);
