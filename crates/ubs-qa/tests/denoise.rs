// SPDX-License-Identifier: Apache-2.0

use std::{
    fs,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use anyhow::{Context, Result, ensure};
use axum::{
    Router,
    extract::{Request, State},
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::{net::TcpListener, process::Command};

const EPOCH: u64 = 1_700_000_000;
const PROJECT: &str = "QA:Noise";
const REPO: &str = "standard";
const ARCH: &str = "x86_64";
const PROFILE: &str = "frozen";
const TOKEN: &str = "fixture-token";
const COOKIE: &str = "ubs=fixture-cookie";
const NOISE: &str = "lib-noise_1-1_amd64.deb";
const CONTROL: &str = "lib-control_1-1_amd64.deb";
const OTHER: &str = "lib-other_1-1_amd64.deb";
const UNKNOWN: &str = "lib-unknown_1-1_amd64.deb";
const PACKAGES: &[&str] = &[
    "producer:flavor",
    "control",
    "other",
    "down-single",
    "down-multi",
    "down-path",
    "down-missing",
    "down-stale",
    "down-source",
    "down-exact",
    "down-no-id",
    "down-window",
    "down-premature",
    "down-unrelated",
    "unknown-producer",
    "down-unknown",
];

struct Job<'a> {
    package: &'a str,
    id: u64,
    attempt: u32,
    counter: u32,
    ready: u64,
    end: u64,
    reason: &'a str,
}

fn jobs(generation: usize) -> Vec<Job<'static>> {
    let mut jobs = vec![
        Job {
            package: "producer:flavor",
            id: 1,
            attempt: 1,
            counter: 1,
            ready: 3,
            end: 5,
            reason: "new build",
        },
        Job {
            package: "control",
            id: 2,
            attempt: 1,
            counter: 1,
            ready: 3,
            end: 5,
            reason: "new build",
        },
        Job {
            package: "other",
            id: 3,
            attempt: 1,
            counter: 1,
            ready: 3,
            end: 5,
            reason: "new build",
        },
        Job {
            package: "unknown-producer",
            id: 8,
            attempt: 1,
            counter: 1,
            ready: 3,
            end: 5,
            reason: "new build",
        },
    ];
    if generation >= 1 {
        jobs.extend([
            Job {
                package: "producer:flavor",
                id: 4,
                attempt: 1,
                counter: 2,
                ready: 25,
                end: 30,
                reason: "rebuild",
            },
            Job {
                package: "control",
                id: 5,
                attempt: 1,
                counter: 2,
                ready: 25,
                end: 30,
                reason: "rebuild",
            },
            Job {
                package: "other",
                id: 7,
                attempt: 1,
                counter: 2,
                ready: 25,
                end: 30,
                reason: "source change",
            },
            Job {
                package: "unknown-producer",
                id: 9,
                attempt: 1,
                counter: 2,
                ready: 25,
                end: 30,
                reason: "rebuild",
            },
        ]);
        for (index, &package) in PACKAGES.iter().skip(3).enumerate() {
            if !package.starts_with("down-") {
                continue;
            }
            jobs.push(Job {
                package,
                id: 10 + index as u64,
                attempt: 1,
                counter: 1,
                ready: if package == "down-premature" { 29 } else { 35 },
                end: if package == "down-window" { 53 } else { 40 },
                reason: if package == "down-source" {
                    "source change"
                } else {
                    "meta change"
                },
            });
        }
    }
    if generation >= 2 {
        jobs.extend([
            Job {
                package: "producer:flavor",
                id: 6,
                attempt: 1,
                counter: 3,
                ready: 65,
                end: 70,
                reason: "rebuild",
            },
            Job {
                package: "down-single",
                id: 10,
                attempt: 2,
                counter: 1,
                ready: 75,
                end: 80,
                reason: "meta change",
            },
        ]);
    }
    jobs.sort_by_key(|job| (job.end, job.id));
    jobs
}

#[derive(Default)]
struct Fixture {
    generation: AtomicUsize,
    requests: Mutex<Vec<(Method, String)>>,
}

fn xml_timestamp(second: u64) -> String {
    // The identity API serializes UTC timestamps with fractional precision;
    // the OBS history projection uses whole seconds.
    let minute_second = 13 * 60 + 20 + second;
    format!(
        "2023-11-14T22:{:02}:{:02}.000123Z",
        minute_second / 60,
        minute_second % 60
    )
}

fn build_reason(generation: usize, package: &str) -> String {
    let (ready, explain, keys): (_, _, &[&str]) = match package {
        "down-single" if generation == 2 => (75, "meta change", &["lib-noise"]),
        "down-single" => (
            35,
            "meta change",
            &["lib-noise", "ubs-rebuild-sha256:lib-noise"],
        ),
        "down-multi" => (35, "meta change", &["lib-noise", "lib-other"]),
        "down-path" => (35, "meta change", &["lib-noise/transitive"]),
        "down-missing" => return "<reason />".into(),
        "down-stale" => (36, "meta change", &["lib-noise"]),
        "down-source" => (35, "source change", &["lib-noise"]),
        "down-exact" => (35, "meta change", &["lib-control"]),
        "down-no-id" | "down-window" => (35, "meta change", &["lib-noise"]),
        "down-premature" => (29, "meta change", &["lib-noise"]),
        "down-unrelated" => (35, "meta change", &["lib-other"]),
        "down-unknown" => (35, "meta change", &["lib-unknown"]),
        _ => return "<reason />".into(),
    };
    let changes: String = keys
        .iter()
        .map(|key| format!(r#"<packagechange change="md5sum" key="{key}" />"#))
        .collect();
    format!(
        "<reason><explain>{explain}</explain><time>{}</time>{changes}</reason>",
        EPOCH + ready
    )
}

async fn serve(State(state): State<Arc<Fixture>>, request: Request) -> Response {
    let path = request.uri().path();
    state
        .requests
        .lock()
        .expect("fixture request log mutex poisoned")
        .push((request.method().clone(), request.uri().to_string()));
    if request.method() != Method::GET {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let generation = state.generation.load(Ordering::Relaxed);
    let query = request.uri().query().unwrap_or_default();
    if path.ends_with("/job-history") {
        if request
            .headers()
            .get(header::COOKIE)
            .and_then(|value| value.to_str().ok())
            != Some(COOKIE)
            || request.headers().contains_key(header::AUTHORIZATION)
            || !query.contains("repository=standard")
            || !query.contains("arch=x86_64")
        {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        let items: Vec<_> = jobs(generation).into_iter().rev().filter(|job| job.package != "down-no-id").map(|job| json!({
            "target": {"project":PROJECT,"repository":REPO,"arch":ARCH}, "package":job.package,
            "job_id":job.id,"attempt":job.attempt,"bcnt":job.counter,"srcmd5":"src","versrel":"1-1",
            "started_at":xml_timestamp(job.ready + 1),"finished_at":xml_timestamp(job.end),
            "reason":job.reason,"code":"succeeded","worker":"fixture-worker"
        })).collect();
        return json!({"items":items,"next_cursor":null})
            .to_string()
            .into_response();
    }
    if request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        != Some("Bearer fixture-token")
        || request.headers().contains_key(header::COOKIE)
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let prefix = format!("/build/{PROJECT}/{REPO}/{ARCH}/");
    if path == format!("/build/{PROJECT}/_result") {
        if !query.contains("repository=standard") || !query.contains("arch=x86_64") {
            return StatusCode::BAD_REQUEST.into_response();
        }
        let statuses: String = PACKAGES
            .iter()
            .map(|package| format!(r#"<status package="{package}" code="succeeded"/>"#))
            .collect();
        return format!(r#"<resultlist><result project="{PROJECT}" repository="{REPO}" arch="{ARCH}">{statuses}</result></resultlist>"#).into_response();
    }
    let Some(path) = path.strip_prefix(&prefix) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if path == "_jobhistory" {
        let entries: String = jobs(generation).iter().map(|job| format!(
            r#"<jobhist package="{}" code="succeeded" readytime="{}" starttime="{}" endtime="{}" srcmd5="src" versrel="1-1" bcnt="{}" workerid="fixture-worker" reason="{}"/>"#,
            job.package, EPOCH + job.ready, EPOCH + job.ready + 1, EPOCH + job.end, job.counter, job.reason,
        )).collect();
        return format!("<jobhistlist>{entries}</jobhistlist>").into_response();
    }
    if let Some(package) = path.strip_suffix("/_reason") {
        return build_reason(generation, package).into_response();
    }
    if let Some((package, file)) = path.split_once('/') {
        return match (package, file) {
            ("producer:flavor", NOISE) | ("other", OTHER) | ("unknown-producer", UNKNOWN) => {
                generation.to_string().into_response()
            }
            ("control", CONTROL) => "0".into_response(),
            _ => StatusCode::NOT_FOUND.into_response(),
        };
    }
    let file = match path {
        "producer:flavor" => NOISE,
        "control" => CONTROL,
        "other" => OTHER,
        "unknown-producer" => UNKNOWN,
        _ => return "<binarylist />".into_response(),
    };
    format!(r#"<binarylist><binary filename="{file}" size="1" mtime="1700000000"/></binarylist>"#)
        .into_response()
}

async fn run(command: &mut Command) -> Result<()> {
    let output = command.output().await?;
    ensure!(
        output.status.success(),
        "CLI failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

fn read_json(path: &Path) -> Result<Value> {
    Ok(serde_json::from_reader(fs::File::open(path)?)?)
}

fn diagnostic_fixture(dir: &Path) -> Result<PathBuf> {
    let path = dir.join("diff-protocol-fixture");
    let profile = hex(&Sha256::digest(PROFILE));
    let original = "1".repeat(64);
    let other_original = "2".repeat(64);
    let shared = "a".repeat(64);
    let digests =
        |original| json!({"original":original,"container":shared,"metadata":shared,"tree":shared});
    let response = |class, reason, right| {
        json!({
            "schema":"ubs.package.diff/v1","format":"deb","profile":profile,"class":class,"reason":reason,
            "left":digests(&original),"right":digests(right)
        })
    };
    let noise = response("ContainerOnly", "gzip_mtime", &other_original);
    let control = response("Exact", "exact", &original);
    let changed = response("Changed", "identity_changed", &other_original);
    let unknown = json!({"schema":"ubs.package.diff/v1","format":null,"profile":null,
        "class":"Unknown","reason":"limit_bytes","left":null,"right":null});
    let noise_hex = hex(NOISE.as_bytes());
    let other_hex = hex(OTHER.as_bytes());
    let unknown_hex = hex(UNKNOWN.as_bytes());
    fs::write(
        &path,
        format!(
            "#!/bin/sh\ncase $(cat \"$2\") in\n *{noise_hex}*) printf '%s\\n' '{noise}' ;;\n *{other_hex}*) printf '%s\\n' '{changed}' ;;\n *{unknown_hex}*) printf '%s\\n' '{unknown}' ;;\n *) printf '%s\\n' '{control}' ;;\nesac\n"
        ),
    )?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
    Ok(path)
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        text.push(DIGITS[usize::from(byte >> 4)] as char);
        text.push(DIGITS[usize::from(byte & 15)] as char);
    }
    text
}

#[tokio::test]
async fn sample_is_get_only_and_report_deduplicates_observed_jobs() -> Result<()> {
    let fixture = Arc::new(Fixture::default());
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let app = Router::new().fallback(serve).with_state(fixture.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let work = tempfile::tempdir()?;
    let mut paths = Vec::new();
    for (generation, (start, end)) in [(10, 20), (50, 60), (90, 100)].into_iter().enumerate() {
        fixture.generation.store(generation, Ordering::Relaxed);
        let path = work.path().join(format!("snapshot{generation}"));
        run(Command::new(env!("CARGO_BIN_EXE_ubs-qa"))
            .args([
                "denoise",
                "sample",
                "--project",
                PROJECT,
                "--repository",
                REPO,
                "--arch",
                ARCH,
                "--format",
                "deb",
                "--profile",
                PROFILE,
                "--token-env",
                "FIXTURE_TOKEN",
                "--cookie-env",
                "FIXTURE_COOKIE",
                "--out",
            ])
            .arg(&path)
            .env("UBS_COMPAT_UBS_URL", &url)
            .env("FIXTURE_TOKEN", TOKEN)
            .env("FIXTURE_COOKIE", COOKIE))
        .await?;
        let index_path = path.join("snapshot.json");
        let mut index = read_json(&index_path)?;
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o077, 0);
        assert_eq!(
            fs::read(path.join("jobhistory.before.xml"))?,
            fs::read(path.join("jobhistory.xml"))?
        );
        assert_eq!(
            fs::read(path.join("result.xml"))?,
            fs::read(path.join("result.after.xml"))?
        );
        assert_eq!(index["history"][0]["job_id"], 1);
        assert_eq!(index["history"][0]["attempt"], 1);
        let metadata = index.to_string();
        assert!(!metadata.contains(TOKEN));
        assert!(!metadata.contains(COOKIE));
        assert!(index["started_at"].as_u64() <= index["ended_at"].as_u64());
        // Move capture windows to the fixture's historical clock, leaving wire evidence intact.
        index["started_at"] = json!(EPOCH + start);
        index["ended_at"] = json!(EPOCH + end);
        fs::write(&index_path, serde_json::to_vec(&index)?)?;
        paths.push(path);
    }
    let request_count = {
        let requests = fixture.requests.lock().unwrap();
        assert!(requests.iter().all(|(method, _)| *method == Method::GET));
        assert!(
            requests
                .iter()
                .any(|(_, url)| url.contains(&format!("producer:flavor/{NOISE}")))
        );
        assert_eq!(
            requests
                .iter()
                .filter(|(_, url)| url.contains("/_result?"))
                .count(),
            6
        );
        assert_eq!(
            requests
                .iter()
                .filter(|(_, url)| url.contains("/_jobhistory?"))
                .count(),
            6
        );
        requests.len()
    };
    let out = work.path().join("report");
    let before = fs::read(paths[2].join("snapshot.json"))?;
    let diagnostic = diagnostic_fixture(work.path())?;
    run(Command::new(env!("CARGO_BIN_EXE_ubs-qa"))
        .args(["denoise", "report", "--diff-bin"])
        .arg(&diagnostic)
        .arg("--out")
        .arg(&out)
        .args(paths.iter().rev()))
    .await?;
    let inside = paths[0].join("new").join("nested");
    let rejected = Command::new(env!("CARGO_BIN_EXE_ubs-qa"))
        .args(["denoise", "report", "--diff-bin"])
        .arg(&diagnostic)
        .arg("--out")
        .arg(&inside)
        .args(&paths)
        .output()
        .await?;
    assert!(!rejected.status.success());
    assert!(!paths[0].join("new").exists());
    assert_eq!(fixture.requests.lock().unwrap().len(), request_count);
    assert_eq!(fs::read(paths[2].join("snapshot.json"))?, before);
    server.abort();

    let report = read_json(&out.join("report.json"))?;
    assert_eq!(
        report["downstream"]["unique_jobs"],
        json!({"attributed":4,"co_triggered":2,"insufficient_evidence":4})
    );
    let observed = report["downstream"]["jobs"]
        .as_array()
        .context("missing downstream jobs")?;
    let job = |id| {
        observed
            .iter()
            .find(|row| row["job_id"] == json!(id))
            .unwrap()
    };
    assert_eq!(job(10)["attempts"], json!([1, 2]));
    assert_eq!(job(10)["observations"].as_array().unwrap().len(), 2);
    assert_eq!(job(11)["attribution"], "co_triggered");
    assert_eq!(job(12)["attribution"], "co_triggered");
    assert_eq!(job(13)["observations"][0]["issue"], "reason_missing");
    assert_eq!(
        job(14)["observations"][0]["issue"],
        "reason_not_bound_to_job"
    );
    assert!(observed.iter().all(|row| row["job_id"] != json!(15)));
    assert_eq!(
        job(16)["observations"][0]["producers"]["control"]["kind"],
        "exact_control"
    );
    assert_eq!(
        job(18)["observations"][0]["issue"],
        "job_window_not_covered"
    );
    assert_eq!(
        job(19)["observations"][0]["issue"],
        "producer_not_settled_before_downstream_ready"
    );
    assert_eq!(
        job(20)["observations"][0]["producers"]["other"]["kind"],
        "changed"
    );
    assert_eq!(
        job(22)["observations"][0]["producers"]["unknown-producer"]["kind"],
        "unknown_diagnostic"
    );
    let unknown = report["downstream"]["unidentified_observations"]
        .as_array()
        .unwrap();
    assert_eq!(unknown.len(), 1);
    assert_eq!(unknown[0]["issue"], "job_id_unavailable");
    assert!(unknown[0]["attempt"].is_null());
    assert_eq!(
        report["groups"],
        json!([
            {"format":"deb","class":"Changed","reason":"identity_changed","samples":1,
                "downstream_jobs":{"attributed":1,"co_triggered":1,"insufficient_evidence":2}},
            {"format":"deb","class":"ContainerOnly","reason":"gzip_mtime","samples":2,
                "downstream_jobs":{"attributed":1,"co_triggered":2,"insufficient_evidence":4}},
            {"format":"deb","class":"Exact","reason":"exact","samples":1,
                "downstream_jobs":{"attributed":1,"co_triggered":0,"insufficient_evidence":2}},
            {"format":"deb","class":"Unknown","reason":"limit_bytes","samples":1,
                "downstream_jobs":{"attributed":1,"co_triggered":0,"insufficient_evidence":2}}
        ])
    );
    let samples = report["samples"].as_array().unwrap();
    assert!(samples.iter().any(|sample| sample["source_change"] == true
        && sample["scheduling_reason"] == "source change"
        && sample["diagnosis"]["class"] == "Changed"));
    assert!(fs::read_to_string(out.join("report.md"))?.contains("gives no estimate"));
    Ok(())
}
