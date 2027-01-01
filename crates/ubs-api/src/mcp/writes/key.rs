use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
};
use ubs_model::types::ProjectName;

use super::{Dispatch, Identity, WriteCall, invalid};
use crate::{
    ProjectKeys,
    authz::LockMode,
    error::ApiError,
    routes::keys::{self, KeyCommand, ProjectKeyEdit},
    signing,
    source::meta::key_write_lock,
};

pub(super) async fn execute(
    state: &Dispatch,
    identity: &Identity,
    call: &WriteCall<'_>,
) -> Result<Response, ApiError> {
    let project: ProjectName = call.param("project")?.parse().map_err(|_| invalid())?;
    let app = &state.app;
    let _lock = key_write_lock(app, &project).await?;
    let subject = app.authz.subject_uncached(&identity.principal).await?;
    let scope = app.authz.project(&subject, &project).await?;
    match call.op.action {
        "delete_pubkey" | "delete_project_key" => {
            let authorized = scope.delete_signing_key()?;
            let target = authorized.target();
            let keys = administrable(keys::service(app)?)?;
            keys::check_retirement(app, keys, &target.name).await?;
            keys::retire_key_locked(keys, &target.name).await?;
        }
        "create_key" | "extend_key" | "change_project_key" => {
            let authorized = scope.modify(LockMode::Enforce)?;
            let keys = administrable(keys::service(app)?)?;
            let command = match call.op.action {
                "create_key" => KeyCommand::Create,
                "extend_key" => {
                    KeyCommand::Extend(call.params.get("days").map(String::as_str)).parse()?
                }
                "change_project_key" => serde_json::from_str::<ProjectKeyEdit>(
                    call.body.as_deref().ok_or_else(invalid)?,
                )
                .map_err(|_| invalid())?
                .into(),
                _ => return Err(invalid()),
            }
            .validate()?;
            command.apply_locked(keys, &authorized).await?;
        }
        _ => return Err(invalid()),
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

fn administrable(keys: &dyn ProjectKeys) -> Result<&dyn ProjectKeys, ApiError> {
    keys.administrable()
        .then_some(keys)
        .ok_or_else(signing::unavailable)
}
