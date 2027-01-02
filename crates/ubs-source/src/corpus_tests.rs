use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::Deserialize;
use ubs_model::service::{ServiceParameterError, ServicePlanError, ServiceProgram};
use ubs_model::xml::link::LinkPatch;
use ubs_model::xml::{Services, ServicesError};

use crate::link::{changes, merge_file, spec, topadd};

#[derive(Deserialize)]
struct Sample {
    id: String,
    sha256: BTreeMap<String, serde::de::IgnoredAny>,
}

pub(crate) fn files(matches: impl Fn(&str) -> bool) -> Vec<(String, String, Vec<u8>)> {
    let root = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/source-corpus"
    ));
    let mut files = Vec::new();
    for distro in ["opensuse", "openeuler"] {
        let root = root.join(distro);
        let samples: Vec<Sample> =
            serde_json::from_slice(&fs::read(root.join("index.json")).unwrap()).unwrap();
        for sample in samples {
            for path in sample.sha256.into_keys() {
                let Some(name) = path
                    .strip_prefix("files/")
                    .or_else(|| path.strip_prefix("metadata/"))
                else {
                    continue;
                };
                if matches(name)
                    && (path.starts_with("files/")
                        || !root.join(&sample.id).join("files").join(name).exists())
                {
                    let label = format!("{distro}/{}/{}", sample.id, path);
                    let bytes = fs::read(root.join(&sample.id).join(&path))
                        .unwrap_or_else(|error| panic!("{label}: {error}"));
                    files.push((label, name.to_owned(), bytes));
                }
            }
        }
    }
    files
}

#[test]
fn corpus_tests_link_operations_preserve_order() {
    let mut coverage = BTreeSet::new();
    for (path, _, bytes) in files(|name| name == "_link") {
        let link = spec::parse(&bytes).unwrap_or_else(|error| panic!("{path}: {error}"));
        let mut reader = Reader::from_reader(bytes.as_slice());
        let mut expected = Vec::new();
        loop {
            match reader.read_event().unwrap() {
                Event::Start(tag) | Event::Empty(tag) => match tag.name().into_inner() {
                    "branch" => expected.push("branch"),
                    "add" => expected.push("add"),
                    "apply" => expected.push("apply"),
                    "topadd" => expected.push("topadd"),
                    "delete" => expected.push("delete"),
                    _ => {}
                },
                Event::Eof => break,
                _ => {}
            }
        }
        let actual: Vec<_> = spec::operations(&link)
            .map(|op| match op {
                LinkPatch::Branch => "branch",
                LinkPatch::Add(_) => "add",
                LinkPatch::Apply(_) => "apply",
                LinkPatch::TopAdd(_) => "topadd",
                LinkPatch::Delete(_) => "delete",
                _ => panic!("{path}: unknown operation"),
            })
            .collect();
        assert_eq!(actual, expected, "{path}");
        coverage.extend(actual);
    }
    assert!(
        ["apply", "branch", "delete", "topadd"]
            .into_iter()
            .all(|op| coverage.contains(op)),
        "missing upstream link operations: {coverage:?}"
    );
}

#[test]
fn corpus_tests_service_plan_preserves_declaration_order() {
    #[derive(Deserialize)]
    struct Definition {
        #[serde(rename = "service")]
        steps: Vec<Declaration>,
    }

    #[derive(Deserialize)]
    struct Declaration {
        #[serde(rename = "@name")]
        name: String,
        #[serde(rename = "@mode")]
        mode: Option<String>,
        #[serde(default, rename = "param")]
        params: Vec<Parameter>,
    }

    #[derive(Deserialize)]
    struct Parameter {
        #[serde(rename = "@name")]
        name: String,
        #[serde(rename = "$text")]
        value: String,
    }

    let fixtures = files(|name| name == "_service");
    assert!(!fixtures.is_empty(), "no upstream service definitions");
    let mut supported = 0;
    for (path, _, bytes) in fixtures {
        let expected: Definition = quick_xml::de::from_reader(bytes.as_slice()).unwrap();
        match Services::parse(&bytes) {
            Ok(services) => {
                supported += 1;
                assert!(
                    services
                        .plan()
                        .steps()
                        .iter()
                        .map(|step| step.name.as_str())
                        .eq(expected.steps.iter().map(|step| step.name.as_str())),
                    "{path}: service plan changed names or order"
                );
            }
            Err(ServicesError::Plan(ServicePlanError::Step {
                position,
                service,
                source: ServiceParameterError::UnsupportedProgram,
            })) => {
                // OBS supports additional programs outside the UBS executable allowlist.
                let authored = &expected.steps[position - 1];
                assert_eq!(service.as_str(), authored.name, "{path}");
                assert!(authored.name.parse::<ServiceProgram>().is_err(), "{path}");
                assert!(
                    !matches!(
                        authored.mode.as_deref(),
                        Some("manual" | "disabled" | "localonly")
                    ),
                    "{path}: an opaque, non-server mode must not require an installed program"
                );
            }
            Err(ServicesError::Plan(ServicePlanError::Step {
                position,
                service,
                source:
                    ServiceParameterError::InvalidValue {
                        name: "files",
                        position: parameter,
                    },
            })) => {
                // Unlike OBS, UBS accepts literal archive member paths only.
                let authored = &expected.steps[position - 1];
                let argument = &authored.params[parameter - 1];
                assert_eq!(service.as_str(), "extract_file", "{path}");
                assert_eq!(authored.name, "extract_file", "{path}");
                assert_eq!(argument.name, "files", "{path}");
                assert!(
                    argument.value.contains('*'),
                    "{path}: expected an archive glob"
                );
            }
            Err(error) => panic!("{path}: {error}"),
        }
    }
    assert!(
        supported > 0,
        "no upstream service definitions accepted by UBS"
    );
}

#[test]
fn corpus_tests_obscpio_conflicts_are_opaque() {
    let fixtures = files(|name| name.ends_with(".obscpio"));
    assert!(
        fixtures.len() >= 3,
        "expected at least three upstream obscpio archives"
    );
    for (path, name, base) in fixtures {
        assert!(!base.is_empty(), "{path}: empty archive");
        let mut mine = base.clone();
        let mut theirs = base.clone();
        mine[0] ^= 1;
        theirs[0] ^= 2;
        assert_eq!(
            merge_file(&name, &base, &mine, &theirs),
            Err(format!("conflict in file {name}")),
            "{path}"
        );
    }
}

#[test]
fn corpus_tests_link_transformations_preserve_non_utf8_bytes() {
    let mut checked = 0;
    for (path, name, bytes) in files(|name| name.ends_with(".changes") || name.ends_with(".spec")) {
        if str::from_utf8(&bytes).is_ok() {
            continue;
        }
        checked += 1;
        if name.ends_with(".changes") {
            let merged =
                changes::merge(&[], &bytes, &[]).unwrap_or_else(|error| panic!("{path}: {error}"));
            for line in bytes
                .split(|&byte| byte == b'\n')
                .filter(|line| str::from_utf8(line).is_err())
            {
                assert!(
                    merged
                        .split(|&byte| byte == b'\n')
                        .any(|actual| actual == line),
                    "{path}: merge lost a non-UTF-8 line"
                );
            }
        } else {
            const HEADER: &str = "# OBS link preamble";
            let updated =
                topadd(bytes.clone(), HEADER).unwrap_or_else(|error| panic!("{path}: {error}"));
            let original = updated
                .strip_prefix(HEADER.as_bytes())
                .and_then(|rest| rest.strip_prefix(b"\n"))
                .expect("preamble added");
            let trailing_lf: &[u8] = if bytes.ends_with(b"\n") { b"" } else { b"\n" };
            assert_eq!(
                original.strip_prefix(bytes.as_slice()),
                Some(trailing_lf),
                "{path}: topadd changed the original spec"
            );
        }
    }
    assert!(checked >= 2, "expected two upstream non-UTF-8 text samples");
}
