//! Online services of rclone (administrators only): the services
//! configured, the conversation that adds one (generic questions), the
//! OAuth authorization without a browser on the server, a test
//! ([`crate::NvrControl::rclone`] and the others). No secret of a service
//! is ever answered.

use crate::control::{RcloneAuthorize, RcloneProvider, RcloneStep, RcloneTest, RcloneView};
use crate::routes::{ApiError, control};
use crate::state::ApiState;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::Deserialize;
use std::sync::Arc;

type Admin = Option<axum::Extension<crate::auth::Principal>>;

/// The services hold access to accounts: administrators only.
fn admin_only(principal: &Admin) -> Result<(), ApiError> {
    if principal.as_ref().is_some_and(|p| !p.admin()) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "les services en ligne sont réservés aux administrateurs",
        ));
    }
    Ok(())
}

/// `GET /rclone`: available, the services configured.
pub(crate) async fn view(
    State(state): State<Arc<ApiState>>,
    principal: Admin,
) -> Result<Json<RcloneView>, ApiError> {
    admin_only(&principal)?;
    Ok(Json(control(&state)?.rclone().await?))
}

/// `GET /rclone/providers`: the types of services.
pub(crate) async fn providers(
    State(state): State<Arc<ApiState>>,
    principal: Admin,
) -> Result<Json<Vec<RcloneProvider>>, ApiError> {
    admin_only(&principal)?;
    Ok(Json(control(&state)?.rclone_providers().await?))
}

/// `POST /rclone/remotes` body.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewRemote {
    name: String,
    #[serde(rename = "type")]
    kind: String,
}

/// `POST /rclone/remotes`: a new service, its first question.
pub(crate) async fn create(
    State(state): State<Arc<ApiState>>,
    principal: Admin,
    Json(input): Json<NewRemote>,
) -> Result<Json<RcloneStep>, ApiError> {
    admin_only(&principal)?;
    Ok(Json(
        control(&state)?
            .rclone_create(input.name, input.kind)
            .await?,
    ))
}

/// `POST /rclone/remotes/{name}/answer` body.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Answer {
    state: String,
    result: String,
}

/// `POST /rclone/remotes/{name}/answer`: the next question, or the end.
pub(crate) async fn answer(
    State(state): State<Arc<ApiState>>,
    principal: Admin,
    Path(name): Path<String>,
    Json(input): Json<Answer>,
) -> Result<Json<RcloneStep>, ApiError> {
    admin_only(&principal)?;
    Ok(Json(
        control(&state)?
            .rclone_answer(name, input.state, input.result)
            .await?,
    ))
}

/// `DELETE /rclone/remotes/{name}`.
pub(crate) async fn delete(
    State(state): State<Arc<ApiState>>,
    principal: Admin,
    Path(name): Path<String>,
) -> Result<Json<RcloneView>, ApiError> {
    admin_only(&principal)?;
    Ok(Json(control(&state)?.rclone_delete(name).await?))
}

/// `POST /rclone/remotes/{name}/test`.
pub(crate) async fn test(
    State(state): State<Arc<ApiState>>,
    principal: Admin,
    Path(name): Path<String>,
) -> Result<Json<RcloneTest>, ApiError> {
    admin_only(&principal)?;
    Ok(Json(control(&state)?.rclone_test(name).await?))
}

/// `POST /rclone/remotes/{name}/authorize`: starts an OAuth authorization.
pub(crate) async fn authorize(
    State(state): State<Arc<ApiState>>,
    principal: Admin,
    Path(name): Path<String>,
) -> Result<Json<RcloneAuthorize>, ApiError> {
    admin_only(&principal)?;
    Ok(Json(control(&state)?.rclone_authorize(name).await?))
}

/// `POST /rclone/remotes/{name}/authorize/finish` body.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Finish {
    state: String,
    address: String,
}

/// `POST /rclone/remotes/{name}/authorize/finish`: the address pasted.
pub(crate) async fn authorize_finish(
    State(state): State<Arc<ApiState>>,
    principal: Admin,
    Path(name): Path<String>,
    Json(input): Json<Finish>,
) -> Result<Json<RcloneStep>, ApiError> {
    admin_only(&principal)?;
    Ok(Json(
        control(&state)?
            .rclone_authorize_finish(name, input.state, input.address)
            .await?,
    ))
}

/// `DELETE /rclone/remotes/{name}/authorize`: abandoned.
pub(crate) async fn authorize_cancel(
    State(state): State<Arc<ApiState>>,
    principal: Admin,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    admin_only(&principal)?;
    control(&state)?.rclone_authorize_cancel(name).await?;
    Ok(StatusCode::NO_CONTENT)
}
