CREATE TABLE IF NOT EXISTS vmotter.viewer_sessions (
    token_hash bytea PRIMARY KEY CHECK (octet_length(token_hash) = 32),
    expires_at timestamptz NOT NULL,
    credential_fingerprint bytea NOT NULL CHECK (octet_length(credential_fingerprint) = 32)
);
