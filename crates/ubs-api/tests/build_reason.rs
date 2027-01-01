#[path = "support/source.rs"]
pub mod support;

use std::time::Duration;

use anyhow::{Context, Result};
use axum::http::{Method, StatusCode, header};
use roxmltree::Document;
use serde_json::json;
use sqlx::{PgConnection, types::Json};
use support::{ADMIN, BOB, SourceApi, TestResponse};
use time::OffsetDateTime;
use tokio::time::timeout;
use ubs_db::{
    build::jobs::{BuildJobRepository, BuildJobSelector, PgBuildJobQueue, PgBuildJobs},
    dispatch::DispatchQueue,
};
use ubs_model::{
    types::BuildOutcome,
    xml::{self, history::JobHistList},
};

const TARGET: &str = "/build/Core/standard/x86_64";
const PACKAGE: &str = "/source/Core/tool";
const PACKAGE_META: &str = "/source/Core/tool/_meta";
const OLDSOURCE: &str = "2ac8bd685591b40e412ee99b182f94c2";
const LEASE: Duration = Duration::from_secs(60);

async fn fixture() -> SourceApi {
    let api = SourceApi::start().await;
    api.call(
        Method::PUT,
        "/source/Core/_meta",
        Some(ADMIN),
        r#"<project><repository name="standard"><arch>x86_64</arch></repository></project>"#,
    )
    .await
    .assert_ok();
    create_package(&api).await;
    api
}

async fn create_package(api: &SourceApi) {
    api.call(Method::PUT, PACKAGE_META, Some(ADMIN), "<package/>")
        .await
        .assert_ok();
}

async fn get_reason(api: &SourceApi, name: &str) -> TestResponse {
    api.call(
        Method::GET,
        &format!("{TARGET}/{name}/_reason"),
        Some(BOB),
        "",
    )
    .await
}

fn reason_xml(response: &TestResponse) -> Document<'_> {
    response.assert_status(StatusCode::OK);
    assert_eq!(response.headers[header::CONTENT_TYPE], "application/xml");
    let document = Document::parse(response.text()).expect("well-formed reason XML");
    let root = document.root_element();
    assert!(root.has_tag_name("reason"), "{}", response.text());
    assert_eq!(root.attributes().len(), 0);
    document
}

fn assert_empty(response: &TestResponse) {
    let document = reason_xml(response);
    assert!(
        document.root_element().children().all(|node| {
            node.is_text() && node.text().is_some_and(|text| text.trim().is_empty())
        }),
        "expected an empty reason: {}",
        response.text()
    );
}

struct Reason<'a> {
    explain: &'a str,
    time: i64,
    oldsource: Option<&'a str>,
    changes: &'a [(&'a str, &'a str)],
}

impl Reason<'_> {
    async fn insert(
        &self,
        conn: &mut PgConnection,
        source_project: &str,
        name: &str,
    ) -> Result<()> {
        let changes: Vec<_> = self
            .changes
            .iter()
            .map(|(change, key)| json!({"change": change, "key": key}))
            .collect();
        let written = sqlx::query(
            "INSERT INTO package_build_reasons (
                repository_id, arch, package_id, package_name, decision_generation,
                explain, time, oldsource, packagechange
             )
             SELECT r.id, 'x86_64', k.id, $2, 1, $3, $4, $5, $6
             FROM projects p JOIN repositories r ON r.project_id = p.id
             JOIN projects producer ON producer.name = $1
             JOIN packages k ON k.project_id = producer.id
             WHERE p.name = 'Core' AND r.name = 'standard' AND k.name = 'tool'
               AND k.deleted_at IS NULL",
        )
        .bind(source_project)
        .bind(name)
        .bind(self.explain)
        .bind(self.time)
        .bind(self.oldsource)
        .bind(Json(changes))
        .execute(conn)
        .await?;
        assert_eq!(
            written.rows_affected(),
            1,
            "seed reason for {source_project}/{name}"
        );
        Ok(())
    }

    fn assert_response(&self, response: &TestResponse) {
        let document = reason_xml(response);
        let mut elements = document
            .root_element()
            .children()
            .filter(|node| node.is_element());
        let time = self.time.to_string();
        for (tag, text) in [("explain", self.explain), ("time", time.as_str())]
            .into_iter()
            .chain(self.oldsource.map(|value| ("oldsource", value)))
        {
            let node = elements
                .next()
                .unwrap_or_else(|| panic!("missing {tag}: {}", response.text()));
            assert!(node.has_tag_name(tag), "{}", response.text());
            assert_eq!(node.text(), Some(text), "{}", response.text());
        }
        for &(change, key) in self.changes {
            let node = elements
                .next()
                .unwrap_or_else(|| panic!("missing packagechange: {}", response.text()));
            assert!(node.has_tag_name("packagechange"), "{}", response.text());
            let attrs: Vec<_> = node
                .attributes()
                .map(|attr| (attr.name(), attr.value()))
                .collect();
            assert_eq!(
                attrs,
                [("change", change), ("key", key)],
                "{}",
                response.text()
            );
        }
        assert!(
            elements.next().is_none(),
            "unexpected XML: {}",
            response.text()
        );
    }
}

async fn job_history(api: &SourceApi) -> Result<JobHistList> {
    let response = api
        .call(
            Method::GET,
            &format!("{TARGET}/_jobhistory?package=tool"),
            Some(BOB),
            "",
        )
        .await;
    response.assert_status(StatusCode::OK);
    Ok(xml::from_str(response.text())?)
}

#[tokio::test]
async fn reason_is_visible_at_enqueue_commit_and_survives_completion_and_purge() -> Result<()> {
    let api = fixture().await;
    let pool = api.db().pool();
    assert_empty(&get_reason(&api, "tool").await);

    sqlx::query(
        "INSERT INTO build_job_history (
            project_name, repository_name, arch, package_name, job_id, attempt,
            srcmd5, versrel, bcnt, reason, ready_at, finished_at, code
         ) VALUES ('Core', 'standard', 'x86_64', 'tool', 100, 1, $1, '1-1', 1,
            'old completed build', to_timestamp(1492687344), to_timestamp(1492687507), 'succeeded')",
    )
    .bind(OLDSOURCE)
    .execute(pool)
    .await?;
    assert_empty(&get_reason(&api, "tool").await);

    let reason = Reason {
        explain: "source change",
        time: 1_700_000_001,
        oldsource: Some(OLDSOURCE),
        changes: &[("md5sum", "tool.spec")],
    };
    let mut tx = pool.begin().await?;
    let job_id: i64 = sqlx::query_scalar(
        "WITH queued AS (
             INSERT INTO build_jobs (
                 repository_id, repo_shard_id, arch, package_name, job_name, srcmd5,
                 versrel, bcnt, reason, buildinfo, epoch
             )
             SELECT r.id, p.repo_shard_id, 'x86_64', 'tool', 'tool',
                    '0123456789abcdef0123456789abcdef', '1-2', 1, 'job summary', '<buildinfo/>', 1
             FROM projects p JOIN repositories r ON r.project_id = p.id
             WHERE p.name = 'Core' AND r.name = 'standard'
             RETURNING id
         )
         INSERT INTO build_job_producers (job_id, package_id)
         SELECT queued.id, k.id FROM queued, packages k JOIN projects p ON p.id = k.project_id
         WHERE p.name = 'Core' AND k.name = 'tool' AND k.deleted_at IS NULL
         RETURNING job_id",
    )
    .fetch_one(&mut *tx)
    .await?;
    reason.insert(&mut tx, "Core", "tool").await?;
    // The API uses another connection while both writes are still uncommitted.
    assert_empty(&timeout(Duration::from_secs(5), get_reason(&api, "tool")).await?);
    tx.commit().await?;

    let pending = job_history(&api).await?;
    let [old] = pending.jobs.as_slice() else {
        panic!("expected only the old completed job while the new job is pending");
    };
    assert_eq!(old.reason.as_deref(), Some("old completed build"));
    reason.assert_response(&get_reason(&api, "tool").await);

    let arch = "x86_64".parse()?;
    let lease = PgBuildJobQueue::new(api.db())
        .claim(
            &BuildJobSelector {
                worker_incarnation: None,
                arch,
                host_arch: "x86_64".parse()?,
                session_id: "reason-test-session".into(),
            },
            1,
            LEASE,
            "reason-test-worker",
        )
        .await?
        .pop()
        .context("claim the new build")?
        .item
        .lease;
    assert_eq!(lease.job.id.get(), job_id);

    let mut tx = pool.begin().await?;
    PgBuildJobs.mark_started(&mut tx, lease).await?;
    PgBuildJobs
        .commit_result(&mut tx, lease, &BuildOutcome::Unchanged, &[])
        .await?;
    PgBuildJobs.mark_imported(&mut tx, lease.job).await?;
    tx.commit().await?;
    let history = job_history(&api).await?;
    assert!(history.jobs.iter().any(|job| {
        job.code == BuildOutcome::Unchanged && job.reason.as_deref() == Some("job summary")
    }));
    reason.assert_response(&get_reason(&api, "tool").await);

    let mut tx = pool.begin().await?;
    let cutoff = OffsetDateTime::now_utc() + LEASE;
    assert_eq!(PgBuildJobs.purge_terminal(&mut tx, cutoff).await?, 1);
    tx.commit().await?;
    reason.assert_response(&get_reason(&api, "tool").await);
    api.close().await;
    Ok(())
}

#[tokio::test]
async fn a_recreated_package_does_not_inherit_the_previous_instances_reason() -> Result<()> {
    let api = fixture().await;
    let old = Reason {
        explain: "previous incarnation",
        time: 1_700_000_001,
        oldsource: None,
        changes: &[],
    };
    old.insert(&mut *api.db().pool().acquire().await?, "Core", "tool")
        .await?;
    old.assert_response(&get_reason(&api, "tool").await);

    api.call(Method::DELETE, PACKAGE, Some(ADMIN), "")
        .await
        .assert_ok();
    get_reason(&api, "tool")
        .await
        .assert_status(StatusCode::NOT_FOUND);
    create_package(&api).await;
    assert_empty(&get_reason(&api, "tool").await);

    let new = Reason {
        explain: "new incarnation",
        time: old.time + 1,
        ..old
    };
    new.insert(&mut *api.db().pool().acquire().await?, "Core", "tool")
        .await?;
    new.assert_response(&get_reason(&api, "tool").await);
    api.close().await;
    Ok(())
}

#[tokio::test]
async fn reason_uses_exact_multibuild_name_and_escapes_ordered_changes() -> Result<()> {
    let api = fixture().await;
    let base = Reason {
        explain: "base package",
        time: 1_700_000_001,
        oldsource: None,
        changes: &[],
    };
    let debug = Reason {
        explain: r#"updates for <debug> & "tools""#,
        time: 1_700_000_002,
        oldsource: Some(OLDSOURCE),
        changes: &[
            (r#"changed & "new""#, r#"z/<input>&"quoted"'"#),
            ("removed", "a/tool.spec"),
            (r#"changed & "new""#, r#"z/<input>&"quoted"'"#),
        ],
    };
    let mut tx = api.db().pool().begin().await?;
    base.insert(&mut tx, "Core", "tool").await?;
    debug.insert(&mut tx, "Core", "tool:debug").await?;
    tx.commit().await?;

    base.assert_response(&get_reason(&api, "tool").await);
    debug.assert_response(&get_reason(&api, "tool:debug").await);
    assert_empty(&get_reason(&api, "tool:debug-extra").await);
    api.close().await;
    Ok(())
}

#[tokio::test]
async fn reason_uses_and_authorizes_the_first_effective_linked_source() -> Result<()> {
    const FLAVOR: &str = "tool:debug";
    const MULTIBUILD: &str = "<multibuild><flavor>debug</flavor></multibuild>";

    let api = SourceApi::start().await;
    for (uri, body) in [
        ("/source/AlphaFallback/_meta", "<project/>"),
        ("/source/AlphaFallback/tool/_meta", "<package/>"),
        ("/source/AlphaFallback/tool/_multibuild", MULTIBUILD),
        ("/source/ZuluSource/_meta", "<project/>"),
        ("/source/ZuluSource/tool/_meta", "<package/>"),
        ("/source/ZuluSource/tool/_multibuild", MULTIBUILD),
        (
            "/source/ZuluBridge/_meta",
            r#"<project><link project="ZuluSource"/></project>"#,
        ),
        (
            "/source/Core/_meta",
            r#"<project>
                <link project="ZuluBridge"/>
                <link project="AlphaFallback"/>
                <repository name="standard"><arch>x86_64</arch></repository>
            </project>"#,
        ),
    ] {
        api.call(Method::PUT, uri, Some(ADMIN), body)
            .await
            .assert_status(StatusCode::OK);
    }

    let winner = Reason {
        explain: "nested source changed",
        time: 1_700_000_001,
        oldsource: Some(OLDSOURCE),
        changes: &[("md5sum", "tool.spec")],
    };
    let fallback = Reason {
        explain: "later direct source changed",
        time: 1_700_000_002,
        oldsource: None,
        changes: &[],
    };
    let mut tx = api.db().pool().begin().await?;
    winner.insert(&mut tx, "ZuluSource", FLAVOR).await?;
    fallback.insert(&mut tx, "AlphaFallback", FLAVOR).await?;
    tx.commit().await?;

    // The nested source wins before the later direct link is visited.
    winner.assert_response(&get_reason(&api, FLAVOR).await);

    create_package(&api).await;
    api.call(
        Method::PUT,
        "/source/Core/tool/_multibuild",
        Some(ADMIN),
        MULTIBUILD,
    )
    .await
    .assert_status(StatusCode::OK);
    assert_empty(&get_reason(&api, FLAVOR).await);
    api.call(Method::DELETE, PACKAGE, Some(ADMIN), "")
        .await
        .assert_ok();

    for (metadata, status) in [
        (
            "<project><binarydownload><disable/></binarydownload></project>",
            StatusCode::FORBIDDEN,
        ),
        (
            "<project><access><disable/></access></project>",
            StatusCode::NOT_FOUND,
        ),
    ] {
        api.call(
            Method::PUT,
            "/source/ZuluSource/_meta",
            Some(ADMIN),
            metadata,
        )
        .await
        .assert_ok();
        let denied = get_reason(&api, FLAVOR).await;
        denied.assert_status(status);
        assert!(!denied.text().contains(winner.explain));
        assert!(!denied.text().contains(fallback.explain));
    }

    winner.assert_response(
        &api.call(
            Method::GET,
            &format!("{TARGET}/{FLAVOR}/_reason"),
            Some(ADMIN),
            "",
        )
        .await,
    );
    api.close().await;
    Ok(())
}
