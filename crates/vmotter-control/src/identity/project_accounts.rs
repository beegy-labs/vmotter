use super::auth::{PASSWORD_MAX_BYTES, PASSWORD_MIN_CHARACTERS, hash_password};
use anyhow::{Result, ensure};

pub(crate) fn valid_slug(value: &str) -> bool {
    (1..=63).contains(&value.len())
        && value.as_bytes()[0].is_ascii_lowercase()
        && value.as_bytes().last().is_some_and(u8::is_ascii_alphanumeric)
        && value.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

pub(crate) fn save(project: &str, username: &str, password: &str) -> Result<()> {
    ensure!(
        project != crate::jobs::DEFAULT_PROJECT && valid_slug(project)
            && !matches!(username, "admin" | "viewer") && valid_slug(username),
        "invalid project or username"
    );
    ensure!(
        password.chars().count() >= PASSWORD_MIN_CHARACTERS && password.len() <= PASSWORD_MAX_BYTES,
        "invalid password length"
    );
    let hash = hash_password(password)?;
    let mut db = crate::storage::connect()?;
    let mut tx = db.transaction()?;
    let changed = tx.execute(
        "INSERT INTO vmotter.projects (id, owner) VALUES ($1,$2)
         ON CONFLICT (id) DO UPDATE SET owner=excluded.owner
         WHERE vmotter.projects.personal_owner_id IS NULL",
        &[&project, &username],
    )?;
    ensure!(changed == 1, "personal account ownership cannot be changed");
    tx.execute(
        "INSERT INTO vmotter.project_accounts (project_id, username, password_hash) VALUES ($1,$2,$3)
         ON CONFLICT (project_id) DO UPDATE SET username=excluded.username, password_hash=excluded.password_hash",
        &[&project, &username, &hash],
    )?;
    tx.execute("DELETE FROM vmotter.project_sessions WHERE project_id=$1", &[&project])?;
    tx.commit()?;
    Ok(())
}

pub(crate) fn remove(project: &str) -> Result<bool> {
    Ok(crate::storage::connect()?.execute(
        "DELETE FROM vmotter.project_accounts WHERE project_id=$1",
        &[&project],
    )? == 1)
}
