-- An empty target is the installation or the default for one scope.
DO $$
BEGIN
    IF to_regclass('vmotter.vks_quota_policies') IS NULL THEN
        CREATE TABLE vmotter.vks_quota_policies (
            scope text NOT NULL CHECK (scope IN ('global','user','project','region','vpc','zone')),
            target text NOT NULL CHECK (scope <> 'global' OR target = ''),
            maximum bigint NOT NULL CHECK (maximum >= 0),
            revision bigint NOT NULL DEFAULT 1 CHECK (revision > 0),
            updated_at timestamptz NOT NULL DEFAULT now(),
            PRIMARY KEY (scope, target)
        );
        INSERT INTO vmotter.vks_quota_policies(scope,target,maximum) VALUES ('global','',2);
    END IF;
END;
$$;

CREATE TABLE IF NOT EXISTS vmotter.vks_cluster_placements (
    cluster_id uuid NOT NULL REFERENCES vmotter.vks_clusters(id),
    zone_id uuid NOT NULL REFERENCES vmotter.network_zones(id),
    PRIMARY KEY (cluster_id, zone_id)
);

CREATE TABLE IF NOT EXISTS vmotter.vks_quota_claims (
    cluster_id uuid NOT NULL REFERENCES vmotter.vks_clusters(id),
    scope text NOT NULL CHECK (scope IN ('global','user','project','region','vpc','zone')),
    target text NOT NULL CHECK ((scope = 'global') = (target = '')),
    state text NOT NULL DEFAULT 'reserved' CHECK (state IN ('reserved','in_use','reclaiming')),
    PRIMARY KEY (cluster_id, scope, target)
);
CREATE INDEX IF NOT EXISTS vks_quota_usage ON vmotter.vks_quota_claims(scope,target,state);

CREATE TABLE IF NOT EXISTS vmotter.vks_quota_changes (
    revision bigint PRIMARY KEY,
    scope text NOT NULL,
    target text NOT NULL,
    old_maximum bigint,
    new_maximum bigint,
    actor_id uuid NOT NULL,
    reason text NOT NULL CHECK (length(btrim(reason)) BETWEEN 1 AND 512),
    changed_at timestamptz NOT NULL DEFAULT now()
);

-- Call inside the same transaction as placement, real resource reservations and job creation.
-- A later allocator supplies those steps. This function never dispatches work.
CREATE OR REPLACE FUNCTION vmotter.reserve_vks_quota(cluster uuid, zones uuid[])
RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    entry vmotter.vks_clusters%ROWTYPE;
    exceeded record;
BEGIN
    IF current_setting('transaction_isolation') <> 'read committed' THEN
        RAISE EXCEPTION 'VKS reservations require read committed isolation' USING ERRCODE = '25000';
    END IF;
    PERFORM 1 FROM vmotter.vks_quota_policies WHERE scope='global' AND target='' FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'VKS installation quota is missing' USING ERRCODE = '55000';
    END IF;

    SELECT * INTO entry FROM vmotter.vks_clusters
    WHERE id=cluster AND kind='managed' AND desired_state='present'
      AND observed_state IN ('unknown','provisioning','ready','degraded') FOR UPDATE;
    IF NOT FOUND OR coalesce(cardinality(zones),0)=0 OR EXISTS (
        SELECT 1 FROM unnest(zones) AS z(id)
        WHERE NOT EXISTS (SELECT 1 FROM vmotter.subnets s
            WHERE s.zone_id=z.id AND s.vpc_id=entry.vpc_id AND s.region_id=entry.region_id)
    ) THEN
        RAISE EXCEPTION 'Invalid VKS cluster or zone placement' USING ERRCODE = '22023';
    END IF;

    -- New claims participate together. An exception rolls back all of them.
    WITH requested(scope,target) AS (
        VALUES ('global',''), ('project',entry.project_id), ('user',entry.owner_user_id::text),
               ('region',entry.region_id::text), ('vpc',entry.vpc_id::text)
        UNION ALL
        SELECT DISTINCT 'zone', id::text FROM unnest(zones) AS z(id)
    ), added AS (
        INSERT INTO vmotter.vks_quota_claims(cluster_id,scope,target)
        SELECT cluster,r.scope,r.target FROM requested r
        ON CONFLICT (cluster_id,scope,target) DO NOTHING
        RETURNING scope,target
    )
    SELECT a.scope,a.target INTO exceeded FROM added a
    LEFT JOIN vmotter.vks_quota_policies exact ON exact.scope=a.scope AND exact.target=a.target
    LEFT JOIN vmotter.vks_quota_policies defaults ON defaults.scope=a.scope AND defaults.target=''
    WHERE (SELECT count(*) FROM vmotter.vks_quota_claims c WHERE c.scope=a.scope AND c.target=a.target)
          >= coalesce(exact.maximum,defaults.maximum)
    ORDER BY a.scope,a.target LIMIT 1;

    IF FOUND THEN
        RAISE EXCEPTION 'VKS cluster quota exceeded for %', exceeded.scope USING ERRCODE = 'P7401', DETAIL = exceeded.scope;
    END IF;

    INSERT INTO vmotter.vks_cluster_placements(cluster_id,zone_id)
    SELECT cluster,id FROM unnest(zones) AS z(id) ON CONFLICT DO NOTHING;
END;
$$;
