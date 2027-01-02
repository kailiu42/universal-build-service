use std::collections::BTreeSet;
use std::io;
use std::process::ExitCode;

use serde_json::{Value, json};

use super::{Case, RunnerError, run};

#[test]
fn corpus_covers_every_kind_with_unique_case_names() -> Result<(), serde_json::Error> {
    let golden = include_str!("../../../../testdata/solver/golden-cases.json");
    let real = include_str!("../../../../testdata/solver/real/real-cases.json");
    let mut cases: Vec<Case> = serde_json::from_str(golden)?;
    cases.extend(serde_json::from_str::<Vec<Case>>(real)?);

    // The individual graph files are single case objects, not runner batches.
    for graph in [
        include_str!("../../../../testdata/solver/real/arch.graph-case.json"),
        include_str!("../../../../testdata/solver/real/debian.graph-case.json"),
        include_str!("../../../../testdata/solver/real/openeuler.graph-case.json"),
        include_str!("../../../../testdata/solver/real/opensuse.graph-case.json"),
    ] {
        cases.push(serde_json::from_str(graph)?);
    }

    let mut names = BTreeSet::new();
    let mut kinds = BTreeSet::new();
    for case in &cases {
        let (name, kind) = case.identity();
        assert!(names.insert(name), "duplicate case name: {name}");
        kinds.insert(kind);
    }
    assert_eq!(
        kinds,
        BTreeSet::from([
            "add_meta",
            "build_graph",
            "depth_of_difference",
            "expand",
            "gen_meta",
            "providers",
            "record",
            "scheduling_maps",
            "sort",
        ])
    );
    Ok(())
}

#[test]
fn empty_batch_succeeds_without_diagnostics() -> Result<(), Box<dyn std::error::Error>> {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    assert_eq!(
        run(
            ["--workdir", "/unused/fixtures"]
                .into_iter()
                .map(Into::into),
            &b"[]"[..],
            &mut stdout,
            &mut stderr,
        )?,
        ExitCode::SUCCESS
    );
    assert_eq!(serde_json::from_slice::<Value>(&stdout)?, json!({}));
    assert!(stderr.is_empty());
    Ok(())
}

#[test]
fn summarizes_unsupported_cases_by_kind() -> Result<(), Box<dyn std::error::Error>> {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let input = br#"[
        {"name":"snapshot","kind":"record","pool":{"repositories":[{"name":"repo","solv":"a.solv"}]}},
        {"name":"sort","kind":"sort","packages":[],"dependencies":{}},
        {"name":"inline","kind":"record","pool":{"repositories":[{"name":"repo","packages":[]}]}}
    ]"#;
    assert_eq!(
        run(std::iter::empty(), &input[..], &mut stdout, &mut stderr)?,
        ExitCode::from(2)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&stdout)?,
        json!({
            "snapshot": {"unsupported": "record"},
            "sort": {"unsupported": "sort"},
            "inline": {"unsupported": "record"}
        })
    );
    assert_eq!(
        String::from_utf8(stderr)?,
        "unsupported cases (3 total):\n  record: 2\n  sort: 1\n"
    );
    Ok(())
}

#[test]
fn invalid_cases_cannot_produce_partial_results() {
    let valid = r#"{"name":"order","kind":"sort","packages":[],"dependencies":{}}"#;
    for invalid in [
        r#"{"name":"unknown","kind":"other"}"#,
        r#"{"name":"unknown-field","kind":"sort","packages":[],"dependencies":{},"extra":true}"#,
        r#"{"name":"unknown-mode","kind":"sort","packages":[],"dependencies":{},"mode":"none"}"#,
        r#"{"name":"typo","kind":"expand","pool":{"repositories":[]},"requests":[],"config":{"dorecommmends":true}}"#,
        r#"{"name":"ambiguous-repo","kind":"record","pool":{"repositories":[{"name":"r","solv":"r.solv","packages":[]}]}}"#,
        r#"{"name":"absolute-snapshot","kind":"record","pool":{"repositories":[{"name":"r","solv":"/r.solv"}]}}"#,
        r#"{"name":"unknown-package-field","kind":"record","pool":{"repositories":[{"name":"r","packages":[{"name":"p","arch":"all","version":"1","unk":1}]}]}}"#,
        r#"{"name":"missing-queries","kind":"providers","pool":{"repositories":[]}}"#,
        r#"{"name":"empty-text-array","kind":"depth_of_difference","left":[],"right":[]}"#,
    ] {
        let mut stdout = Vec::new();
        let input = format!("[{valid},{invalid}]");
        let result = run(
            std::iter::empty(),
            input.as_bytes(),
            &mut stdout,
            io::sink(),
        );
        assert!(matches!(result, Err(RunnerError::Input(_))), "{invalid}");
        assert!(stdout.is_empty());
    }
}

#[test]
fn duplicate_names_across_kinds_are_rejected() {
    let mut stdout = Vec::new();
    let input = br#"[
        {"name":"duplicate","kind":"record","pool":{"repositories":[]}},
        {"name":"duplicate","kind":"sort","packages":[],"dependencies":{}}
    ]"#;
    let result = run(std::iter::empty(), &input[..], &mut stdout, io::sink());
    assert!(matches!(result, Err(RunnerError::DuplicateName(name)) if name == "duplicate"));
    assert!(stdout.is_empty());
}

#[test]
fn invalid_arguments_are_rejected_before_processing_cases() {
    for args in [
        &["--workdir"][..],
        &["--workdir", ""],
        &["--workdir", "path", "--workdir", "other"],
        &["--unknown"],
    ] {
        let mut stdout = Vec::new();
        let result = run(
            args.iter().copied().map(Into::into),
            &b"[]"[..],
            &mut stdout,
            io::sink(),
        );
        assert!(matches!(result, Err(RunnerError::Usage)));
        assert!(stdout.is_empty());
    }
}
