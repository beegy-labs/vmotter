CREATE TABLE IF NOT EXISTS vmotter.users (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    username text NOT NULL UNIQUE CHECK (length(username) BETWEEN 1 AND 100),
    password_hash text,
    installation_role text CHECK (installation_role IN ('admin','viewer')),
    legacy_project text UNIQUE REFERENCES vmotter.projects(id) ON DELETE CASCADE,
    enabled boolean NOT NULL DEFAULT true,
    version bigint NOT NULL DEFAULT 1 CHECK (version > 0),
    CHECK ((password_hash IS NULL) = (legacy_project IS NOT NULL)),
    CHECK (legacy_project IS NULL OR installation_role IS NULL)
);

CREATE TABLE IF NOT EXISTS vmotter.project_members (
    project_id text NOT NULL REFERENCES vmotter.projects(id) ON DELETE CASCADE,
    user_id uuid NOT NULL REFERENCES vmotter.users(id) ON DELETE CASCADE,
    role text NOT NULL CHECK (role IN ('operator','viewer')),
    PRIMARY KEY (project_id,user_id)
);

CREATE TABLE IF NOT EXISTS vmotter.user_sessions (
    token_hash bytea PRIMARY KEY CHECK (octet_length(token_hash)=32),
    user_id uuid NOT NULL REFERENCES vmotter.users(id) ON DELETE CASCADE,
    project_id text,
    expires_at timestamptz NOT NULL,
    FOREIGN KEY (project_id,user_id) REFERENCES vmotter.project_members(project_id,user_id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS user_sessions_user_expiry ON vmotter.user_sessions(user_id,expires_at DESC);

INSERT INTO vmotter.users(username,legacy_project)
SELECT username,project_id FROM vmotter.project_accounts
ON CONFLICT (legacy_project) DO NOTHING;

INSERT INTO vmotter.project_members(project_id,user_id,role)
SELECT legacy_project,id,'operator' FROM vmotter.users WHERE legacy_project IS NOT NULL
ON CONFLICT DO NOTHING;

CREATE OR REPLACE FUNCTION vmotter.sync_legacy_observation_account()
RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE account_id uuid;
BEGIN
    IF TG_OP='DELETE' THEN
        DELETE FROM vmotter.users WHERE legacy_project=OLD.project_id;
        RETURN NULL;
    END IF;
    INSERT INTO vmotter.users(username,legacy_project)
    VALUES(NEW.username,NEW.project_id)
    ON CONFLICT (legacy_project) DO UPDATE SET username=EXCLUDED.username, version=vmotter.users.version+1
    RETURNING id INTO account_id;
    INSERT INTO vmotter.project_members(project_id,user_id,role)
    VALUES(NEW.project_id,account_id,'operator') ON CONFLICT DO NOTHING;
    RETURN NULL;
END;
$$;

DROP TRIGGER IF EXISTS sync_legacy_observation_account ON vmotter.project_accounts;
CREATE TRIGGER sync_legacy_observation_account AFTER INSERT OR UPDATE OR DELETE ON vmotter.project_accounts
    FOR EACH ROW EXECUTE FUNCTION vmotter.sync_legacy_observation_account();
