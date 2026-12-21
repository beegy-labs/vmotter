use super::auth::{self, Role};
use anyhow::{Result, ensure};
use postgres::{GenericClient, Transaction};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub(crate) struct Session {
    pub user_id: Uuid,
    pub role: Role,
    pub project: Option<String>,
    pub read_only: bool,
}

pub(crate) fn managed_cookie(cookie: Uuid) -> bool {
    cookie.get_version_num() == 8
}

fn session_cookie() -> Uuid {
    let mut bytes = *Uuid::new_v4().as_bytes();
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    Uuid::from_bytes(bytes)
}

pub(crate) fn session(client: &mut impl GenericClient, key: &[u8; 32]) -> Result<Option<Session>> {
    let row = client.query_opt(
        "SELECT u.id,u.installation_role,s.project_id,m.role
         FROM vmotter.user_sessions s JOIN vmotter.users u ON u.id=s.user_id
         LEFT JOIN vmotter.project_members m ON m.project_id=s.project_id AND m.user_id=s.user_id
         WHERE s.token_hash=$1 AND s.expires_at>clock_timestamp() AND u.enabled
           AND (s.project_id IS NULL AND u.installation_role IS NOT NULL OR m.role IS NOT NULL)",
        &[&&key[..]],
    )?;
    Ok(row.map(|row| {
        let project: Option<String> = row.get(2);
        let role = if project.is_some() {
            Role::Project
        } else if row.get::<_, &str>(1) == "admin" {
            Role::Admin
        } else {
            Role::Viewer
        };
        Session {
            user_id: row.get(0),
            read_only: role == Role::Viewer || row.get::<_, Option<&str>>(3) == Some("viewer"),
            role,
            project,
        }
    }))
}

fn start_session(tx: &mut Transaction<'_>, user: Uuid, project: Option<&str>) -> Result<Uuid> {
    let cookie = session_cookie();
    let hash = auth::session_hash(cookie);
    tx.execute(
        "DELETE FROM vmotter.user_sessions WHERE user_id=$1 AND expires_at<=clock_timestamp()",
        &[&user],
    )?;
    tx.execute(
        "INSERT INTO vmotter.user_sessions(token_hash,user_id,project_id,expires_at)
         VALUES($1,$2,$3,clock_timestamp() + interval '8 hours')",
        &[&&hash[..], &user, &project],
    )?;
    tx.execute(
        "DELETE FROM vmotter.user_sessions WHERE token_hash IN
         (SELECT token_hash FROM vmotter.user_sessions WHERE user_id=$1 ORDER BY expires_at DESC OFFSET 32)",
        &[&user],
    )?;
    Ok(cookie)
}

pub(crate) enum Login {
    Legacy,
    Rejected,
    Managed(Uuid),
}

pub(crate) fn login(
    tx: &mut Transaction<'_>,
    username: &str,
    password: &str,
    admin_surface: bool,
) -> Result<Login> {
    let Some(row) = tx.query_opt(
        "SELECT id,password_hash,installation_role,enabled FROM vmotter.users
         WHERE username=$1 AND legacy_project IS NULL FOR UPDATE",
        &[&username],
    )?
    else {
        return Ok(Login::Legacy);
    };
    if !row.get::<_, bool>(3) || !auth::verify_argon2(password, row.get(1)) {
        return Ok(Login::Rejected);
    }
    let user: Uuid = row.get(0);
    let installation_role: Option<&str> = row.get(2);
    let project = if admin_surface {
        if installation_role.is_none() {
            return Ok(Login::Rejected);
        }
        None
    } else if installation_role == Some("admin") {
        None
    } else {
        let Some(row) = tx.query_opt(
            "SELECT project_id FROM vmotter.project_members WHERE user_id=$1 ORDER BY project_id LIMIT 1", &[&user],
        )? else { return Ok(Login::Rejected) };
        Some(row.get::<_, String>(0))
    };
    Ok(Login::Managed(start_session(tx, user, project.as_deref())?))
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum InstallationRole {
    Admin,
    Viewer,
}

impl InstallationRole {
    fn name(&self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::Viewer => "viewer",
        }
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ProjectRole {
    Operator,
    Viewer,
}

impl ProjectRole {
    fn name(self) -> &'static str {
        match self {
            Self::Operator => "operator",
            Self::Viewer => "viewer",
        }
    }
}

#[derive(Serialize)]
pub(crate) struct User {
    id: Uuid,
    username: String,
    enabled: bool,
    installation_role: Option<String>,
    legacy_project: Option<String>,
    version: i64,
    memberships: serde_json::Value,
}

impl User {
    fn from_row(row: postgres::Row) -> Self {
        Self {
            id: row.get(0),
            username: row.get(1),
            enabled: row.get(2),
            installation_role: row.get(3),
            legacy_project: row.get(4),
            version: row.get(5),
            memberships: row.try_get(6).unwrap_or_else(|_| serde_json::json!([])),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Create {
    username: String,
    password: String,
    installation_role: Option<InstallationRole>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Update {
    pub version: i64,
    pub enabled: bool,
    pub installation_role: Option<InstallationRole>,
    pub password: Option<String>,
}

#[derive(Debug)]
pub(crate) enum Failure {
    Missing,
    Conflict,
    Invalid,
    Error(anyhow::Error),
}

impl From<anyhow::Error> for Failure {
    fn from(error: anyhow::Error) -> Self {
        Self::Error(error)
    }
}

impl From<postgres::Error> for Failure {
    fn from(error: postgres::Error) -> Self {
        if error.code() == Some(&postgres::error::SqlState::UNIQUE_VIOLATION) {
            return Self::Conflict;
        }
        Self::Error(error.into())
    }
}

fn password_hash(password: &str) -> Result<String, Failure> {
    if password.chars().count() < auth::PASSWORD_MIN_CHARACTERS
        || password.len() > auth::PASSWORD_MAX_BYTES
    {
        return Err(Failure::Invalid);
    }
    auth::hash_password(password).map_err(Failure::Error)
}

pub(crate) fn list() -> Result<Vec<User>> {
    Ok(crate::storage::connect()?
        .query(
            "SELECT u.id,u.username,u.enabled,u.installation_role,u.legacy_project,u.version,
                coalesce((SELECT jsonb_agg(jsonb_build_object('project_id',m.project_id,'role',m.role) ORDER BY m.project_id)
                          FROM vmotter.project_members m WHERE m.user_id=u.id),'[]'::jsonb)
         FROM vmotter.users u ORDER BY u.username LIMIT 500",
            &[],
        )?
        .into_iter()
        .map(User::from_row)
        .collect())
}

fn audit(
    tx: &mut Transaction<'_>,
    actor: Option<Uuid>,
    project: Option<Uuid>,
    resource: Uuid,
    action: &str,
    mut data: serde_json::Value,
) -> Result<()> {
    let actor = auth::audit_actor(tx, actor)?;
    data["actor_id"] = serde_json::json!(actor);
    tx.query_one(
        "SELECT vmotter.append_observation_journal('audit',$1,$2,$3,NULL,$4)",
        &[&project, &resource, &action, &data],
    )?;
    Ok(())
}

pub(crate) fn create(input: Create, actor: Option<Uuid>) -> Result<User, Failure> {
    let name = input.username;
    if name.len() > 100
        || name.len() < 2
        || matches!(name.as_str(), "admin" | "viewer")
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(Failure::Invalid);
    }
    let hash = password_hash(&input.password)?;
    let role = input.installation_role.as_ref().map(InstallationRole::name);
    let mut db = crate::storage::connect()?;
    let mut tx = db.transaction()?;
    tx.query_one("SELECT pg_advisory_xact_lock(197011,7)", &[])?;
    let user = User::from_row(tx.query_one(
        "INSERT INTO vmotter.users(username,password_hash,installation_role) VALUES($1,$2,$3)
         RETURNING id,username,enabled,installation_role,legacy_project,version",
        &[&name, &hash, &role],
    )?);
    audit(
        &mut tx,
        actor,
        None,
        user.id,
        "user_created",
        serde_json::json!({
            "after": {"enabled": user.enabled, "installation_role": user.installation_role}
        }),
    )?;
    tx.commit()?;
    Ok(user)
}

fn locked_account(tx: &mut Transaction<'_>, user: Uuid, version: i64) -> Result<User, Failure> {
    tx.query_one("SELECT pg_advisory_xact_lock(197011,7)", &[])?;
    let user = tx
        .query_opt(
            "SELECT id,username,enabled,installation_role,legacy_project,version
         FROM vmotter.users WHERE id=$1 FOR UPDATE",
            &[&user],
        )?
        .map(User::from_row)
        .ok_or(Failure::Missing)?;
    if user.version != version || user.legacy_project.is_some() {
        return Err(Failure::Conflict);
    }
    Ok(user)
}

fn revoke(tx: &mut Transaction<'_>, user: Uuid) -> Result<()> {
    tx.execute(
        "DELETE FROM vmotter.user_sessions WHERE user_id=$1",
        &[&user],
    )?;
    Ok(())
}

pub(crate) fn update(id: Uuid, input: Update, actor: Option<Uuid>) -> Result<User, Failure> {
    let hash = input.password.as_deref().map(password_hash).transpose()?;
    let role = input.installation_role.as_ref().map(InstallationRole::name);
    let mut db = crate::storage::connect()?;
    let mut tx = db.transaction()?;
    let prior = locked_account(&mut tx, id, input.version)?;
    if prior.enabled && prior.installation_role.as_deref() == Some("admin")
        && (!input.enabled || role != Some("admin"))
        && tx.query_opt("SELECT 1 FROM vmotter.users WHERE enabled AND installation_role='admin' AND id<>$1 LIMIT 1", &[&id])?.is_none() {
        return Err(Failure::Conflict);
    }
    let updated = User::from_row(tx.query_one(
        "UPDATE vmotter.users SET enabled=$2,installation_role=$3,password_hash=coalesce($4,password_hash),
             version=version+1 WHERE id=$1
         RETURNING id,username,enabled,installation_role,legacy_project,version",
        &[&id, &input.enabled, &role, &hash],
    )?);
    revoke(&mut tx, id)?;
    audit(
        &mut tx,
        actor,
        None,
        id,
        "user_permissions_changed",
        serde_json::json!({
            "before": {"enabled": prior.enabled, "installation_role": prior.installation_role},
            "after": {"enabled": updated.enabled, "installation_role": updated.installation_role},
            "password_rotated": hash.is_some()
        }),
    )?;
    tx.commit()?;
    Ok(updated)
}

pub(crate) fn membership(
    id: Uuid,
    project: &str,
    role: Option<ProjectRole>,
    version: i64,
    actor: Option<Uuid>,
) -> Result<User, Failure> {
    let mut db = crate::storage::connect()?;
    let mut tx = db.transaction()?;
    locked_account(&mut tx, id, version)?;
    let project_id: Uuid = tx
        .query_opt(
            "SELECT observation_id FROM vmotter.projects WHERE id=$1 FOR SHARE",
            &[&project],
        )?
        .ok_or(Failure::Missing)?
        .get(0);
    let before: Option<String> = tx
        .query_opt(
            "SELECT role FROM vmotter.project_members WHERE project_id=$1 AND user_id=$2",
            &[&project, &id],
        )?
        .map(|row| row.get(0));
    let after = role.map(ProjectRole::name);
    if let Some(role) = after {
        tx.execute(
            "INSERT INTO vmotter.project_members(project_id,user_id,role) VALUES($1,$2,$3)
             ON CONFLICT (project_id,user_id) DO UPDATE SET role=EXCLUDED.role",
            &[&project, &id, &role],
        )?;
    } else {
        tx.execute(
            "DELETE FROM vmotter.project_members WHERE project_id=$1 AND user_id=$2",
            &[&project, &id],
        )?;
    }
    let user = User::from_row(tx.query_one(
        "UPDATE vmotter.users SET version=version+1 WHERE id=$1
         RETURNING id,username,enabled,installation_role,legacy_project,version",
        &[&id],
    )?);
    revoke(&mut tx, id)?;
    audit(
        &mut tx,
        actor,
        Some(project_id),
        id,
        "project_membership_changed",
        serde_json::json!({"before": {"role": before}, "after": {"role": after}}),
    )?;
    tx.commit()?;
    Ok(user)
}

#[derive(Serialize)]
pub(crate) struct Account {
    user_id: Uuid,
    username: String,
    project: Option<String>,
    projects: Vec<String>,
    read_only: bool,
}

pub(crate) fn current(key: &[u8; 32]) -> Result<Option<Account>> {
    let mut db = crate::storage::connect()?;
    let Some(active) = session(&mut db, key)? else {
        return Ok(None);
    };
    let row = db.query_one(
        "SELECT username FROM vmotter.users WHERE id=$1",
        &[&active.user_id],
    )?;
    let projects = db.query(
        "SELECT project_id FROM vmotter.project_members WHERE user_id=$1 ORDER BY project_id",
        &[&active.user_id],
    )?;
    Ok(Some(Account {
        user_id: active.user_id,
        username: row.get(0),
        project: active.project,
        projects: projects.into_iter().map(|row| row.get(0)).collect(),
        read_only: active.read_only,
    }))
}

pub(crate) fn change_project(key: &[u8; 32], project: &str) -> Result<Option<Uuid>> {
    let mut db = crate::storage::connect()?;
    let mut tx = db.transaction()?;
    let Some(active) = session(&mut tx, key)? else {
        return Ok(None);
    };
    let row = tx.query_opt(
        "SELECT 1 FROM vmotter.project_members m JOIN vmotter.users u ON u.id=m.user_id
         WHERE m.user_id=$1 AND m.project_id=$2 AND u.enabled FOR UPDATE OF u",
        &[&active.user_id, &project],
    )?;
    if row.is_none() {
        return Ok(None);
    }
    ensure!(
        tx.execute(
            "DELETE FROM vmotter.user_sessions WHERE token_hash=$1",
            &[&&key[..]]
        )? == 1,
        "session changed"
    );
    let cookie = start_session(&mut tx, active.user_id, Some(project))?;
    tx.commit()?;
    Ok(Some(cookie))
}

pub(crate) fn change_password(key: &[u8; 32], previous: &str, next: &str) -> Result<bool, Failure> {
    if previous.is_empty() || previous.len() > auth::PASSWORD_MAX_BYTES || previous == next {
        return Err(Failure::Invalid);
    }
    let hash = password_hash(next)?;
    let mut db = crate::storage::connect()?;
    let mut tx = db.transaction()?;
    let Some(active) = session(&mut tx, key)? else {
        return Ok(false);
    };
    let row = tx.query_one(
        "SELECT password_hash FROM vmotter.users WHERE id=$1 AND enabled FOR UPDATE",
        &[&active.user_id],
    )?;
    if !auth::verify_argon2(previous, row.get(0)) || session(&mut tx, key)?.is_none() {
        return Ok(false);
    }
    tx.execute(
        "UPDATE vmotter.users SET password_hash=$2,version=version+1 WHERE id=$1",
        &[&active.user_id, &hash],
    )?;
    revoke(&mut tx, active.user_id)?;
    audit(
        &mut tx,
        Some(active.user_id),
        None,
        active.user_id,
        "user_password_changed",
        serde_json::json!({"password_rotated": true}),
    )?;
    tx.commit()?;
    Ok(true)
}
