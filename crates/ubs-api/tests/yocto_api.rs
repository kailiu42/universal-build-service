#[path = "support/source.rs"]
pub mod support;

use std::num::NonZeroUsize;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use serde::Deserialize;
use serde_json::{Value, json};
use support::{ADMIN, ALICE, BOB, SourceApi, TestResponse};
use ubs_model::{
    events::{EventPayload, YoctoPlanRequestedV1},
    xml,
};

const CONFIG: &str = "/source/Compose/_yocto";
const HISTORY: &str = "/source/Compose/_yocto/history";
const COMPOSE_META: &str = r#"<project><person userid="alice" role="maintainer"/></project>"#;
const BASE_YAML: &str = "\
version: 1
release: kirkstone
bitbake: { project: Tool }
distro: poky
repositories: { standard: { machine: qemux86 } }
targets: [core-image-minimal]
";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const PACKAGE_CHECK: &str = "/source/Compose/_yocto/check/demo";
const UI_PACKAGE_FLAGS: &str = "/ui-api/v1/projects/Compose/yocto/packages/demo/flags";
const CHECK_ENABLE: &str = r#"<check><enable repository="standard"/></check>"#;
const UNMATCHED: &str = "x-ubs-check-unmatched";
const CHECK_PROJECT_META: &str = r#"<project>
    <person userid="alice" role="maintainer"/>
    <repository name="standard"><arch>x86_64</arch></repository>
</project>"#;

async fn meta(api: &SourceApi, project: &str, content: &str) {
    api.call(
        Method::PUT,
        &format!("/source/{project}/_meta"),
        Some(ADMIN),
        content.to_owned(),
    )
    .await
    .assert_ok();
}

async fn command(
    api: &SourceApi,
    project: &str,
    command: &str,
    actor: Option<&str>,
) -> TestResponse {
    api.call(
        Method::POST,
        &format!("/source/{project}/_yocto?cmd={command}"),
        actor,
        "",
    )
    .await
}

async fn setrole(api: &SourceApi, project: &str, role: &str) {
    command(api, project, &format!("setrole&role={role}"), Some(ADMIN))
        .await
        .assert_ok();
}

async fn setup_composition(api: &SourceApi) {
    api.call(Method::GET, "/source", Some(ALICE), "")
        .await
        .assert_status(StatusCode::OK);
    api.call(Method::GET, "/source", Some(BOB), "")
        .await
        .assert_status(StatusCode::OK);
    meta(api, "Compose", COMPOSE_META).await;
    setrole(api, "Compose", "composition").await;
    meta(api, "Tool", "<project/>").await;
    setrole(api, "Tool", "bitbake").await;
}

fn pinned(project: &str) -> String {
    format!("{BASE_YAML}pins: {{ {project}: '{COMMIT}' }}\n")
}

fn put_check(actor: &str, expected: Option<&str>, xml: &str) -> Request<Body> {
    let mut request =
        Request::put(PACKAGE_CHECK).header(header::AUTHORIZATION, format!("Bearer {actor}"));
    if let Some(tag) = expected {
        request = request.header(header::IF_MATCH, tag);
    }
    request.body(Body::from(xml.to_owned())).expect("XML PUT")
}

fn put_browser_flags(
    cookie: &str,
    csrf: Option<&str>,
    expected: Option<&str>,
    flags: &Value,
) -> Request<Body> {
    let mut request = Request::put(UI_PACKAGE_FLAGS)
        .header(header::COOKIE, cookie)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(csrf) = csrf {
        request = request.header("x-csrf-token", csrf);
    }
    if let Some(tag) = expected {
        request = request.header(header::IF_MATCH, tag);
    }
    request
        .body(Body::from(flags.to_string()))
        .expect("BFF PUT")
}

async fn browser_request(api: &SourceApi, uri: &str, cookie: &str) -> TestResponse {
    api.send(
        Request::get(uri)
            .header(header::COOKIE, cookie)
            .body(Body::empty())
            .expect("BFF GET"),
    )
    .await
}

async fn browser_session(api: &SourceApi, actor: &str) -> (String, String) {
    let cookie = api.session(actor).await;
    let session = browser_request(api, "/ui-api/v1/session", &cookie).await;
    session.assert_status(StatusCode::OK);
    let csrf = response_json(&session)["csrf_token"]
        .as_str()
        .expect("CSRF token")
        .to_owned();
    (cookie, csrf)
}

fn etag(response: &TestResponse) -> &str {
    response.headers[header::ETAG].to_str().expect("ETag")
}

fn response_json(response: &TestResponse) -> Value {
    serde_json::from_slice(&response.body).expect("JSON API response")
}

fn assert_browser_error(response: &TestResponse, status: StatusCode, code: &str) {
    response.assert_status(status);
    assert_eq!(response_json(response)["code"], code);
}

async fn check_fixture(api: &SourceApi) -> Value {
    setup_composition(api).await;
    meta(api, "Compose", CHECK_PROJECT_META).await;
    meta(api, "Recipes", "<project/>").await;
    setrole(api, "Recipes", "layer").await;
    let sources: Vec<i64> = sqlx::query_scalar(
        "WITH inserted AS (
             INSERT INTO yocto_layer_snapshots (project_id, commit_sha, subdir, manifest_sha256)
             SELECT id, $1, '', repeat('a', 64) FROM projects WHERE name IN ('Recipes', 'Tool')
             RETURNING id, project_id
         )
         SELECT inserted.id FROM inserted JOIN projects p ON p.id = inserted.project_id
         ORDER BY p.name DESC",
    )
    .bind(COMMIT)
    .fetch_all(api.db().pool())
    .await
    .expect("install frozen source snapshots");
    let [tool, recipes] = sources.as_slice() else {
        panic!("expected two frozen sources");
    };
    let inputs = json!({
        "schema_version": 1,
        "domain_id": 1,
        "release": "kirkstone",
        "executor_image": format!("sha256:{}", "a".repeat(64)),
        "bitbake": {"project": "Tool", "snapshot_id": tool, "commit": COMMIT},
        "core_snapshot": {"project": "Recipes", "snapshot_id": recipes, "commit": COMMIT},
        "layers": [],
        "machine": "qemux86",
        "distro": "poky",
        "targets": ["demo"],
        "config_rev": 1,
        "local_conf": "",
        "revisions": {}
    });
    install_check_plan(
        api,
        1,
        &inputs,
        &[
            ("demo-other", "recipes/demo-other.bb"),
            ("demo:native", "recipes/demo.bb"),
            ("demo:lib32", "recipes/demo.bb"),
        ],
    )
    .await;
    inputs
}

async fn install_check_plan(
    api: &SourceApi,
    generation: i64,
    inputs: &Value,
    units: &[(&str, &str)],
) {
    let mut tx = api.db().pool().begin().await.expect("begin plan fixture");
    let repo: i64 = sqlx::query_scalar(
        "INSERT INTO yocto_targets (repository_id, arch, requested_generation)
         SELECT r.id, 'x86_64', $1 FROM repositories r JOIN projects p ON p.id = r.project_id
         WHERE p.name = 'Compose' AND r.name = 'standard'
         ON CONFLICT (repository_id, arch)
         DO UPDATE SET requested_generation = excluded.requested_generation RETURNING repository_id",
    )
    .bind(generation)
    .fetch_one(&mut *tx)
    .await
    .expect("prepare the current target");
    let plan: i64 = sqlx::query_scalar(
        "WITH context AS (
             INSERT INTO yocto_contexts (repository_id, arch, digest, inputs)
             VALUES ($1, 'x86_64', lpad($2::bigint::text, 64, '0'), $3)
             RETURNING id, repository_id, arch
         ), task AS (
             INSERT INTO yocto_tasks
                 (kind, context_id, repository_id, arch, state, max_attempts, attempt, generation, settled_at)
             SELECT 'plan', id, repository_id, arch, 'succeeded', 1, 1, $2, 0 FROM context
             RETURNING context_id, repository_id, arch, id, generation
         )
         INSERT INTO yocto_plans
             (context_id, repository_id, arch, epoch, generation, settled_at, task_id, blob_sha256)
         SELECT context_id, repository_id, arch, 1, generation, 0, id, repeat('a', 64) FROM task
         RETURNING id",
    )
    .bind(repo)
    .bind(generation)
    .bind(inputs)
    .fetch_one(&mut *tx)
    .await
    .expect("insert plan and frozen context");
    for (unit, recipe) in units {
        sqlx::query(
            "INSERT INTO yocto_plan_units (plan_id, unit, pn, layer, recipe_path, appends, signature)
             VALUES ($1, $2, 'provider', 'Recipes', $3, '[]', repeat('b', 64))",
        )
        .bind(plan)
        .bind(unit)
        .bind(recipe)
        .execute(&mut *tx)
        .await
        .expect("insert an installed plan unit");
    }
    sqlx::query(
        "UPDATE yocto_targets SET current_plan_id = $2 WHERE repository_id = $1 AND arch = 'x86_64'",
    )
    .bind(repo)
    .bind(plan)
    .execute(&mut *tx)
    .await
    .expect("publish the plan");
    tx.commit().await.expect("commit installed plan");
}

#[tokio::test]
async fn logical_check_xml_and_bff_share_one_conditional_replacement() {
    let api = SourceApi::start().await;
    let inputs = check_fixture(&api).await;
    let read = || api.call(Method::GET, PACKAGE_CHECK, Some(BOB), "");
    let initial = read().await;
    initial.assert_api_wire_xml(StatusCode::OK);
    assert_eq!(initial.text(), "<check/>\n");
    assert!(!initial.headers.contains_key(UNMATCHED));
    let original = etag(&initial);
    assert!(original.starts_with('"') && original.ends_with('"'));

    let (cookie, csrf) = browser_session(&api, ALICE).await;
    let csrf = csrf.as_str();
    let browser_flags = browser_request(&api, UI_PACKAGE_FLAGS, &cookie).await;
    browser_flags.assert_status(StatusCode::OK);
    assert_eq!(etag(&browser_flags), original);
    let empty = json!({"flags": []});
    assert_eq!(response_json(&browser_flags), empty);
    let malformed_path = browser_request(
        &api,
        "/ui-api/v1/projects/Compose/yocto/packages/bad%20name/flags",
        &cookie,
    )
    .await;
    malformed_path.assert_status(StatusCode::BAD_REQUEST);
    assert_eq!(
        malformed_path.headers[header::CONTENT_TYPE],
        "application/problem+json"
    );

    let disabled = json!({"flags": [
        {"kind": "check", "state": "disable", "repository": null, "arch": null}
    ]});
    let denied = api
        .send(put_browser_flags(&cookie, None, Some(original), &disabled))
        .await;
    assert_browser_error(&denied, StatusCode::FORBIDDEN, "csrf_failed");
    let denied = api
        .send(put_browser_flags("", None, Some(original), &disabled))
        .await;
    assert_browser_error(&denied, StatusCode::UNAUTHORIZED, "authentication_required");
    let (bob_cookie, bob_csrf) = browser_session(&api, BOB).await;
    let denied = api
        .send(put_browser_flags(
            &bob_cookie,
            Some(&bob_csrf),
            Some(original),
            &disabled,
        ))
        .await;
    assert_browser_error(
        &denied,
        StatusCode::FORBIDDEN,
        "change_project_no_permission",
    );
    let missing = api
        .send(put_browser_flags(&cookie, Some(csrf), None, &disabled))
        .await;
    assert_browser_error(
        &missing,
        StatusCode::PRECONDITION_REQUIRED,
        "precondition_required",
    );
    api.send(put_check(ALICE, None, CHECK_ENABLE))
        .await
        .assert_error(StatusCode::PRECONDITION_REQUIRED, "precondition_required");
    let weak = format!("W/{original}");
    let failed = api.send(put_check(ALICE, Some(&weak), CHECK_ENABLE)).await;
    failed.assert_error(StatusCode::PRECONDITION_FAILED, "precondition_failed");
    assert_eq!(etag(&failed), original);
    let failed = api
        .send(put_browser_flags(
            &cookie,
            Some(csrf),
            Some(&weak),
            &disabled,
        ))
        .await;
    assert_browser_error(
        &failed,
        StatusCode::PRECONDITION_FAILED,
        "precondition_failed",
    );
    assert_eq!(etag(&failed), original);
    api.send(put_check(BOB, Some(original), CHECK_ENABLE))
        .await
        .assert_status(StatusCode::FORBIDDEN);
    for invalid in [
        "",
        "<build/>",
        "<check/><check/>",
        "<check><enable extra='x'/></check>",
        "<check><enable><disable/></enable></check>",
    ] {
        api.send(put_check(ALICE, Some(original), invalid))
            .await
            .assert_error(StatusCode::BAD_REQUEST, "invalid_check_rules");
    }
    let invalid = json!({"flags": [{"kind": "build", "state": "enable"}]});
    let invalid = api
        .send(put_browser_flags(
            &cookie,
            Some(csrf),
            Some(original),
            &invalid,
        ))
        .await;
    assert_browser_error(&invalid, StatusCode::BAD_REQUEST, "invalid_check_rules");

    let (xml, browser) = tokio::join!(
        api.send(put_check(ALICE, Some(original), CHECK_ENABLE)),
        api.send(put_browser_flags(
            &cookie,
            Some(csrf),
            Some(original),
            &disabled
        )),
    );
    let (winner, loser) = if xml.status == StatusCode::OK {
        (&xml, &browser)
    } else {
        (&browser, &xml)
    };
    winner.assert_status(StatusCode::OK);
    loser.assert_status(StatusCode::PRECONDITION_FAILED);
    let saved = etag(winner);
    assert_ne!(saved, original);
    assert_eq!(etag(loser), saved);
    assert_eq!(etag(&read().await), saved);
    let browser_flags = browser_request(&api, UI_PACKAGE_FLAGS, &cookie).await;
    assert_eq!(etag(&browser_flags), saved);
    let expected_flags = if xml.status == StatusCode::OK {
        json!({"flags": [
            {"kind": "check", "state": "enable", "repository": "standard", "arch": null}
        ]})
    } else {
        disabled
    };
    assert_eq!(response_json(&browser_flags), expected_flags);

    let unchanged = api
        .send(put_browser_flags(
            &cookie,
            Some(csrf),
            Some(saved),
            &expected_flags,
        ))
        .await;
    unchanged.assert_status(StatusCode::OK);
    assert_eq!(etag(&unchanged), saved);
    assert_eq!(response_json(&unchanged), expected_flags);

    meta(
        &api,
        "Recipes",
        r#"<project><sourceaccess><disable/></sourceaccess><repository name="layer"/></project>"#,
    )
    .await;
    let hidden = read().await;
    hidden.assert_error(StatusCode::FORBIDDEN, "yocto_references_forbidden");
    assert!(!hidden.headers.contains_key(header::ETAG));
    api.send(put_check(ALICE, Some(saved), "<check/>"))
        .await
        .assert_error(StatusCode::FORBIDDEN, "yocto_references_forbidden");

    // There is no replacement plan for this mother. Existing rules remain
    // readable and clearable, even though their old source is protected.
    install_check_plan(&api, 2, &inputs, &[]).await;
    let unmatched = read().await;
    unmatched.assert_status(StatusCode::OK);
    assert_eq!(etag(&unmatched), saved);
    assert_eq!(unmatched.headers[UNMATCHED], "true");
    let unmatched = browser_request(&api, UI_PACKAGE_FLAGS, &cookie).await;
    unmatched.assert_status(StatusCode::OK);
    assert_eq!(unmatched.headers[UNMATCHED], "true");
    assert_eq!(etag(&unmatched), saved);
    let new_rule = "<check><enable arch='x86_64'/></check>";
    api.send(put_check(ALICE, Some(saved), new_rule))
        .await
        .assert_error(StatusCode::BAD_REQUEST, "invalid_check_rules");
    let cleared = api
        .send(put_browser_flags(&cookie, Some(csrf), Some(saved), &empty))
        .await;
    cleared.assert_status(StatusCode::OK);
    assert_eq!(etag(&cleared), original);
    assert!(!cleared.headers.contains_key(UNMATCHED));
    read()
        .await
        .assert_error(StatusCode::NOT_FOUND, "unknown_package");

    let unknown = api
        .send(put_check(ALICE, Some(original), CHECK_ENABLE))
        .await;
    unknown.assert_error(StatusCode::NOT_FOUND, "unknown_package");
    let unknown = api
        .send(put_browser_flags(
            &cookie,
            Some(csrf),
            Some(original),
            &expected_flags,
        ))
        .await;
    assert_browser_error(&unknown, StatusCode::NOT_FOUND, "unknown_package");
    meta(
        &api,
        "Recipes",
        r#"<project><repository name="layer"/></project>"#,
    )
    .await;
    install_check_plan(
        &api,
        3,
        &inputs,
        &[
            ("demo:native", "recipes/demo.bb"),
            ("demo:lib32", "recipes/other.bb"),
        ],
    )
    .await;
    assert_eq!(etag(&read().await), original);
    api.send(put_check(ALICE, Some(original), CHECK_ENABLE))
        .await
        .assert_error(StatusCode::BAD_REQUEST, "invalid_check_rules");
    api.close().await;
}

#[tokio::test]
async fn logical_check_failed_replacements_preserve_saved_rules() {
    let api = SourceApi::start().await;
    check_fixture(&api).await;
    let read = || api.call(Method::GET, PACKAGE_CHECK, Some(ALICE), "");
    let initial = read().await;
    initial.assert_status(StatusCode::OK);
    let saved = api
        .send(put_check(ALICE, Some(etag(&initial)), CHECK_ENABLE))
        .await;
    saved.assert_status(StatusCode::OK);
    let tag = etag(&saved);
    let (cookie, csrf) = browser_session(&api, ADMIN).await;

    // A failed replacement must neither remove the old rules nor keep any
    // earlier valid rule from the rejected document.
    let duplicate = "<check><disable/><enable/></check>";
    api.send(put_check(ALICE, Some(tag), duplicate))
        .await
        .assert_error(StatusCode::BAD_REQUEST, "invalid_check_rules");
    let after_duplicate = read().await;
    after_duplicate.assert_status(StatusCode::OK);
    assert_eq!(etag(&after_duplicate), tag);
    assert_eq!(after_duplicate.body, saved.body);

    let invalid_scope = json!({"flags": [
        {"kind": "check", "state": "disable"},
        {"kind": "check", "state": "enable", "repository": "missing"}
    ]});
    let invalid = api
        .send(put_browser_flags(
            &cookie,
            Some(&csrf),
            Some(tag),
            &invalid_scope,
        ))
        .await;
    assert_browser_error(&invalid, StatusCode::BAD_REQUEST, "invalid_check_rules");
    let after_invalid = read().await;
    after_invalid.assert_status(StatusCode::OK);
    assert_eq!(etag(&after_invalid), tag);
    assert_eq!(after_invalid.body, saved.body);

    let locked = CHECK_PROJECT_META.replace("</project>", "<lock><enable/></lock></project>");
    meta(&api, "Compose", &locked).await;
    api.send(put_check(ADMIN, Some(tag), CHECK_ENABLE))
        .await
        .assert_error(StatusCode::FORBIDDEN, "change_project_no_permission");
    let denied = api
        .send(put_browser_flags(
            &cookie,
            Some(&csrf),
            Some(tag),
            &json!({"flags": []}),
        ))
        .await;
    assert_browser_error(
        &denied,
        StatusCode::FORBIDDEN,
        "change_project_no_permission",
    );
    api.close().await;
}

#[tokio::test]
async fn role_installation_requires_a_maintainer_and_a_compatible_empty_project() {
    let api = SourceApi::start().await;
    api.call(Method::GET, "/source", Some(ALICE), "")
        .await
        .assert_status(StatusCode::OK);
    meta(&api, "Layer", COMPOSE_META).await;
    command(&api, "Layer", "setrole&role=layer", None)
        .await
        .assert_status(StatusCode::UNAUTHORIZED);
    command(&api, "Layer", "setrole&role=layer", Some(BOB))
        .await
        .assert_status(StatusCode::FORBIDDEN);
    let before = api
        .call(Method::GET, "/source/Layer/_meta", Some(BOB), "")
        .await;
    before.assert_status(StatusCode::OK);
    assert!(!before.text().contains("<repository"));

    command(&api, "Layer", "setrole&role=layer", Some(ALICE))
        .await
        .assert_ok();
    let installed = api
        .call(Method::GET, "/source/Layer/_meta", Some(BOB), "")
        .await;
    installed.assert_status(StatusCode::OK);
    assert!(installed.text().contains(r#"<repository name="layer""#));
    assert!(!installed.text().contains("<arch>"));
    command(&api, "Layer", "setrole&role=layer", Some(ALICE))
        .await
        .assert_ok();
    assert_eq!(
        api.call(Method::GET, "/source/Layer/_meta", Some(BOB), "")
            .await
            .body,
        installed.body
    );
    command(&api, "Layer", "setrole&role=bitbake", Some(ADMIN))
        .await
        .assert_status(StatusCode::CONFLICT);
    command(&api, "Layer", "sync", Some(ALICE))
        .await
        .assert_status(StatusCode::BAD_REQUEST);
    meta(
        &api,
        "Layer",
        r#"<project><person userid="alice" role="maintainer"/><scmsync>https://example.test/layer.git</scmsync><repository name="layer"/></project>"#,
    ).await;
    command(&api, "Layer", "sync", Some(BOB))
        .await
        .assert_status(StatusCode::FORBIDDEN);
    command(&api, "Layer", "sync", Some(ALICE))
        .await
        .assert_ok();

    meta(&api, "Occupied", "<project/>").await;
    api.call(
        Method::PUT,
        "/source/Occupied/recipe/_meta",
        Some(ADMIN),
        "<package/>",
    )
    .await
    .assert_ok();
    command(&api, "Occupied", "setrole&role=layer", Some(ADMIN))
        .await
        .assert_status(StatusCode::BAD_REQUEST);
    let occupied = api
        .call(Method::GET, "/source/Occupied/_meta", Some(BOB), "")
        .await;
    occupied.assert_status(StatusCode::OK);
    assert!(!occupied.text().contains("<repository"));

    meta(
        &api,
        "OtherRepo",
        r#"<project><repository name="other"/></project>"#,
    )
    .await;
    meta(
        &api,
        "HasArch",
        r#"<project><repository name="layer"><arch>x86_64</arch></repository></project>"#,
    )
    .await;
    for project in ["OtherRepo", "HasArch"] {
        command(&api, project, "setrole&role=layer", Some(ADMIN))
            .await
            .assert_status(StatusCode::BAD_REQUEST);
    }
    api.close().await;
}

#[derive(Deserialize)]
struct HistoryPage {
    #[serde(rename = "@next_before")]
    next_before: Option<i64>,
    #[serde(rename = "revision")]
    revisions: Vec<HistoryRevision>,
}

#[derive(Deserialize)]
struct HistoryRevision {
    #[serde(rename = "@rev")]
    rev: i64,
    #[serde(rename = "@sha256")]
    sha256: String,
    user: String,
    comment: Option<String>,
}

#[tokio::test]
async fn xml_config_preserves_original_yaml_and_pages_revision_metadata() {
    let api =
        SourceApi::start_with_body_limit(NonZeroUsize::new(1024 * 1024).expect("fixture limit"))
            .await;
    setup_composition(&api).await;
    command(&api, "Compose", "sync", Some(ALICE))
        .await
        .assert_status(StatusCode::BAD_REQUEST);
    command(&api, "Compose", "plan", Some(ALICE))
        .await
        .assert_status(StatusCode::BAD_REQUEST);
    api.call(Method::GET, CONFIG, None, "")
        .await
        .assert_status(StatusCode::UNAUTHORIZED);
    api.call(Method::GET, HISTORY, None, "")
        .await
        .assert_status(StatusCode::UNAUTHORIZED);
    api.call(Method::GET, CONFIG, Some(BOB), "")
        .await
        .assert_status(StatusCode::NOT_FOUND);
    api.call(Method::PUT, CONFIG, None, BASE_YAML)
        .await
        .assert_status(StatusCode::UNAUTHORIZED);
    api.call(Method::PUT, CONFIG, Some(BOB), BASE_YAML)
        .await
        .assert_status(StatusCode::FORBIDDEN);
    api.call(Method::PUT, "/source/Tool/_yocto", Some(ADMIN), BASE_YAML)
        .await
        .assert_status(StatusCode::BAD_REQUEST);
    api.call(Method::PUT, CONFIG, Some(ALICE), " ".repeat(256 * 1024 + 1))
        .await
        .assert_status(StatusCode::PAYLOAD_TOO_LARGE);
    api.call(
        Method::PUT,
        CONFIG,
        Some(ALICE),
        BASE_YAML.replace("Tool", "Compose"),
    )
    .await
    .assert_status(StatusCode::BAD_REQUEST);
    api.call(
        Method::PUT,
        &format!("{CONFIG}?comment=first"),
        Some(ALICE),
        BASE_YAML,
    )
    .await
    .assert_ok();
    let updated = format!("# keep café and comments\n{BASE_YAML}");
    api.call(Method::PUT, CONFIG, Some(ALICE), updated.clone())
        .await
        .assert_ok();
    let latest = api.call(Method::GET, CONFIG, Some(BOB), "").await;
    latest.assert_status(StatusCode::OK);
    assert_eq!(
        latest.headers[header::CONTENT_TYPE],
        "text/plain; charset=utf-8"
    );
    assert_eq!(latest.text(), updated);
    let first = api
        .call(Method::GET, &format!("{CONFIG}?rev=1"), Some(BOB), "")
        .await;
    first.assert_status(StatusCode::OK);
    assert_eq!(first.text(), BASE_YAML);
    let page = api
        .call(Method::GET, &format!("{HISTORY}?limit=1"), Some(BOB), "")
        .await;
    page.assert_status(StatusCode::OK);
    assert!(!page.text().contains("core-image-minimal"));
    let page: HistoryPage = xml::from_str(page.text()).expect("Yocto history XML");
    assert_eq!(page.next_before, Some(2));
    let [latest_revision] = page.revisions.as_slice() else {
        panic!("one history entry expected")
    };
    assert_eq!(latest_revision.rev, 2);
    assert_eq!(latest_revision.user, "alice");
    assert!(latest_revision.comment.is_none());
    let older = api
        .call(
            Method::GET,
            &format!("{HISTORY}?before=2&limit=1"),
            Some(BOB),
            "",
        )
        .await;
    older.assert_status(StatusCode::OK);
    let older: HistoryPage = xml::from_str(older.text()).expect("older Yocto history XML");
    assert_eq!(older.next_before, None);
    let [original] = older.revisions.as_slice() else {
        panic!("one older history entry expected")
    };
    assert_eq!(original.rev, 1);
    assert_eq!(original.comment.as_deref(), Some("first"));
    let original_tag = first.headers[header::ETAG].to_str().expect("revision ETag");
    assert!(original_tag.contains(&original.sha256));
    for uri in [
        format!("{HISTORY}?before=0"),
        format!("{HISTORY}?limit=501"),
    ] {
        api.call(Method::GET, &uri, Some(BOB), "")
            .await
            .assert_status(StatusCode::BAD_REQUEST);
    }
    api.close().await;
}

#[tokio::test]
async fn composition_reference_checks_use_selected_yaml_and_current_paths_without_disclosure() {
    let api = SourceApi::start().await;
    setup_composition(&api).await;
    meta(&api, "SecretLayer", "<project/>").await;
    setrole(&api, "SecretLayer", "layer").await;
    let original = pinned("SecretLayer");
    api.call(Method::PUT, CONFIG, Some(ALICE), original.clone())
        .await
        .assert_ok();
    api.call(Method::GET, CONFIG, Some(ALICE), "")
        .await
        .assert_status(StatusCode::OK);

    meta(
        &api,
        "SecretLayer",
        r#"<project><access><disable/></access><repository name="layer"/></project>"#,
    )
    .await;
    let forbidden = api.call(Method::GET, CONFIG, Some(ALICE), "").await;
    forbidden.assert_status(StatusCode::FORBIDDEN);
    assert!(!forbidden.text().contains("SecretLayer"));
    let history = api.call(Method::GET, HISTORY, Some(ALICE), "").await;
    history.assert_status(StatusCode::FORBIDDEN);
    assert_eq!(history.body, forbidden.body);
    let denied = api
        .call(Method::PUT, CONFIG, Some(ALICE), original.clone())
        .await;
    let missing = api
        .call(Method::PUT, CONFIG, Some(ALICE), pinned("MissingLayer"))
        .await;
    denied.assert_status(StatusCode::BAD_REQUEST);
    assert_eq!(denied.body, missing.body);
    assert!(!denied.text().contains("SecretLayer"));
    api.call(Method::GET, CONFIG, Some(ADMIN), "")
        .await
        .assert_status(StatusCode::OK);

    api.call(Method::PUT, CONFIG, Some(ALICE), BASE_YAML)
        .await
        .assert_ok();
    api.call(Method::GET, CONFIG, Some(ALICE), "")
        .await
        .assert_status(StatusCode::OK);
    api.call(Method::GET, HISTORY, Some(ALICE), "")
        .await
        .assert_status(StatusCode::OK);
    let old = format!("{CONFIG}?rev=1");
    assert_eq!(
        api.call(Method::GET, &old, Some(ALICE), "").await.body,
        forbidden.body
    );
    api.call(Method::DELETE, "/source/SecretLayer", Some(ADMIN), "")
        .await
        .assert_ok();
    let restored_read = api.call(Method::GET, &old, Some(ALICE), "").await;
    restored_read.assert_status(StatusCode::OK);
    assert_eq!(restored_read.text(), original);

    meta(&api, "PathLayer", "<project/>").await;
    setrole(&api, "PathLayer", "layer").await;
    meta(
        &api,
        "Compose",
        r#"<project><person userid="alice" role="maintainer"/><repository name="standard"><path project="PathLayer" repository="layer"/></repository></project>"#,
    ).await;
    api.call(Method::GET, CONFIG, Some(ALICE), "")
        .await
        .assert_status(StatusCode::OK);
    meta(
        &api,
        "PathLayer",
        r#"<project><sourceaccess><disable/></sourceaccess><repository name="layer"/></project>"#,
    )
    .await;
    for uri in [CONFIG, HISTORY, &old] {
        let path_protected = api.call(Method::GET, uri, Some(ALICE), "").await;
        path_protected.assert_status(StatusCode::FORBIDDEN);
        assert_eq!(path_protected.body, forbidden.body);
    }
    let denied_path = api.call(Method::PUT, CONFIG, Some(ALICE), BASE_YAML).await;
    denied_path.assert_status(StatusCode::BAD_REQUEST);
    assert_eq!(denied_path.body, denied.body);
    meta(&api, "Compose", COMPOSE_META).await;
    meta(
        &api,
        "Tool",
        "<project><sourceaccess><disable/></sourceaccess></project>",
    )
    .await;
    let protected_tool = api.call(Method::GET, CONFIG, Some(ALICE), "").await;
    protected_tool.assert_status(StatusCode::FORBIDDEN);
    assert_eq!(protected_tool.body, forbidden.body);
    api.close().await;
}

#[tokio::test]
async fn xml_plan_requests_advance_only_selected_targets_and_roll_back_without_an_event() {
    let api = SourceApi::start().await;
    setup_composition(&api).await;
    const REPOSITORIES: &str =
        r#"<repository name="standard"><arch>x86_64</arch><arch>aarch64</arch></repository>"#;
    let project_meta = |flags| {
        format!(
            r#"<project><person userid="alice" role="maintainer"/>{flags}{REPOSITORIES}</project>"#
        )
    };
    meta(&api, "Compose", &project_meta("")).await;
    api.call(Method::PUT, CONFIG, Some(ALICE), BASE_YAML)
        .await
        .assert_ok();

    const SCOPED: &str = "plan&repository=standard&arch=x86_64";
    command(&api, "Compose", SCOPED, Some(BOB))
        .await
        .assert_status(StatusCode::FORBIDDEN);
    for invalid in ["plan&repository=missing", "plan&arch=ppc64le"] {
        command(&api, "Compose", invalid, Some(ALICE))
            .await
            .assert_status(StatusCode::BAD_REQUEST);
    }
    command(&api, "Tool", "plan", Some(ADMIN))
        .await
        .assert_status(StatusCode::BAD_REQUEST);
    let pool = api.db().pool();
    let outbox = || {
        sqlx::query_as::<_, (i16, Value)>(
            "SELECT version, payload FROM events WHERE kind = $1 ORDER BY id",
        )
        .bind(YoctoPlanRequestedV1::TYPE)
        .fetch_all(pool)
    };
    assert!(outbox().await.expect("read outbox").is_empty());

    let list = || api.call(Method::GET, "/source/Compose/_yocto/plan", Some(BOB), "");
    for generation in ["1", "2"] {
        let receipt = command(&api, "Compose", SCOPED, Some(ALICE)).await;
        receipt.assert_api_wire_xml(StatusCode::OK);
        let document = roxmltree::Document::parse(receipt.text()).expect("plan receipt");
        let status = document.root_element();
        assert_eq!(status.tag_name().name(), "status");
        assert_eq!(status.attribute("code"), Some("ok"));
        let receipts: Vec<_> = status
            .children()
            .filter(|node| node.has_tag_name("data"))
            .map(|node| (node.attribute("name"), node.text()))
            .collect();
        assert_eq!(receipts, [(Some("standard/x86_64"), Some(generation))]);
    }
    let listing = list().await;
    listing.assert_api_wire_xml(StatusCode::OK);
    let document = roxmltree::Document::parse(listing.text()).expect("plan list");
    let plans = document.root_element();
    assert_eq!(plans.tag_name().name(), "yoctoplans");
    let mut targets: Vec<_> = plans
        .children()
        .filter(|node| node.has_tag_name("target"))
        .map(|node| {
            (
                node.attribute("repository"),
                node.attribute("arch"),
                node.attribute("requested"),
                node.attribute("phase"),
            )
        })
        .collect();
    targets.sort_unstable();
    assert_eq!(
        targets,
        [
            (Some("standard"), Some("aarch64"), Some("0"), Some("idle")),
            (Some("standard"), Some("x86_64"), Some("2"), Some("idle")),
        ]
    );
    let filtered = api
        .call(
            Method::GET,
            "/source/Compose/_yocto/plan?repository=standard&arch=aarch64",
            Some(BOB),
            "",
        )
        .await;
    filtered.assert_api_wire_xml(StatusCode::OK);
    let document = roxmltree::Document::parse(filtered.text()).expect("filtered plan list");
    let [target]: [_; 1] = document
        .root_element()
        .children()
        .filter(|node| node.has_tag_name("target"))
        .collect::<Vec<_>>()
        .try_into()
        .expect("one selected target");
    assert_eq!(target.attribute("arch"), Some("aarch64"));

    let events = outbox().await.expect("read request events");
    let event = json!({"project": "Compose", "repository": "standard", "arch": "x86_64"});
    let version = i16::try_from(YoctoPlanRequestedV1::VERSION).expect("outbox version");
    assert_eq!(events, [(version, event.clone()), (version, event)]);

    // Force the final outbox write to fail after registering a request for both targets.
    sqlx::query(
        "ALTER TABLE events ADD CONSTRAINT reject_unscoped_plan_request
         CHECK (kind <> 'yocto.plan.requested' OR payload ? 'repository')",
    )
    .execute(pool)
    .await
    .expect("reject future plan request events");
    command(&api, "Compose", "plan", Some(ALICE))
        .await
        .assert_status(StatusCode::INTERNAL_SERVER_ERROR);
    meta(&api, "Compose", &project_meta("<lock><enable/></lock>")).await;
    command(&api, "Compose", SCOPED, Some(ALICE))
        .await
        .assert_error(StatusCode::FORBIDDEN, "locked");
    let after = list().await;
    after.assert_status(StatusCode::OK);
    assert_eq!(after.body, listing.body);
    assert_eq!(outbox().await.expect("read outbox after failure"), events);
    api.close().await;
}
