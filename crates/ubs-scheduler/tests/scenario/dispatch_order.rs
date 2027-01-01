use anyhow::Result;
use ubs_model::types::BuildOutcome;

use crate::common::{ARCH, Fixture, OLD_SOURCE};

#[tokio::test]
async fn source_change_outranks_new_build_in_the_same_repository() -> Result<()> {
    const PROJECT: &str = "Rank";
    let mut f = Fixture::start_inline(
        r#"
projects:
  Rank:
    config: "Type: spec"
    packages:
      updated:
        files: { updated.spec: "Name: updated\nVersion: 1\nRelease: 1\n" }
      plain: { no_revision: true }
"#,
    )
    .await?;
    assert_eq!(f.check(PROJECT).await?.created, 1);
    f.import(f.claim(PROJECT, "updated").await?, BuildOutcome::Succeeded)
        .await?;
    f.change_source(PROJECT, "updated").await?;
    f.replace_source(
        PROJECT,
        "plain",
        1,
        OLD_SOURCE,
        &[("plain.spec", "Name: plain\nVersion: 1\nRelease: 1\n")],
    )
    .await?;

    assert_eq!(f.check(PROJECT).await?.created, 2);
    let jobs: Vec<String> = sqlx::query_scalar(
        "SELECT package_name FROM build_jobs
         WHERE repository_id = $1 AND arch = $2 AND state = 'scheduled'
         ORDER BY dispatch_score DESC, id",
    )
    .bind(f.target(PROJECT).target.repository_id)
    .bind(ARCH)
    .fetch_all(f.pool())
    .await?;
    assert_eq!(jobs, ["updated", "plain"]);
    f.close().await;
    Ok(())
}
