ALTER TABLE vmotter.vks_clusters
    ADD COLUMN IF NOT EXISTS web_hostname text UNIQUE
        CHECK (web_hostname IS NULL OR (
            kind='managed' AND length(web_hostname)<=253
            AND web_hostname LIKE 'vks-'||replace(id::text,'-','')||'.%'
        ));
