use axum::{
    Json,
    http::{HeaderValue, header},
    response::{IntoResponse, Response},
};
use futures_util::stream;
use serde_json::json;
use ubs_backend::RepositoryChange;
use ubs_model::types::Prpa;

use super::{Dispatch, Identity, WriteCall, invalid};
use crate::{
    build::uploads,
    error::ApiError,
    routes::{build::repository, files::file_name},
    source::meta,
};

pub(super) async fn execute(
    state: &Dispatch,
    identity: &Identity,
    mut call: WriteCall<'_>,
) -> Result<Response, ApiError> {
    let project = call.param("project")?.parse().map_err(|_| invalid())?;
    let repository = call.param("repository")?.parse().map_err(|_| invalid())?;
    let arch = call.param("arch")?.parse().map_err(|_| invalid())?;
    let file = file_name(call.param("file")?.to_owned())?;
    let expected = call.condition()?.parse().map_err(|_| invalid())?;
    let delete = match call.op.action {
        "repository_delete" => true,
        "repository_put" => false,
        _ => return Err(invalid()),
    };
    let _lock = meta::write_lock(&state.app, &project).await?;
    let subject = state
        .app
        .authz
        .subject_uncached(&identity.principal)
        .await?;
    let target = repository::authorize_direct_upload(
        &state.app,
        &subject,
        Prpa::new(project, repository, arch),
        "_repository",
        file,
        delete,
    )
    .await?;
    let uploads = uploads(&state.app)?;
    let change = if delete {
        uploads
            .delete_if(&target.target, &target.file, expected)
            .await?
    } else {
        let options = repository::upload_options(&call.uri()?)?;
        let body = call.take_file()?;
        let body = Box::pin(stream::once(async move { Ok(body) }));
        uploads
            .put_if(&target.target, &target.file, body, options, expected)
            .await?
    };
    artifact_receipt(change)
}

fn artifact_receipt(change: RepositoryChange) -> Result<Response, ApiError> {
    let mut response =
        Json(json!({"generation": change.generation, "changed": change.changed})).into_response();
    if let Some(version) = change.version {
        response.headers_mut().insert(
            header::ETAG,
            HeaderValue::try_from(version.to_string()).map_err(ApiError::internal)?,
        );
    }
    Ok(response)
}
