ALTER TABLE observation_journal_v1 DROP CONSTRAINT IF EXISTS journal_kind;
ALTER TABLE observation_journal_v1 ADD CONSTRAINT journal_kind
    CHECK kind IN ('event', 'audit', 'traffic', 'installation_metric');
