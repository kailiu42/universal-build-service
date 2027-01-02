#[path = "difftest/common.rs"]
mod common;

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use common::{Results, compare, evaluate_all, oracle_command, registry, write_report};
use serde_json::{Value, json};

const DISTROS: [&str; 5] = ["opensuse", "openeuler", "debian", "arch", "alpine"];

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> T {
    let file =
        fs::File::open(path).unwrap_or_else(|err| panic!("opening {}: {err}", path.display()));
    serde_json::from_reader(std::io::BufReader::new(file))
        .unwrap_or_else(|err| panic!("reading {}: {err}", path.display()))
}

fn trimmed_absence_drift(recorded: &Results, full: &Results) -> Vec<Value> {
    let mut differences = Vec::new();
    for (case, trimmed) in recorded {
        // Alpine v3.22's live indexes roll independently of the PR snapshot.
        if case.starts_with("alpine/") {
            continue;
        }
        let Some(actual) = full.get(case) else {
            differences.push(json!({ "case": case, "reason": "missing full-index comparison" }));
            continue;
        };
        let trimmed = trimmed.as_array().expect("array of curated answers");
        let actual = actual.as_array().expect("array of full-index answers");
        assert_eq!(trimmed.len(), actual.len(), "{case}: answer count");
        for (index, (expected, answer)) in trimmed.iter().zip(actual).enumerate() {
            let has_provider = expected.as_array().is_some_and(Vec::is_empty)
                && !answer.as_array().is_some_and(Vec::is_empty);
            let missing_became_available = expected["errors"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|item| {
                    item.as_str()
                        .is_some_and(|err| err.starts_with("nothing provides "))
                })
                .any(|item| {
                    !answer["errors"]
                        .as_array()
                        .is_some_and(|errors| errors.contains(item))
                });
            if has_provider || missing_became_available {
                differences.push(json!({
                    "case": case, "request": index, "trimmed": expected, "full": answer
                }));
            }
        }
    }
    differences
}

#[test]
#[ignore = "real corpus; run by the solver-corpus job"]
fn real_bssolv() {
    let curated = Path::new(env!("CARGO_MANIFEST_DIR")).join("difftest/real");
    let live = env::var_os("UBS_SOLV_LIVE_CORPUS").map(PathBuf::from);
    let full = env::var_os("UBS_SOLV_FULL_CORPUS").is_some();
    assert!(
        !full || live.is_some(),
        "full mode requires the live oracle"
    );
    let directory = live.as_deref().unwrap_or(&curated);
    let mut cases: Vec<Value> = read_json(&directory.join(if full {
        "full-cases.json"
    } else {
        "real-cases.json"
    }));
    if !full {
        assert!(cases.len() >= 24, "expected at least 24 curated cases");
    }
    let mut counts = serde_json::Map::new();
    for distro in DISTROS {
        let prefix = format!("{distro}/");
        let n = cases
            .iter()
            .filter(|case| {
                case["name"]
                    .as_str()
                    .is_some_and(|name| name.starts_with(&prefix))
            })
            .count();
        assert!(n > 0, "{distro}: no differential cases");
        counts.insert(distro.to_owned(), json!(n));
    }
    assert_eq!(
        counts
            .values()
            .map(|n| n.as_u64().expect("case count"))
            .sum::<u64>(),
        cases.len() as u64,
        "unrecognized distro in differential corpus",
    );
    let recorded: Results = read_json(&curated.join("real-golden.json"));
    let (oracle, golden_drift, trim_drift) = if live.is_some() {
        let oracle = oracle_command(directory, &cases);
        let (golden_drift, trim_drift) = if full {
            (Vec::new(), trimmed_absence_drift(&recorded, &oracle))
        } else {
            (compare(&recorded, &oracle, &[]).1, Vec::new())
        };
        (oracle, golden_drift, trim_drift)
    } else {
        for case in &mut cases {
            for repo in case["pool"]["repositories"]
                .as_array_mut()
                .expect("snapshot repositories")
            {
                let solv = repo["solv"].as_str().expect("snapshot name");
                repo["solv"] = json!(format!("{solv}.b64"));
            }
        }
        (recorded, Vec::new(), Vec::new())
    };
    let actual = evaluate_all(
        &serde_json::to_string(&cases).expect("serializing cases"),
        directory,
    );
    let exceptions: Vec<_> = registry()
        .into_iter()
        .filter(|entry| oracle.contains_key(&entry.case))
        .collect();
    let (registered, failures) = compare(&oracle, &actual, &exceptions);
    if live.is_some() {
        write_report(
            directory,
            &json!({
                "compared_cases": oracle.len(),
                "distros": counts,
                "oracle_golden_drift": golden_drift,
                "trimmed_absence_drift": trim_drift,
                "registered": registered,
                "unregistered": failures,
            }),
        );
    }
    assert!(
        failures.is_empty() && golden_drift.is_empty() && trim_drift.is_empty(),
        "BSSolv differences ({}):\n{failures:#?}\nOracle drift:\n{golden_drift:#?}\nTrimming drift:\n{trim_drift:#?}",
        directory.display()
    );
    println!("Compared {} BSSolv cases: {counts:?}", oracle.len());
}
