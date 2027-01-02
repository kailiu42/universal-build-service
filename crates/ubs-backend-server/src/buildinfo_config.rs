use std::{future::Future, pin::Pin};

use sqlx::PgTransaction;
use ubs_model::types::{ProjectName, RepoName};
use ubs_source::buildconfig::build_config;

pub(crate) fn render<'a>(
    tx: &'a mut PgTransaction<'_>,
    project: &'a ProjectName,
    repository: &'a RepoName,
) -> Pin<Box<dyn Future<Output = anyhow::Result<Option<String>>> + Send + 'a>> {
    Box::pin(async move { Ok(build_config(tx, project, repository, None).await?) })
}
