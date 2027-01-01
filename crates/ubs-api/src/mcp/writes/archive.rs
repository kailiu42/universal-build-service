use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use base64::prelude::{BASE64_URL_SAFE_NO_PAD, Engine as _};
use serde_json::json;
use ubs_backend::source::{
    DeleteMode, DeleteOptions, MetaVersion, PackageArchiveCondition, ProjectArchiveCondition,
    SourceErrorKind, SourceServiceError,
};
use ubs_model::types::{PackageName, ProjectName};
use uuid::Uuid;

use super::{Dispatch, Identity, WriteCall, conditional::with_tag, invalid};
use crate::{
    auth::Principal,
    authz::Denial,
    error::ApiError,
    routes::projects::{MetadataRenderer, authorize_delete_package, authorize_delete_project},
    source::{meta, scm},
};

pub(super) async fn execute(
    state: &Dispatch,
    identity: &Identity,
    call: WriteCall<'_>,
    _: Uuid,
) -> Result<Response, ApiError> {
    let project: ProjectName = call.param("project")?.parse().map_err(|_| invalid())?;
    let app = &state.app;
    let mut lock = meta::write_lock(app, &project).await?;
    let subject = app.authz.subject_uncached(&identity.principal).await?;
    let Principal::User { login, .. } = &identity.principal else {
        return Err(Denial::Forbidden.into());
    };
    let mode = match call.params.get("force").map(String::as_str) {
        Some("true") => DeleteMode::Force,
        Some("false") | None => DeleteMode::Normal,
        _ => return Err(invalid()),
    };
    let options = DeleteOptions {
        mode,
        user: login,
        comment: call.params.get("comment").map(String::as_str),
    };
    let renderer = &MetadataRenderer;
    let result = if call.op.action == "delete_package" {
        let package: PackageName = call.param("package")?.parse().map_err(|_| invalid())?;
        let authorized = authorize_delete_package(app, &subject, &project, &package).await?;
        let target = authorized.target();
        scm::ensure_writable_in(&mut lock, target.project_id, Some(target.id)).await?;
        let current = app
            .sources
            .preview_package_archive(&project, &package, renderer)
            .await?;
        if current.id != target.id || current.project_id != target.project_id {
            return Err(ApiError::missing());
        }
        let etag = tag(current.meta);
        if call.condition()? != etag {
            return stale(&etag);
        }
        let condition = PackageArchiveCondition {
            project_id: current.project_id,
            id: current.id,
            meta: current.meta,
        };
        let result = app
            .sources
            .delete_package_if_unchanged(&project, &package, &condition, options, renderer)
            .await;
        if archive_target_changed(&result) {
            let current = app
                .sources
                .preview_package_archive(&project, &package, renderer)
                .await?;
            if current.project_id != condition.project_id || current.id != condition.id {
                return Err(ApiError::missing());
            }
            return stale(&tag(current.meta));
        }
        result
    } else {
        let authorized = authorize_delete_project(app, &subject, &project).await?;
        scm::ensure_writable_in(&mut lock, authorized.target().id, None).await?;
        let current = app
            .sources
            .preview_project_archive(&project, renderer)
            .await?;
        if current.id != authorized.target().id {
            return Err(ApiError::missing());
        }
        let etag = tag(current.meta);
        if call.condition()? != etag {
            return stale(&etag);
        }
        let condition = ProjectArchiveCondition {
            id: current.id,
            meta: current.meta,
            impact: current.impact,
        };
        let result = if call.op.action == "delete_empty_project" {
            app.sources
                .delete_empty_project_if_unchanged(&project, &condition, renderer)
                .await
        } else {
            app.sources
                .delete_project_if_unchanged(&project, &condition, options, renderer)
                .await
        };
        if archive_target_changed(&result) {
            let current = app
                .sources
                .preview_project_archive(&project, renderer)
                .await?;
            if current.id != condition.id {
                return Err(ApiError::missing());
            }
            if current.meta != condition.meta {
                return stale(&tag(current.meta));
            }
        }
        result
    };
    match result {
        Ok(()) => {
            app.authz.invalidate().await;
            lock.commit().await.map_err(ApiError::internal)?;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        Err(error) if error.kind == SourceErrorKind::Conflict => Err(ApiError::new(
            StatusCode::CONFLICT,
            error.code,
            error.summary,
        )),
        Err(error) => Err(error.into()),
    }
}

fn archive_target_changed(result: &Result<(), SourceServiceError>) -> bool {
    result
        .as_ref()
        .is_err_and(|error| error.code.as_str() == "archive_target_changed")
}

fn stale(current: &str) -> Result<Response, ApiError> {
    with_tag(
        (
            StatusCode::PRECONDITION_FAILED,
            Json(json!({"code":"precondition_failed"})),
        )
            .into_response(),
        current,
    )
}

fn tag(version: MetaVersion) -> String {
    format!("\"{}\"", BASE64_URL_SAFE_NO_PAD.encode(version.as_bytes()))
}
