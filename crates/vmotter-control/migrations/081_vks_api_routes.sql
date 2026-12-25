ALTER TABLE vmotter.vks_clusters
    ADD COLUMN IF NOT EXISTS api_hostname text UNIQUE,
    ADD COLUMN IF NOT EXISTS api_tls_generation bigint
        CHECK (api_tls_generation IS NULL OR (api_hostname IS NOT NULL AND api_tls_generation>0));
