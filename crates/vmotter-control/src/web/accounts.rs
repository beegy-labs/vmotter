use super::{ApiError, internal};
use crate::identity::{accounts, auth};
use axum::{
    Extension, Json,
    extract::{Path, Query},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use serde::Deserialize;
use tokio::task;
use uuid::Uuid;

fn failure(error: accounts::Failure) -> ApiError {
    match error {
        accounts::Failure::Conflict => (
            StatusCode::CONFLICT,
            "Account or membership changed, or the last administrator would be removed.",
        ),
        accounts::Failure::Missing => (StatusCode::NOT_FOUND, "Account unavailable."),
        accounts::Failure::Invalid => (StatusCode::BAD_REQUEST, "Invalid username or password."),
        accounts::Failure::Error(error) => internal(error),
    }
}

pub(super) async fn list() -> Result<Json<Vec<accounts::User>>, ApiError> {
    task::spawn_blocking(accounts::list)
        .await
        .map_err(internal)?
        .map(Json)
        .map_err(internal)
}

pub(super) async fn owners() -> Result<Json<serde_json::Value>, ApiError> {
    task::spawn_blocking(|| -> anyhow::Result<_> {
        let row = crate::storage::connect()?.query_one(
            "SELECT coalesce(jsonb_agg(o ORDER BY o.name,o.id),'[]') FROM vmotter.resource_owners o",
            &[],
        )?;
        Ok(Json(row.get(0)))
    })
    .await
    .map_err(internal)?
    .map_err(internal)
}

pub(super) async fn create(
    principal: Option<Extension<auth::Principal>>,
    Json(input): Json<accounts::Create>,
) -> Result<impl IntoResponse, ApiError> {
    task::spawn_blocking(move || accounts::create(input, principal.map(|Extension(actor)| actor.0)))
        .await
        .map_err(internal)?
        .map(|user| (StatusCode::CREATED, Json(user)))
        .map_err(failure)
}

pub(super) async fn update(
    principal: Option<Extension<auth::Principal>>,
    Path(id): Path<Uuid>,
    Json(input): Json<accounts::Update>,
) -> Result<Json<accounts::User>, ApiError> {
    task::spawn_blocking(move || {
        accounts::update(id, input, principal.map(|Extension(actor)| actor.0))
    })
    .await
    .map_err(internal)?
    .map(Json)
    .map_err(failure)
}

#[derive(Deserialize)]
pub(super) struct Membership {
    version: i64,
    role: accounts::ProjectRole,
}

#[derive(Deserialize)]
pub(super) struct Version {
    version: i64,
}

pub(super) async fn set_member(
    principal: Option<Extension<auth::Principal>>,
    Path((project, id)): Path<(String, Uuid)>,
    Json(input): Json<Membership>,
) -> Result<Json<accounts::User>, ApiError> {
    task::spawn_blocking(move || {
        accounts::membership(
            id,
            &project,
            Some(input.role),
            input.version,
            principal.map(|Extension(actor)| actor.0),
        )
    })
    .await
    .map_err(internal)?
    .map(Json)
    .map_err(failure)
}

pub(super) async fn remove_member(
    principal: Option<Extension<auth::Principal>>,
    Path((project, id)): Path<(String, Uuid)>,
    Query(input): Query<Version>,
) -> Result<Json<accounts::User>, ApiError> {
    task::spawn_blocking(move || {
        accounts::membership(
            id,
            &project,
            None,
            input.version,
            principal.map(|Extension(actor)| actor.0),
        )
    })
    .await
    .map_err(internal)?
    .map(Json)
    .map_err(failure)
}

pub(super) async fn current(
    headers: HeaderMap,
) -> Result<Json<Option<accounts::Account>>, ApiError> {
    let Some(cookie) =
        auth::session_cookie(&headers).filter(|cookie| accounts::managed_cookie(*cookie))
    else {
        return Ok(Json(None));
    };
    task::spawn_blocking(move || accounts::current(&auth::session_hash(cookie)))
        .await
        .map_err(internal)?
        .map(Json)
        .map_err(internal)
}

#[derive(Deserialize)]
pub(super) struct Project {
    project_id: String,
}

pub(super) async fn change_project(
    headers: HeaderMap,
    Json(input): Json<Project>,
) -> Result<impl IntoResponse, ApiError> {
    if !auth::same_origin(&headers) {
        return Err((StatusCode::FORBIDDEN, "Invalid request origin."));
    }
    let cookie = auth::session_cookie(&headers)
        .filter(|cookie| accounts::managed_cookie(*cookie))
        .ok_or((
            StatusCode::UNAUTHORIZED,
            "Sign in to a VMOtter user account.",
        ))?;
    let replacement = task::spawn_blocking(move || {
        accounts::change_project(&auth::session_hash(cookie), &input.project_id)
    })
    .await
    .map_err(internal)?
    .map_err(internal)?
    .ok_or((StatusCode::NOT_FOUND, "Account access unavailable."))?;
    Ok(auth::session_response(Some(replacement)))
}
