#[path = "difftest/common.rs"]
mod common;

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use common::{
    Case, Difference, Operation, PoolInput, Repository, RepositoryData, Results, all_data, compare,
    evaluate_all, oracle_command, registry,
};
use serde_json::{Value, json};

const CASES: &str = include_str!("../difftest/golden-cases.json");
const GOLDEN: &str = include_str!("../difftest/golden.json");

#[test]
fn golden_bssolv() {
    let oracle: Results = serde_json::from_str(GOLDEN).expect("parsing expected goldens");
    let actual = evaluate_all(CASES, Path::new(env!("CARGO_MANIFEST_DIR")));
    let exceptions: Vec<_> = registry()
        .into_iter()
        .filter(|entry| oracle.contains_key(&entry.case))
        .collect();
    let (_, failures) = compare(&oracle, &actual, &exceptions);
    assert!(failures.is_empty(), "golden differences: {failures:#?}");
}

#[test]
fn exception_does_not_hide_another_change_in_the_same_case() {
    let oracle = Results::from([("case".to_owned(), json!({"errors": ["old"]}))]);
    let rust = Results::from([("case".to_owned(), json!({"errors": ["new", "extra"]}))]);
    let exception = Difference {
        case: "case".into(),
        oracle: r#"{"errors":["old"]}"#.into(),
        rust: r#"{"errors":["new"]}"#.into(),
        reason: "different diagnostic for this condition".into(),
    };
    let (registered, failures) = compare(&oracle, &rust, &[exception]);
    assert!(registered.is_empty(), "must not waive the added diagnostic");
    assert!(
        failures.iter().any(|diff| diff["rust"] == rust["case"]),
        "unregistered diagnostic must appear in the report"
    );
}

fn cross_read(input: &[Value], directory: &Path, oracle: &mut Results, rust: &mut Results) {
    let mut perl_cases = Vec::new();
    let mut comparisons = Vec::new();
    for raw in input
        .iter()
        .filter(|case| case.get("oracle_write").is_some())
    {
        let case: Case = serde_json::from_value(raw.clone()).expect("reading cross-read case");
        let name = case.name;
        let Operation::Pkg2data {
            pool,
            oracle_write: Some(written),
        } = case.operation
        else {
            panic!("case {name} requests a write outside pkg2data");
        };
        let [repo] = pool.repositories.as_slice() else {
            panic!("case {name} needs exactly one repository");
        };
        let repo_name = repo.name.clone();
        let dist = pool.dist;
        let (pool, repos, _) = pool.load(directory);
        let mut bytes = Vec::new();
        pool.write_solv(repos[0], &mut bytes)
            .expect("writing Rust .solv file");
        let rust_file = written.with_extension("rust.solv");
        fs::write(directory.join(&rust_file), bytes).expect("saving Rust .solv file");

        let perl_reads_rust = format!("{name}/perl-reads-rust");
        let rust_reads_perl = format!("{name}/rust-reads-perl");
        let perl_reads_perl = format!("{name}/perl-reads-perl");
        let mut perl_case = raw.clone();
        let obj = perl_case
            .as_object_mut()
            .expect("cross-read case is an object");
        obj.remove("oracle_write");
        obj.insert("name".into(), json!(perl_reads_rust));
        perl_case["pool"]["repositories"][0]["solv"] = json!(rust_file);
        perl_cases.push(perl_case.clone());
        perl_case["name"] = json!(perl_reads_perl);
        perl_case["pool"]["repositories"][0]["solv"] = json!(written);
        perl_cases.push(perl_case);
        let perl_input = PoolInput {
            dist,
            unordered: false,
            repositories: vec![Repository {
                name: repo_name,
                data: RepositoryData::Solv { solv: written },
            }],
        };
        let (pool, repos, _) = perl_input.load(directory);
        rust.insert(rust_reads_perl.clone(), all_data(&pool, &repos));
        comparisons.push((perl_reads_perl, perl_reads_rust, rust_reads_perl));
    }
    let mut results = oracle_command(directory, &perl_cases);
    for (perl_reads_perl, perl_reads_rust, rust_reads_perl) in comparisons {
        // The writer remaps IDs. Compare both post-write reads to Perl's
        // own write/read, not its pre-write view.
        let baseline = results
            .remove(&perl_reads_perl)
            .expect("Perl write/read baseline");
        oracle.insert(perl_reads_rust.clone(), baseline.clone());
        oracle.insert(rust_reads_perl, baseline);
        rust.insert(
            perl_reads_rust.clone(),
            results
                .remove(&perl_reads_rust)
                .expect("Perl read of Rust output"),
        );
    }
}

#[test]
#[ignore = "requires the pinned BSSolv image and verified sample corpus (difftest/nightly.sh)"]
fn nightly_bssolv() {
    let directory = PathBuf::from(env::var_os("UBS_SOLV_WORKDIR").expect("set by nightly.sh"));
    let corpus: Vec<Value> = serde_json::from_slice(
        &fs::read(directory.join("corpus-cases.json")).expect("reading prepared corpus cases"),
    )
    .expect("parsing prepared corpus cases");
    let mut input: Vec<Value> = serde_json::from_str(CASES).expect("parsing golden cases");
    input.extend(corpus);
    let mut oracle = oracle_command(&directory, &input);
    let mut rust = evaluate_all(
        &serde_json::to_string(&input).expect("serializing case input"),
        &directory,
    );
    cross_read(&input, &directory, &mut oracle, &mut rust);

    let golden: Results = serde_json::from_str(GOLDEN).expect("parsing expected golden results");
    let oracle_golden: Results = golden
        .keys()
        .filter_map(|key| oracle.get(key).map(|result| (key.clone(), result.clone())))
        .collect();
    let (_, drift) = compare(&golden, &oracle_golden, &[]);
    let (registered, failures) = compare(&oracle, &rust, &registry());
    let report = json!({
        "compared_cases": oracle.len(),
        "oracle_golden_drift": drift,
        "registered": registered,
        "unregistered": failures,
    });
    common::write_report(&directory, &report);
    assert!(
        failures.is_empty() && drift.is_empty(),
        "nightly differences; see {}",
        directory.join("report.json").display()
    );
}
