CREATE TABLE IF NOT EXISTS vmotter.observation_registration (
    id uuid PRIMARY KEY,
    host_id uuid NOT NULL REFERENCES vmotter.fleet_hosts(id),
    role text NOT NULL CHECK (role IN ('node', 'monitor')),
    token_hash bytea NOT NULL UNIQUE CHECK (octet_length(token_hash)=32),
    expires_at_ms bigint NOT NULL,
    host_collector boolean NOT NULL DEFAULT false CHECK (NOT host_collector OR role='node'),
    revoked boolean NOT NULL DEFAULT false,
    csr_hash bytea CHECK (csr_hash IS NULL OR octet_length(csr_hash)=32),
    certificate bytea,
    certificate_sha256 bytea UNIQUE CHECK (certificate_sha256 IS NULL OR octet_length(certificate_sha256)=32),
    certificate_until_ms bigint,
    previous_sha256 bytea CHECK (previous_sha256 IS NULL OR octet_length(previous_sha256)=32),
    previous_until_ms bigint,
    CHECK (num_nonnulls(csr_hash, certificate, certificate_sha256, certificate_until_ms) IN (0,4))
);

CREATE INDEX IF NOT EXISTS observation_registration_host
    ON vmotter.observation_registration (host_id, role) WHERE NOT revoked;


CREATE UNIQUE INDEX IF NOT EXISTS observation_registration_one_active
    ON vmotter.observation_registration(host_id,role) WHERE NOT revoked AND certificate IS NOT NULL;
