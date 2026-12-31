use axum::{
    Extension,
    extract::{Path, State, rejection::PathRejection},
    http::StatusCode,
    response::Response,
};
use serde::{Serialize, Serializer};
use ubs_db::build::{
    describe_target,
    reasons::{PackageChange, current_build_reason},
    resolve_target,
};
use ubs_model::types::{Arch, MultibuildName, ProjectName, Prpa, RepoName};

use crate::{
    app::AppState, authz::Subject, build::access::source_package, error::ApiError, source::invalid,
    xml::backend_response,
};

pub(super) async fn get(
    State(state): State<AppState>,
    Extension(subject): Extension<Subject>,
    path: Result<Path<(ProjectName, RepoName, Arch, MultibuildName)>, PathRejection>,
) -> Result<Response, ApiError> {
    let Path((project, repository, arch, package)) = path.map_err(|_| invalid("path"))?;
    let prpa = Prpa::new(project, repository, arch);
    response(&state, &subject, &prpa, &package).await
}

pub(super) async fn response(
    state: &AppState,
    subject: &Subject,
    prpa: &Prpa,
    package: &MultibuildName,
) -> Result<Response, ApiError> {
    let scope = state
        .authz
        .package(subject, prpa.project(), &source_package(package)?)
        .await?;
    let project = scope.project();
    // OBS serves _reason through the build-file controller's download policy.
    project.download_binaries(Some(prpa.repository()), Some(prpa.arch()))?;

    let mut conn = state.pool.acquire().await.map_err(ApiError::internal)?;
    let target = resolve_target(&mut conn, prpa)
        .await
        .map_err(ApiError::internal)?;
    if let Some(target) = target {
        // A project recreated under the same name is not the authorized project.
        let info = describe_target(&mut conn, &target)
            .await
            .map_err(ApiError::internal)?;
        if info.is_some_and(|info| info.project_id == project.id() && &info.prpa == prpa) {
            let reason = current_build_reason(&mut conn, &target, scope.id(), package)
                .await
                .map_err(ApiError::internal)?;
            drop(conn);
            return backend_response(&reason.as_ref().map_or_else(Reason::default, |reason| {
                Reason {
                    explain: Some(&reason.explain),
                    time: Some(reason.time),
                    oldsource: reason.oldsource.as_ref().map(|digest| digest.as_str()),
                    packagechange: &reason.packagechange,
                }
            }));
        }
    }
    drop(conn);
    super::check_target(state, project.id(), prpa).await?;
    Err(ApiError::backend(
        StatusCode::NOT_FOUND,
        format!("unknown build target '{prpa}'"),
    ))
}

#[derive(Default, Serialize)]
#[serde(rename = "reason")]
struct Reason<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    explain: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    time: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    oldsource: Option<&'a str>,
    #[serde(serialize_with = "serialize_changes")]
    packagechange: &'a [PackageChange],
}

fn serialize_changes<S: Serializer>(
    changes: &[PackageChange],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    struct Change<'a> {
        #[serde(rename = "@change")]
        change: &'a str,
        #[serde(rename = "@key")]
        key: &'a str,
    }
    serializer.collect_seq(changes.iter().map(|change| Change {
        change: &change.change,
        key: &change.key,
    }))
}
