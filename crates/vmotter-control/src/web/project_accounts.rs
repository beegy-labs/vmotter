use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Credentials {
    username: String,
    password: String,
}

pub(super) async fn save(
    Path(project): Path<String>,
    Json(input): Json<Credentials>,
) -> Result<StatusCode, ApiError> {
    task::spawn_blocking(move || {
        crate::identity::project_accounts::save(&project, &input.username, &input.password)
            .map(|()| StatusCode::NO_CONTENT)
            .map_err(|error| {
                if error.downcast_ref::<postgres::Error>().is_some() {
                    unique_conflict(error, "This username is already in use.")
                } else {
                    (StatusCode::BAD_REQUEST, "Use a valid shared account, username, and password.")
                }
            })
    }).await.map_err(internal)?
}

pub(super) async fn remove(Path(project): Path<String>) -> Result<StatusCode, ApiError> {
    if task::spawn_blocking(move || crate::identity::project_accounts::remove(&project))
        .await.map_err(internal)?.map_err(internal)?
    {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err((StatusCode::NOT_FOUND, "Shared account not found."))
    }
}
