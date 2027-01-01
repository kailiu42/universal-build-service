#[path = "support/build_reads.rs"]
pub mod build_reads;
#[path = "support/source.rs"]
pub mod support;

use std::sync::Arc;

use axum::http::{Method, StatusCode};
use build_reads::FakeBuildReads;
use support::{ADMIN, BOB, SourceApi};
use ubs_model::xml;

#[tokio::test]
async fn walk_visible_targets_and_list_scheduler_flavors() {
    let reads = Arc::new(FakeBuildReads::default());
    reads.set_results(
        xml::from_str(
            r#"<resultlist><result project="Core" repository="standard" arch="x86_64">
           <status package="app:debug" code="building"/></result></resultlist>"#,
        )
        .expect("status fixture"),
    );
    for target in ["Core/standard/x86_64", "Hidden/standard/x86_64"] {
        reads.set_repository_status(
            target.parse().expect("build target"),
            xml::from_str(
                r#"<status code="building" dirty="true"><details>recalculating</details></status>"#,
            )
            .expect("repository status"),
        );
    }
    let api = SourceApi::configured(None, |api, _| api.with_build_reads(reads)).await;
    for (name, meta) in [
        (
            "Core",
            r#"<project><repository name="standard"><arch>x86_64</arch></repository></project>"#,
        ),
        ("Hidden", "<project><access><disable/></access></project>"),
    ] {
        api.call(
            Method::PUT,
            &format!("/source/{name}/_meta"),
            Some(ADMIN),
            meta,
        )
        .await
        .assert_ok();
    }
    for (path, expected) in [
        ("/build", "Core"),
        ("/build/Core", "standard"),
        ("/build/Core/standard", "x86_64"),
        ("/build/Core/standard/x86_64", "app:debug"),
    ] {
        api.call(Method::GET, path, None, "")
            .await
            .assert_error(StatusCode::UNAUTHORIZED, "authentication_required");
        let response = api.call(Method::GET, path, Some(BOB), "").await;
        if path == "/build" {
            response.assert_api_xml(StatusCode::OK, "directory.xsd");
        } else {
            response.assert_backend_xml(StatusCode::OK, "directory.xsd");
        }
        assert!(response.text().contains(&format!("name=\"{expected}\"")));
        assert!(!response.text().contains("Hidden"));
        api.call(Method::GET, &format!("{path}?extra=1"), Some(BOB), "")
            .await
            .assert_error(StatusCode::BAD_REQUEST, "400");
    }
    let response = api
        .call(
            Method::GET,
            "/build/Core/standard/x86_64?view=status",
            Some(BOB),
            "",
        )
        .await;
    response.assert_backend_wire_xml(StatusCode::OK);
    let document = roxmltree::Document::parse(response.text()).expect("status XML");
    let status = document.root_element();
    assert!(status.has_tag_name("status"));
    assert_eq!(status.attribute("code"), Some("building"));
    assert_eq!(status.attribute("dirty"), Some("true"));
    assert_eq!(
        status
            .children()
            .find(|n| n.has_tag_name("details"))
            .and_then(|n| n.text()),
        Some("recalculating")
    );
    assert!(!response.text().contains("buildid"));
    for view in ["binaryversions", "binarychecksums", "binaryversionscookie"] {
        api.call(
            Method::GET,
            &format!("/build/Core/standard/x86_64?view={view}"),
            Some(BOB),
            "",
        )
        .await
        .assert_error(StatusCode::BAD_REQUEST, "unsupported");
    }
    for (path, code) in [
        (
            "/build/Hidden/standard/x86_64?view=status",
            "unknown_project",
        ),
        ("/build/Core/standard/i586?view=status", "not_found"),
        ("/build/Hidden", "unknown_project"),
        ("/build/Hidden/standard", "unknown_project"),
        ("/build/Hidden/standard/x86_64", "unknown_project"),
        ("/build/Missing", "unknown_project"),
        ("/build/Core/missing", "not_found"),
        ("/build/Core/standard/i586", "not_found"),
    ] {
        api.call(Method::GET, path, Some(BOB), "")
            .await
            .assert_error(StatusCode::NOT_FOUND, code);
    }
    api.close().await;
}
