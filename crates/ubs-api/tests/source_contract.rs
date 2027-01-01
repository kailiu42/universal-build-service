//! Source API contracts against fixed expected responses.

#[path = "support/contract_xml.rs"]
mod contract_xml;
#[path = "support/source.rs"]
pub mod support;

use std::{borrow::Cow, collections::HashMap};

use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use contract_xml::{assert_xml_eq, golden_body, revision_srcmd5, scenario_body};
use support::{ALICE, BOB, SourceApi, TestResponse, xml};

const ENTRY_MTIME: &[&str] = &["/directory/entry/@mtime"];
const REVISION_TIME: &[&str] = &["/revision/time"];
const HISTORY_TIME: &[&str] = &["/revisionlist/revision/time"];
// UBS-88: Spec probing is still gated, so these revisions report "unknown", not "1.2".
const SPEC_REVISION: &[&str] = &["/revision/time", "/revision/version"];
const SPEC_HISTORY: &[&str] = &[
    "/revisionlist/revision/time",
    "/revisionlist/revision/version",
];

#[derive(Clone, Copy)]
enum Payload {
    XmlFile(&'static str),
    BinaryFile(&'static str),
    TextFile(&'static str),
    XmlTemplate(&'static str),
}

impl Payload {
    fn body(self, suite: &str, captures: &Captures) -> (&'static str, Body) {
        match self {
            Self::XmlFile(file) => ("application/xml", scenario_body(suite, file).into()),
            Self::BinaryFile(file) => (
                "application/octet-stream",
                scenario_body(suite, file).into(),
            ),
            Self::TextFile(file) => ("text/plain", scenario_body(suite, file).into()),
            Self::XmlTemplate(xml) => (
                "application/xml",
                interpolate(xml, captures).into_owned().into(),
            ),
        }
    }
}

enum Comparison {
    Xml {
        masks: &'static [&'static str],
        unordered: &'static [&'static str],
    },
    ExactBytes,
}

struct Step {
    name: &'static str,
    method: &'static Method,
    path: &'static str,
    token: &'static str,
    media_type: &'static str,
    payload: Option<Payload>,
    capture_srcmd5: Option<&'static str>,
    compare: Comparison,
}

impl Step {
    const fn read(name: &'static str, path: &'static str) -> Self {
        Self {
            token: BOB,
            ..Self::write(name, &Method::GET, path)
        }
    }

    const fn write(name: &'static str, method: &'static Method, path: &'static str) -> Self {
        Self {
            name,
            method,
            path,
            token: ALICE,
            media_type: xml::CONTENT_TYPE,
            payload: None,
            capture_srcmd5: None,
            compare: Comparison::Xml {
                masks: &[],
                unordered: &[],
            },
        }
    }

    const fn masked(self, masks: &'static [&'static str]) -> Self {
        Self {
            compare: Comparison::Xml {
                masks,
                unordered: &[],
            },
            ..self
        }
    }

    const fn exact(self) -> Self {
        Self {
            compare: Comparison::ExactBytes,
            ..self
        }
    }

    const fn link_directory(self) -> Self {
        Self {
            // OBS puts linkinfo first; UBS uses the directory schema order.
            compare: Comparison::Xml {
                masks: ENTRY_MTIME,
                unordered: &["/directory"],
            },
            ..self
        }
    }

    const fn with_alice(self) -> Self {
        Self {
            token: ALICE,
            ..self
        }
    }

    const fn media_type(self, media_type: &'static str) -> Self {
        Self { media_type, ..self }
    }

    const fn payload(self, payload: Payload) -> Self {
        Self {
            payload: Some(payload),
            ..self
        }
    }

    const fn capture_srcmd5(self, name: &'static str) -> Self {
        Self {
            capture_srcmd5: Some(name),
            ..self
        }
    }
}

struct Setup {
    path: &'static str,
    payload: Payload,
}

const PROJECT_META: Setup = Setup {
    path: "/_meta",
    payload: Payload::XmlFile("project.xml"),
};

const DEMO_META: Setup = Setup {
    path: "/demo/_meta",
    payload: Payload::XmlFile("package.xml"),
};

const COMMIT_DIRECT: &[Step] = &[
    Step::write(
        "commit-spec",
        &Method::PUT,
        "/demo/demo.spec?comment=add%20spec",
    )
    .payload(Payload::BinaryFile("demo.spec"))
    .masked(SPEC_REVISION),
    Step::write(
        "commit-file",
        &Method::PUT,
        "/demo/notes.txt?comment=add%20notes",
    )
    .payload(Payload::BinaryFile("notes.txt"))
    .masked(SPEC_REVISION)
    .capture_srcmd5("notes_srcmd5"),
    Step::read("list-files", "/demo").masked(ENTRY_MTIME),
    Step::read("download-file", "/demo/notes.txt")
        .media_type("application/octet-stream")
        .exact(),
    Step::write(
        "delete-file",
        &Method::DELETE,
        "/demo/notes.txt?comment=remove%20notes",
    )
    .exact(),
    Step::read("list-after-delete", "/demo").masked(ENTRY_MTIME),
    Step::read("source-history", "/demo/_history").masked(SPEC_HISTORY),
    Step::read("download-by-revision", "/demo/notes.txt?rev=2")
        .media_type("application/octet-stream")
        .exact(),
    Step::read("download-by-srcmd5", "/demo/notes.txt?rev={{notes_srcmd5}}")
        .media_type("application/octet-stream")
        .exact(),
];

const COMMIT_UPLOAD: &[Step] = &[
    Step::write("upload-file", &Method::PUT, "/demo/payload.txt?rev=upload")
        .payload(Payload::BinaryFile("published.txt")),
    Step::read("list-uploaded-files", "/demo?rev=upload")
        .with_alice()
        .masked(ENTRY_MTIME),
    Step::read("list-empty-head", "/demo?rev=latest"),
    Step::write(
        "commit-upload",
        &Method::POST,
        "/demo?cmd=commit&comment=publish%20upload",
    )
    .masked(REVISION_TIME),
    Step::read("list-committed-files", "/demo?rev=latest").masked(ENTRY_MTIME),
    Step::write(
        "stage-replacement",
        &Method::PUT,
        "/demo/payload.txt?rev=upload",
    )
    .payload(Payload::BinaryFile("discarded.txt")),
    Step::write("discard-upload", &Method::POST, "/demo?cmd=deleteuploadrev").exact(),
    Step::read("list-after-discard", "/demo?rev=upload")
        .with_alice()
        .masked(ENTRY_MTIME),
    Step::read("download-after-discard", "/demo/payload.txt?rev=latest")
        .media_type("application/octet-stream")
        .exact(),
];

const COMMITFILELIST: &[Step] = &[
    Step::write(
        "negotiate-missing",
        &Method::POST,
        "/demo?cmd=commitfilelist&withvalidate=1",
    )
    .payload(Payload::XmlFile("filelist.xml")),
    Step::write(
        "upload-missing-blob",
        &Method::PUT,
        "/demo/payload.txt?rev=repository",
    )
    .payload(Payload::BinaryFile("payload.txt")),
    Step::write(
        "negotiate-hash",
        &Method::POST,
        "/demo?cmd=commitfilelist&withvalidate=1",
    )
    .payload(Payload::XmlFile("filelist.xml")),
    Step::write(
        "commit-complete-filelist",
        &Method::POST,
        "/demo?cmd=commitfilelist&withvalidate=1&comment=validated%20commit",
    )
    .payload(Payload::XmlFile("verified-filelist.xml"))
    .masked(ENTRY_MTIME),
    Step::read("download-committed-blob", "/demo/payload.txt?rev=latest")
        .media_type("application/octet-stream")
        .exact(),
];

const LINK_SETUP: &[Setup] = &[
    PROJECT_META,
    Setup {
        path: "/target/_meta",
        payload: Payload::XmlFile("target.xml"),
    },
    Setup {
        path: "/linked/_meta",
        payload: Payload::XmlFile("linked.xml"),
    },
    Setup {
        path: "/target/shared.txt",
        payload: Payload::BinaryFile("shared-target.txt"),
    },
];

const LINK: &[Step] = &[
    Step::write(
        "commit-target-base",
        &Method::PUT,
        "/target/target-only.txt?comment=target%20base",
    )
    .payload(Payload::BinaryFile("target-base.txt"))
    .masked(REVISION_TIME)
    .capture_srcmd5("base_srcmd5"),
    Step::write(
        "commit-link",
        &Method::PUT,
        "/linked/_link?comment=link%20target",
    )
    .payload(Payload::XmlTemplate(
        r#"<link package="target" baserev="{{base_srcmd5}}"/>"#,
    ))
    .masked(REVISION_TIME),
    Step::read("list-unexpanded", "/linked").link_directory(),
    Step::write(
        "advance-target",
        &Method::PUT,
        "/target/target-only.txt?comment=advance%20target",
    )
    .payload(Payload::BinaryFile("target-head.txt"))
    .masked(REVISION_TIME),
    Step::read("list-expanded", "/linked?expand=1").link_directory(),
    Step::read("list-base", "/linked?expand=1&linkrev=base").link_directory(),
    Step::write(
        "commit-overlay",
        &Method::PUT,
        "/linked/shared.txt?comment=override%20shared%20file",
    )
    .payload(Payload::BinaryFile("shared-local.txt"))
    .masked(REVISION_TIME),
    Step::read("list-overlay", "/linked?expand=1").link_directory(),
    Step::read("download-overridden-file", "/linked/shared.txt?expand=1")
        .media_type("application/octet-stream")
        .exact(),
    Step::read("link-history", "/linked/_history").masked(HISTORY_TIME),
    Step::write("delete-target", &Method::DELETE, "/target?force=1").exact(),
    Step::read("list-broken-link", "/linked").link_directory(),
];

const PACKAGE_META: &[Step] = &[
    Step::write(
        "create-package",
        &Method::PUT,
        "/demo/_meta?comment=create%20package",
    )
    .exact()
    .payload(Payload::XmlFile("initial.xml")),
    Step::read("read-initial-meta", "/demo/_meta"),
    Step::write(
        "update-package",
        &Method::PUT,
        "/demo/_meta?comment=update%20package",
    )
    .exact()
    .payload(Payload::XmlFile("updated.xml")),
    Step::read("read-updated-meta", "/demo/_meta"),
    Step::read("meta-history", "/demo/_history?meta=1").masked(HISTORY_TIME),
    Step::read("read-old-meta", "/demo/_meta?rev=1"),
];

const PROJECT_META_STEPS: &[Step] = &[
    Step::write(
        "create-project",
        &Method::PUT,
        "/_meta?comment=create%20project",
    )
    .exact()
    .payload(Payload::XmlFile("initial.xml")),
    Step::read("read-auto-maintainer", "/_meta").with_alice(),
    Step::write(
        "update-project",
        &Method::PUT,
        "/_meta?comment=update%20project",
    )
    .exact()
    .payload(Payload::XmlFile("updated.xml")),
    Step::read("read-updated-meta", "/_meta"),
    Step::read("list-empty-project", ""),
    Step::read("meta-history", "/_project/_history?meta=1").masked(HISTORY_TIME),
];

const PRJCONF: &[Step] = &[
    Step::read("read-empty-config", "/_config")
        .media_type("text/plain")
        .exact(),
    Step::write(
        "write-config",
        &Method::PUT,
        "/_config?comment=set%20project%20config",
    )
    .exact()
    .payload(Payload::TextFile("prjconf")),
    Step::read("read-config", "/_config")
        .media_type("text/plain")
        .exact(),
    Step::read("config-history", "/_project/_history").masked(HISTORY_TIME),
];

#[tokio::test]
async fn commit_direct() {
    check_contract("commit-direct", &[PROJECT_META, DEMO_META], COMMIT_DIRECT).await;
}

#[tokio::test]
async fn commit_upload() {
    check_contract("commit-upload", &[PROJECT_META, DEMO_META], COMMIT_UPLOAD).await;
}

#[tokio::test]
async fn commitfilelist() {
    check_contract("commitfilelist", &[PROJECT_META, DEMO_META], COMMITFILELIST).await;
}

#[tokio::test]
async fn link() {
    check_contract("link", LINK_SETUP, LINK).await;
}

#[tokio::test]
async fn package_meta() {
    check_contract("package-meta", &[PROJECT_META], PACKAGE_META).await;
}

#[tokio::test]
async fn project_meta() {
    check_contract("project-meta", &[], PROJECT_META_STEPS).await;
}

#[tokio::test]
async fn prjconf() {
    check_contract("prjconf", &[PROJECT_META], PRJCONF).await;
}

async fn check_contract(suite: &str, setup: &[Setup], steps: &[Step]) {
    let api = SourceApi::start().await;
    if suite == "project-meta" {
        // Upstream already knows Bob when the updated metadata names him as bugowner.
        api.call(Method::GET, "/source", Some(BOB), "")
            .await
            .assert_status(StatusCode::OK);
    }
    let mut captures = Captures::new();
    for seed in setup {
        let path = format!("/source/home:alice:compat-{suite}{}", seed.path);
        send(
            &api,
            Method::PUT,
            &path,
            ALICE,
            Some(seed.payload),
            suite,
            &captures,
        )
        .await
        .assert_status(StatusCode::OK);
    }

    for step in steps {
        let context = format!("p1/{suite}/{}", step.name);
        let path = format!(
            "/source/home:alice:compat-{suite}{}",
            interpolate(step.path, &captures)
        );
        let response = send(
            &api,
            step.method.clone(),
            &path,
            step.token,
            step.payload,
            suite,
            &captures,
        )
        .await;
        response.assert_status(StatusCode::OK);
        assert_eq!(
            response.headers[header::CONTENT_TYPE],
            step.media_type,
            "{context}: content type"
        );

        let extension = match step.media_type {
            xml::CONTENT_TYPE => "xml",
            "text/plain" => "txt",
            "application/octet-stream" => "bin",
            media_type => panic!("{context}: no fixture extension for {media_type}"),
        };
        let expected = golden_body(suite, step.name, extension);
        match step.compare {
            Comparison::Xml { masks, unordered } => {
                assert_xml_eq(&response.body, &expected, masks, unordered, &context);
            }
            Comparison::ExactBytes => {
                assert_eq!(
                    response.body.as_ref(),
                    expected,
                    "{context}: response bytes"
                );
            }
        }
        if let Some(name) = step.capture_srcmd5 {
            let prior = captures.insert(name, revision_srcmd5(&response.body, &context));
            assert!(prior.is_none(), "{context}: duplicate capture {name:?}");
        }
    }

    api.close().await;
}

async fn send(
    api: &SourceApi,
    method: Method,
    path: &str,
    token: &str,
    payload: Option<Payload>,
    suite: &str,
    captures: &Captures,
) -> TestResponse {
    let mut request = Request::builder().method(method).uri(path);
    request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    let body = if let Some(payload) = payload {
        let (content_type, body) = payload.body(suite, captures);
        request = request.header(header::CONTENT_TYPE, content_type);
        body
    } else {
        Body::empty()
    };
    api.send(request.body(body).expect("p1 contract request"))
        .await
}

type Captures = HashMap<&'static str, String>;

fn interpolate<'a>(template: &'a str, captures: &Captures) -> Cow<'a, str> {
    let Some((prefix, mut rest)) = template.split_once("{{") else {
        return Cow::Borrowed(template);
    };
    let mut resolved = String::from(prefix);
    loop {
        let (name, suffix) = rest
            .split_once("}}")
            .unwrap_or_else(|| panic!("unterminated capture in {template:?}"));
        let value = captures
            .get(name)
            .unwrap_or_else(|| panic!("unknown capture {name:?} in {template:?}"));
        resolved.push_str(value);
        if let Some((literal, next)) = suffix.split_once("{{") {
            resolved.push_str(literal);
            rest = next;
        } else {
            resolved.push_str(suffix);
            return Cow::Owned(resolved);
        }
    }
}
