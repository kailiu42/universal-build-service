use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use axum::Router;
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use tokio::net::TcpListener;

const CREDENTIAL: &str = "contract-token-sentinel";
const PAYLOAD: &[u8] = b"independently-authored source bytes\n";
const SUITE: &str = r#"
id = "p1/sample"

[[setup]]
kind = "http"
name = "reset"
identity = "writer"
request = { method = "DELETE", path = "/reset" }
expect = { allow_not_found = true }
body = { kind = "ignore" }

[[setup]]
kind = "http"
name = "create"
identity = "writer"
request = { method = "PUT", path = "/create" }
expect = { status = 200 }
body = { kind = "ignore" }

[[steps]]
kind = "http"
name = "ready"
identity = "writer"
request = { method = "GET", path = "/ready" }
expect = { status = 200, xml = [{ selector = "/result/@dirty", absent = true }, { selector = "/result/@revision", present = true }, { selector = "/result/@project", equals = "Test" }] }
body = { kind = "xml" }
until = [{ selector = "/result/@dirty", absent = true }]
timeout = 3
interval = 1
capture = { revision = "/result/@revision" }

[[steps]]
kind = "http"
name = "download"
identity = "writer"
request = { method = "GET", path = "/download/{{revision}}" }
expect = { status = 200, body_file = "source.txt" }
body = { kind = "bytes" }

[[teardown]]
kind = "http"
name = "cleanup-one"
identity = "writer"
request = { method = "DELETE", path = "/cleanup-one" }
expect = { allow_not_found = true }
body = { kind = "ignore" }

[[teardown]]
kind = "http"
name = "cleanup-two"
identity = "writer"
request = { method = "DELETE", path = "/cleanup-two" }
expect = { status = 200 }
body = { kind = "ignore" }
"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Pass,
    WrongStatus,
    WrongXml,
    WrongBytes,
    SetupFailure,
    CleanupFailure,
}

#[derive(Clone)]
struct Endpoint {
    mode: Mode,
    visits: Arc<Mutex<Vec<String>>>,
}

async fn serve(State(endpoint): State<Endpoint>, request: Request) -> impl IntoResponse {
    let path = request.uri().path();
    let method = request.method();
    if request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.as_bytes().strip_prefix(b"Bearer "))
        != Some(CREDENTIAL.as_bytes())
    {
        return (StatusCode::UNAUTHORIZED, Vec::new());
    }
    let mut visits = endpoint.visits.lock().expect("record request visits");
    let prior = visits.iter().filter(|visit| *visit == path).count();
    visits.push(path.to_owned());
    let failure = || format!("<status code=\"backend_error\">{CREDENTIAL}</status>").into_bytes();
    match (method.as_str(), path, endpoint.mode) {
        ("DELETE", "/reset", _) | ("DELETE", "/cleanup-one", Mode::Pass) => {
            (StatusCode::NOT_FOUND, failure())
        }
        ("PUT", "/create", Mode::SetupFailure)
        | ("DELETE", "/cleanup-one", Mode::CleanupFailure) => {
            (StatusCode::INTERNAL_SERVER_ERROR, failure())
        }
        ("GET", "/ready", Mode::WrongStatus) => (StatusCode::CONFLICT, failure()),
        ("GET", "/ready", Mode::WrongXml) => (
            StatusCode::OK,
            format!("<result revision=\"9\" project=\"{CREDENTIAL}\"/>").into_bytes(),
        ),
        ("GET", "/ready", Mode::Pass) if prior == 0 => (
            StatusCode::OK,
            br#"<result revision="7" project="Test" dirty="true"/>"#.to_vec(),
        ),
        ("GET", "/ready", _) => (
            StatusCode::OK,
            br#"<result revision="9" project="Test"/>"#.to_vec(),
        ),
        ("GET", "/download/9", Mode::WrongBytes) => {
            (StatusCode::OK, CREDENTIAL.as_bytes().to_vec())
        }
        ("GET", "/download/9", _) => (StatusCode::OK, PAYLOAD.to_vec()),
        ("PUT", "/create", _) | ("DELETE", "/cleanup-one" | "/cleanup-two", _) => {
            (StatusCode::OK, Vec::new())
        }
        _ => (StatusCode::BAD_REQUEST, Vec::new()),
    }
}

fn fixture(root: &Path, scenario: &str) -> Result<()> {
    fs::create_dir_all(root.join("scenarios/p1"))?;
    fs::write(root.join("schema-catalog.toml"), "[schemas]\n")?;
    fs::write(root.join("scenarios/p1/sample.toml"), scenario)?;
    fs::write(root.join("scenarios/p1/source.txt"), PAYLOAD)?;
    Ok(())
}

fn cli(root: &Path, args: &[&str]) -> Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_ubs-qa"))
        .current_dir(root)
        .args(["--root", ".", "--report-dir", "report"])
        .args(args)
        .env("CONTRACT_TEST_CREDENTIAL", CREDENTIAL)
        .env_remove("GITHUB_STEP_SUMMARY")
        .output()
        .context("running ubs-qa")
}

async fn exercise(mode: Mode) -> Result<(Output, serde_json::Value, Vec<String>)> {
    let root = tempfile::tempdir()?;
    fixture(root.path(), SUITE)?;
    let endpoint = Endpoint {
        mode,
        visits: Arc::default(),
    };
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    fs::create_dir(root.path().join("targets"))?;
    fs::write(
        root.path().join("targets/ubs-kind.toml"),
        format!(
            "base_url = 'http://{address}'\n[identities.writer]\n\
             auth = 'bearer'\ntoken_env = 'CONTRACT_TEST_CREDENTIAL'\n"
        ),
    )?;
    let app = Router::new().fallback(serve).with_state(endpoint.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let directory = root.path().to_owned();
    let output =
        tokio::task::spawn_blocking(move || cli(&directory, &["contract", "--suite", "p1"]))
            .await??;
    server.abort();
    let json = fs::read_to_string(root.path().join("report/report.json"))?;
    let markdown = fs::read_to_string(root.path().join("report/report.md"))?;
    assert!(!json.contains(CREDENTIAL));
    assert!(!markdown.contains(CREDENTIAL));
    assert!(!String::from_utf8_lossy(&output.stdout).contains(CREDENTIAL));
    assert!(!String::from_utf8_lossy(&output.stderr).contains(CREDENTIAL));
    let visits = std::mem::take(
        &mut *endpoint
            .visits
            .lock()
            .expect("take recorded request visits"),
    );
    Ok((output, serde_json::from_str(&json)?, visits))
}

#[tokio::test]
async fn contract_checks_only_the_settled_response_and_downloads_its_revision() -> Result<()> {
    let (output, _report, visits) = exercise(Mode::Pass).await?;
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(
        visits,
        [
            "/reset",
            "/create",
            "/ready",
            "/ready",
            "/download/9",
            "/cleanup-one",
            "/cleanup-two"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn contract_fails_on_wrong_status_xml_or_download_even_when_cleanup_passes() -> Result<()> {
    for (mode, step, detail, tries_download) in [
        (
            Mode::WrongStatus,
            "ready",
            "expected HTTP 200, got HTTP 409",
            false,
        ),
        (Mode::WrongXml, "ready", "violates an XML predicate", false),
        (
            Mode::WrongBytes,
            "download",
            "bytes do not match expected file",
            true,
        ),
    ] {
        let (output, report, visits) = exercise(mode).await?;
        assert_eq!(output.status.code(), Some(1), "{mode:?}");
        let steps = report["steps"].as_array().context("missing results")?;
        assert!(
            steps
                .iter()
                .any(|result| result["step"] == step && result["status"] == "mismatch")
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains(detail),
            "{mode:?}"
        );
        assert_eq!(
            visits.iter().any(|path| path.starts_with("/download/")),
            tries_download
        );
        assert!(visits.ends_with(&["/cleanup-one".into(), "/cleanup-two".into()]));
    }
    Ok(())
}

#[tokio::test]
async fn setup_failure_skips_contract_checks_and_cleanup_failure_does_not_skip_later_cleanup()
-> Result<()> {
    for (mode, failed, phase, should_check) in [
        (Mode::SetupFailure, "create", "setup", false),
        (Mode::CleanupFailure, "cleanup-one", "teardown", true),
    ] {
        let (output, report, visits) = exercise(mode).await?;
        assert_eq!(output.status.code(), Some(2), "{mode:?}");
        let steps = report["steps"].as_array().context("missing results")?;
        assert!(steps.iter().any(|step| {
            step["step"] == failed && step["phase"] == phase && step["status"] == "error"
        }));
        assert_eq!(visits.iter().any(|path| path == "/ready"), should_check);
        assert!(visits.ends_with(&["/cleanup-one".into(), "/cleanup-two".into()]));
    }
    Ok(())
}

#[test]
fn offline_lint_requires_only_declared_fixtures_not_a_target_or_recordings() -> Result<()> {
    let root = tempfile::tempdir()?;
    fixture(root.path(), SUITE)?;
    let lint = || cli(root.path(), &["check-contracts", "--suite", "p1"]);
    assert!(lint()?.status.success());
    fs::remove_file(root.path().join("scenarios/p1/source.txt"))?;
    let output = lint()?;
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("opening body_file source.txt"));
    let with_schema = SUITE.replace(
        "status = 200, xml",
        "status = 200, schema = 'result.rng', xml",
    );
    fixture(root.path(), &with_schema)?;
    let output = lint()?;
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("sync-upstream-api.sh"));
    Ok(())
}

#[test]
fn p2_rpm_fixtures_match_p1_byte_for_byte() -> Result<()> {
    let scenarios = Path::new(env!("CARGO_MANIFEST_DIR")).join("scenarios");
    let p1 = scenarios.join("p1/data/buildinfo/fixtures");
    let p2 = scenarios.join("p2/data/osc-build/fixtures");
    for file in [
        "compat-alt-b-1-1.noarch.rpm",
        "compat-libc-1-1.noarch.rpm",
        "compat-filesystem-1-1.noarch.rpm",
    ] {
        let read_fixture = |directory: &Path| {
            let path = directory.join(file);
            fs::read(&path).with_context(|| format!("read {}", path.display()))
        };
        assert!(
            read_fixture(&p1)? == read_fixture(&p2)?,
            "p2 fixture {file} differs from p1"
        );
    }
    Ok(())
}
