use std::collections::HashSet;

use axum::{
    Extension,
    extract::{Path, State, rejection::PathRejection},
    http::StatusCode,
    response::Response,
};
use serde::{Serialize, Serializer};
use sqlx::PgConnection;
use ubs_db::build::{
    reasons::{PackageChange, current_build_reason},
    resolve_target,
};
use ubs_db::source::{
    packages::{PackageRepository, PgPackages},
    projects::{PgProjects, ProjectRepository},
};
use ubs_model::types::{Arch, MultibuildName, PackageName, ProjectName, Prpa, RepoName};

use crate::{
    app::AppState,
    authz::{Denial, Subject},
    build::{access::source_package, target},
    error::ApiError,
    source::invalid,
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
    let name = source_package(package)?;
    // Resolve links, check access and fetch the reason in one snapshot so a
    // concurrent local override cannot select a reason from the previous source.
    let mut tx = state
        .pool
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await
        .map_err(ApiError::internal)?;
    let project = subject.project_snapshot(&mut tx, prpa.project()).await?;
    let missing = || Denial::UnknownPackage {
        project: prpa.project().clone(),
        package: name.clone(),
    };
    let (source, package_id) = effective_source(&mut tx, project.id(), prpa.project(), &name)
        .await?
        .ok_or_else(missing)?;
    project.download_binaries(Some(prpa.repository()), Some(prpa.arch()))?;
    if source != *prpa.project() {
        // Do not skip an inaccessible winner and fall through to another source.
        let producer = subject
            .project_snapshot(&mut tx, &source)
            .await
            .map_err(|denial| match denial {
                Denial::UnknownProject(_) => missing(),
                other => other,
            })?;
        producer.download_binaries(Some(prpa.repository()), Some(prpa.arch()))?;
    }

    let Some(target) = resolve_target(&mut tx, prpa)
        .await
        .map_err(ApiError::internal)?
    else {
        let meta = PgProjects
            .load_meta(&mut tx, project.id())
            .await
            .map_err(ApiError::internal)?;
        target::check(&meta, prpa).map_err(|missing| missing.backend(prpa))?;
        return Err(ApiError::backend(
            StatusCode::NOT_FOUND,
            format!("unknown build target '{prpa}'"),
        ));
    };
    let reason = current_build_reason(&mut tx, &target, package_id, package)
        .await
        .map_err(ApiError::internal)?;
    tx.commit().await.map_err(ApiError::internal)?;
    backend_response(
        &reason
            .as_ref()
            .map_or_else(Reason::default, |reason| Reason {
                explain: Some(&reason.explain),
                time: Some(reason.time),
                oldsource: reason.oldsource.as_ref().map(|digest| digest.as_str()),
                packagechange: &reason.packagechange,
            }),
    )
}

async fn effective_source(
    conn: &mut PgConnection,
    project_id: i64,
    project: &ProjectName,
    name: &PackageName,
) -> Result<Option<(ProjectName, i64)>, ApiError> {
    let mut seen = HashSet::new();
    let mut pending = vec![project.clone()];
    // Match the scheduler: local first, then depth-first in declaration order.
    while let Some(source) = pending.pop() {
        if !seen.insert(source.clone()) {
            continue;
        }
        let id = if &source == project {
            project_id
        } else if let Some(linked) = PgProjects
            .get_by_name(conn, &source)
            .await
            .map_err(ApiError::internal)?
        {
            linked.id
        } else {
            continue;
        };
        if let Some(package) = PgPackages
            .get_by_name(conn, id, name)
            .await
            .map_err(ApiError::internal)?
        {
            return Ok(Some((source, package.id)));
        }
        let meta = PgProjects
            .load_meta(conn, id)
            .await
            .map_err(ApiError::internal)?;
        pending.extend(meta.links.into_iter().rev().map(|link| link.project));
    }
    Ok(None)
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
