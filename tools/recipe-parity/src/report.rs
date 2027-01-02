// SPDX-License-Identifier: Apache-2.0

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::{Value, json};

use crate::judge::{self, Comparison, Registration, Verdict};
use crate::map;
use crate::registry::{Field, Registry};
use crate::run::{CaseResult, Measurement, Outcome, Run};

#[derive(Default, Serialize)]
struct Counts {
    cases: usize,
    recipe_cases: usize,
    fixed: usize,
    registered: usize,
    regressions: usize,
    legacy_unregistered: usize,
    legacy_gate_failures: usize,
    timeouts: usize,
    errors: usize,
    corpus_limits: u64,
    synthetic_limits: u64,
    fixture_drifts: usize,
    missing_outputs: usize,
}

#[derive(Serialize)]
struct Difference<'a> {
    case: &'a str,
    pointer: String,
    left: Option<Value>,
    right: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    verdict: Option<Verdict>,
    #[serde(skip_serializing_if = "Option::is_none")]
    registration: Option<Registration<'a>>,
}

#[derive(Serialize)]
struct Incident<'a> {
    case: &'a str,
    column: &'static str,
    problem: String,
}

#[derive(Serialize)]
struct Peak<'a> {
    case: &'a str,
    value: u64,
    ceiling: Option<u64>,
    headroom: Option<f64>,
}

#[derive(Default, Serialize)]
struct Timing {
    samples: usize,
    p50_ns: u64,
    p99_ns: u64,
    total_ns: u128,
}

fn timing(samples: &mut [u64]) -> Timing {
    samples.sort_unstable();
    let percentile = |rank: usize| {
        samples
            .get((rank * samples.len()).div_ceil(100).saturating_sub(1))
            .copied()
            .unwrap_or(0)
    };
    Timing {
        samples: samples.len(),
        p50_ns: percentile(50),
        p99_ns: percentile(99),
        total_ns: samples.iter().map(|&ns| u128::from(ns)).sum(),
    }
}

#[derive(Serialize)]
struct TimingRatios {
    paired_samples: usize,
    p50: Option<f64>,
    p99: Option<f64>,
    total: Option<f64>,
}

fn ratios(legacy: &Timing, recipe: &Timing) -> Option<TimingRatios> {
    let ratio = |new, old| (old != 0).then(|| new as f64 / old as f64);
    (legacy.samples != 0).then(|| TimingRatios {
        paired_samples: legacy.samples,
        p50: ratio(u128::from(recipe.p50_ns), u128::from(legacy.p50_ns)),
        p99: ratio(u128::from(recipe.p99_ns), u128::from(legacy.p99_ns)),
        total: ratio(recipe.total_ns, legacy.total_ns),
    })
}

#[derive(Default, Serialize)]
struct Report<'a> {
    family: &'a str,
    revision: &'a str,
    counts: Counts,
    passed: bool,
    incidents: Vec<Incident<'a>>,
    legacy_vs_obs: Vec<Difference<'a>>,
    recipe_vs_obs: Vec<Difference<'a>>,
    recipe_vs_legacy: Vec<Difference<'a>>,
    #[serde(skip)]
    budget_peaks: BTreeMap<(&'static str, &'a str, String), Peak<'a>>,
    spec_timing: BTreeMap<&'static str, Timing>,
    recipe_to_legacy: Option<TimingRatios>,
}

fn budget(kind: &str, metric: &str) -> Option<u64> {
    match (kind, metric) {
        (_, "input_bytes") => Some(4 << 20),
        ("spec", "diagnostics") => Some(4096),
        ("spec", "diagnostic_bytes") => Some(1 << 20),
        ("rich", "max_depth") => Some(128),
        ("apkbuild" | "recipe", "max_depth") => Some(64),
        // Implementation-specific work meters do not have RFC ceilings.
        _ => None,
    }
}

fn outcome(outcome: &Outcome) -> Option<Cow<'_, Value>> {
    match outcome {
        Outcome::Skipped | Outcome::Timeout => None,
        Outcome::Success { result, .. } => Some(Cow::Borrowed(result)),
        Outcome::Error { message, .. } => Some(Cow::Owned(json!({"error": message}))),
    }
}

fn measurement(outcome: &Outcome) -> Option<&Measurement> {
    match outcome {
        Outcome::Success { measurement, .. } | Outcome::Error { measurement, .. } => {
            Some(measurement)
        }
        Outcome::Skipped | Outcome::Timeout => None,
    }
}

fn limits(value: &Value) -> u64 {
    match value {
        Value::Object(o) => {
            if o.get("error")
                .and_then(Value::as_str)
                .is_some_and(|e| e == "ResourceLimit" || e.ends_with("resource limit exceeded"))
            {
                1
            } else {
                o.values().map(limits).sum()
            }
        }
        Value::Array(a) if a.first().is_some_and(|v| v.is_object() || v.is_array()) => {
            a.iter().map(limits).sum()
        }
        _ => 0,
    }
}

fn mode(family: &str, kind: &str) -> Comparison {
    if kind == "spec" {
        Comparison::Spec
    } else if family == "gen" {
        Comparison::Generated
    } else {
        Comparison::Fixed
    }
}

fn mapped_recipe(case: &CaseResult, config: Option<&Value>) -> Result<Option<Value>> {
    let result = match &case.recipe {
        Outcome::Success { result, .. } => {
            Some(map::canonical(&case.kind, result, config, &case.profiles)?)
        }
        Outcome::Error { measurement, .. } if measurement.resource_limits != 0 => {
            let kind = if case.kind == "spec" {
                "spec"
            } else {
                "recipe"
            };
            Some(json!({"error": format!("{kind} parsing resource limit exceeded")}))
        }
        other => outcome(other).map(Cow::into_owned),
    };
    Ok(result)
}

impl<'a> Report<'a> {
    fn incident(&mut self, case: &'a CaseResult, column: &'static str, problem: impl Into<String>) {
        self.incidents.push(Incident {
            case: &case.id,
            column,
            problem: problem.into(),
        });
    }

    fn observe(
        &mut self,
        case: &'a CaseResult,
        column: &'static str,
        outcome: &Outcome,
        canonical: Option<&Value>,
    ) {
        let synthetic = case.limit || self.family == "gen";
        let measurement = measurement(outcome);
        let observed_limits = canonical
            .map_or(0, limits)
            .max(measurement.map_or(0, |m| m.resource_limits));
        match outcome {
            Outcome::Timeout => {
                self.counts.timeouts += 1;
                self.incident(case, column, "timeout");
            }
            Outcome::Error { message, .. } if observed_limits == 0 => {
                self.counts.errors += 1;
                self.incident(case, column, message);
            }
            _ => {}
        }
        if observed_limits != 0 {
            self.incident(case, column, format!("{observed_limits} resource limit(s)"));
        }
        if synthetic {
            self.counts.synthetic_limits += observed_limits;
            return;
        }
        self.counts.corpus_limits += observed_limits;
        let Some(measurement) = measurement else {
            return;
        };
        for (metric, &value) in &measurement.usage {
            let key = (column, case.kind.as_str(), metric.clone());
            let ceiling = budget(&case.kind, metric);
            let make_peak = || Peak {
                case: &case.id,
                value,
                ceiling,
                headroom: ceiling
                    .filter(|_| value != 0)
                    .map(|limit| limit as f64 / value as f64),
            };
            self.budget_peaks
                .entry(key)
                .and_modify(|peak| {
                    if value > peak.value || (value == peak.value && case.id.as_str() < peak.case) {
                        *peak = make_peak();
                    }
                })
                .or_insert_with(make_peak);
        }
    }

    fn compare_case(
        &mut self,
        registry: &'a Registry,
        case: &'a CaseResult,
        obs: Option<&Value>,
        legacy: &Value,
        recipe: Option<&Value>,
    ) -> Result<()> {
        let mode = mode(self.family, &case.kind);
        // Run the old comparison independently so its exact registered
        // selectors are not affected by a coarser point in the third column.
        if let Some(obs) = obs {
            judge::differences(mode, obs, legacy, |pointer| {
                let (left, right) = (obs.pointer(pointer), legacy.pointer(pointer));
                let registration = judge::legacy_registration(
                    registry,
                    self.family,
                    &case.kind,
                    &case.id,
                    &Field {
                        pointer,
                        perl: left,
                        rust: right,
                        perl_document: obs,
                        rust_document: legacy,
                    },
                );
                if registration.is_none() {
                    self.counts.legacy_unregistered += 1;
                    self.counts.legacy_gate_failures += usize::from(recipe.is_none());
                }
                self.legacy_vs_obs.push(Difference {
                    case: &case.id,
                    pointer: pointer.into(),
                    left: left.cloned(),
                    right: right.cloned(),
                    verdict: None,
                    registration,
                });
            })?;
        }
        if let Some(recipe) = recipe {
            for (pointer, pairs) in judge::points(mode, obs, legacy, Some(recipe))? {
                let (old, new) = (legacy.pointer(&pointer), recipe.pointer(&pointer));
                let registration =
                    judge::recipe_registration(registry, self.family, &case.id, &pointer, old, new);
                let verdict = judge::verdict(pairs, obs.is_some(), registration.is_some());
                match verdict {
                    Verdict::Same => {}
                    Verdict::Fixed => self.counts.fixed += 1,
                    Verdict::Registered => self.counts.registered += 1,
                    Verdict::Regression => self.counts.regressions += 1,
                }
                if pairs.obs_recipe {
                    self.recipe_vs_obs.push(Difference {
                        case: &case.id,
                        left: obs.and_then(|value| value.pointer(&pointer)).cloned(),
                        right: new.cloned(),
                        verdict: Some(verdict),
                        registration: None,
                        pointer: pointer.clone(),
                    });
                }
                if pairs.legacy_recipe {
                    self.recipe_vs_legacy.push(Difference {
                        case: &case.id,
                        pointer,
                        left: old.cloned(),
                        right: new.cloned(),
                        verdict: Some(verdict),
                        registration,
                    });
                }
            }
        }
        Ok(())
    }
}

fn elapsed(case: &CaseResult, output: &Outcome) -> Option<u64> {
    (case.kind == "spec" && !case.limit && matches!(output, Outcome::Success { .. }))
        .then(|| measurement(output)?.elapsed_ns)
        .flatten()
}

fn evaluate<'a>(run: &'a Run, registry: &'a Registry) -> Result<Report<'a>> {
    let mut report = Report {
        family: &run.family,
        revision: &run.revision,
        ..Report::default()
    };
    let mut configs = BTreeMap::new();
    for case in run.cases.iter().filter(|case| case.auxiliary) {
        if let Outcome::Success { result, .. } = &case.recipe {
            match map::canonical("prjconf", result, None, &[]) {
                Ok(value) => {
                    configs.insert(case.id.as_str(), value);
                }
                Err(error) => {
                    report.counts.errors += 1;
                    report.incident(case, "recipe", format!("config mapping: {error:#}"));
                }
            }
        }
    }
    let mut timings: BTreeMap<_, Vec<u64>> = BTreeMap::new();
    let (mut paired_old, mut paired_new) = (Vec::new(), Vec::new());
    for case in run.cases.iter().filter(|case| !case.auxiliary) {
        report.counts.cases += 1;
        let obs = outcome(&case.obs);
        let legacy = outcome(&case.legacy);
        let config = case.config_id.as_deref().and_then(|id| configs.get(id));
        let recipe = match mapped_recipe(case, config) {
            Ok(recipe) => recipe,
            Err(error) => {
                report.counts.errors += 1;
                report.incident(case, "recipe", format!("model mapping: {error:#}"));
                None
            }
        };
        report.counts.recipe_cases += usize::from(recipe.is_some());
        for (column, output, doc) in [
            ("obs", &case.obs, obs.as_deref()),
            ("legacy", &case.legacy, legacy.as_deref()),
            ("recipe", &case.recipe, recipe.as_ref()),
        ] {
            report.observe(case, column, output, doc);
            if let Some(sample) = elapsed(case, output) {
                timings.entry(column).or_default().push(sample);
            }
        }
        if let (Some(old), Some(new)) = (elapsed(case, &case.legacy), elapsed(case, &case.recipe)) {
            paired_old.push(old);
            paired_new.push(new);
        }
        if let Some(expected) = &case.expected {
            let (column, actual) = if case.kind == "expand" {
                ("legacy", legacy.as_deref())
            } else {
                ("obs", obs.as_deref())
            };
            if actual != Some(expected) {
                report.counts.fixture_drifts += 1;
                report.incident(case, column, "result differs from checked-in expected.json");
            }
        }
        if case.kind == "expand" && case.limit {
            // No oracle or recipe column for this retired interface, but
            // retain the checks on the legacy diagnostics in its limit cases.
            let name = case.id.rsplit('/').next().unwrap_or(&case.id);
            let mut matches = registry
                .difference
                .iter()
                .filter(|entry| entry.kind == "expand" && entry.selector.case == name)
                .peekable();
            if matches.peek().is_none()
                || !matches.all(|entry| {
                    legacy
                        .as_deref()
                        .is_some_and(|v| entry.selector.matches_legacy_expand(v))
                })
            {
                report.counts.fixture_drifts += 1;
                report.incident(
                    case,
                    "legacy",
                    "expand diagnostics differ from the registered fixture",
                );
            }
        }
        if obs.is_none() && case.kind != "expand" && matches!(case.obs, Outcome::Skipped) {
            report.counts.missing_outputs += 1;
            report.incident(case, "obs", "missing oracle outcome");
        }
        if let Some(legacy) = legacy.as_deref() {
            report.compare_case(registry, case, obs.as_deref(), legacy, recipe.as_ref())?;
        } else if matches!(case.legacy, Outcome::Skipped) {
            report.counts.missing_outputs += 1;
            report.incident(case, "legacy", "missing legacy outcome");
        }
    }
    report.spec_timing = timings
        .into_iter()
        .map(|(name, mut samples)| (name, timing(&mut samples)))
        .collect();
    report.recipe_to_legacy = ratios(&timing(&mut paired_old), &timing(&mut paired_new));
    let c = &report.counts;
    ensure!(
        c.cases != 0,
        "dataset {} produced no comparison cases",
        run.family
    );
    report.passed = c.regressions == 0
        && c.legacy_gate_failures == 0
        && c.timeouts == 0
        && c.errors == 0
        && c.corpus_limits == 0
        && c.fixture_drifts == 0
        && c.missing_outputs == 0;
    Ok(report)
}

#[derive(Serialize)]
struct NamedPeak<'a> {
    column: &'static str,
    kind: &'a str,
    metric: &'a str,
    #[serde(flatten)]
    peak: &'a Peak<'a>,
}

fn peak_rows<'a>(report: &'a Report<'a>) -> impl Iterator<Item = NamedPeak<'a>> {
    report
        .budget_peaks
        .iter()
        .map(|((column, kind, metric), peak)| NamedPeak {
            column,
            kind,
            metric,
            peak,
        })
}

fn cell(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('`', "&#96;")
        .replace('|', "&#124;")
        .replace(['\n', '\r'], " ")
}

fn brief(value: Option<&Value>) -> String {
    value.map_or_else(
        || "—".into(),
        |v| {
            let text = v.to_string();
            let mut chars = text.chars();
            let mut short: String = chars.by_ref().take(160).collect();
            if chars.next().is_some() {
                short.push('…');
            }
            cell(&short)
        },
    )
}

fn table(out: &mut impl Write, title: &str, rows: &[Difference<'_>]) -> Result<()> {
    writeln!(out, "\n## {title}\n\n{} differing points.", rows.len())?;
    if !rows.is_empty() {
        writeln!(
            out,
            "\n| Case | JSON Pointer | Reference | Candidate | Classification |\n| --- | --- | --- | --- | --- |"
        )?;
        for row in rows {
            let classification = if let Some(registration) = &row.registration {
                serde_json::to_string(registration)?
            } else {
                row.verdict.map_or_else(
                    || "unregistered".into(),
                    |v| format!("{v:?}").to_lowercase(),
                )
            };
            writeln!(
                out,
                "| {} | {} | {} | {} | {} |",
                cell(row.case),
                cell(&row.pointer),
                brief(row.left.as_ref()),
                brief(row.right.as_ref()),
                cell(&classification)
            )?;
        }
    }
    Ok(())
}

fn markdown(report: &Report<'_>, out: &mut impl Write) -> Result<()> {
    writeln!(
        out,
        "# Recipe parity: {}\n\nRevision: `{}`\n\nGate: **{}**",
        cell(report.family),
        cell(report.revision),
        if report.passed { "pass" } else { "fail" }
    )?;
    let c = &report.counts;
    writeln!(
        out,
        "\nCases: {} (recipe: {}). Fixed: {}. Registered: {}. Regressions: {}.\n\
        Unregistered legacy points: {} ({} gated).\n\n\
        Timeouts: {}. Runner errors: {}. Corpus limits: {}. Synthetic limits: {}.\n\
        Fixture drift: {}. Missing outputs: {}.",
        c.cases,
        c.recipe_cases,
        c.fixed,
        c.registered,
        c.regressions,
        c.legacy_unregistered,
        c.legacy_gate_failures,
        c.timeouts,
        c.errors,
        c.corpus_limits,
        c.synthetic_limits,
        c.fixture_drifts,
        c.missing_outputs
    )?;
    if !report.incidents.is_empty() {
        writeln!(out, "\n## Runner outcomes\n")?;
        for i in &report.incidents {
            writeln!(
                out,
                "- {} · {}: {}",
                cell(i.case),
                i.column,
                cell(&i.problem)
            )?;
        }
    }
    if !report.budget_peaks.is_empty() {
        writeln!(
            out,
            "\n## Budget peaks (corpus)\n\n| Column | Kind | Metric | Peak | Case | RFC ceiling | Headroom (target ≥5×) |\n| --- | --- | --- | ---: | --- | ---: | ---: |"
        )?;
        for NamedPeak {
            column,
            kind,
            metric,
            peak,
        } in peak_rows(report)
        {
            writeln!(
                out,
                "| {column} | {} | {} | {} | {} | {} | {} |",
                cell(kind),
                cell(metric),
                peak.value,
                cell(peak.case),
                peak.ceiling
                    .map_or_else(|| "—".into(), |limit| limit.to_string()),
                peak.headroom
                    .map_or_else(|| "—".into(), |margin| format!("{margin:.2}×"))
            )?;
        }
    }
    if !report.spec_timing.is_empty() {
        writeln!(
            out,
            "\n## Spec parse time (backend, ns)\n\n| Column | Samples | p50 | p99 | Total |\n| --- | ---: | ---: | ---: | ---: |"
        )?;
        for (column, t) in &report.spec_timing {
            writeln!(
                out,
                "| {column} | {} | {} | {} | {} |",
                t.samples, t.p50_ns, t.p99_ns, t.total_ns
            )?;
        }
        if let Some(r) = &report.recipe_to_legacy {
            let ratio =
                |v: Option<f64>| v.map_or_else(|| "—".into(), |value| format!("{value:.2}×"));
            writeln!(
                out,
                "\nRecipe / legacy ({} paired samples): p50 {}, p99 {}, total {}.",
                r.paired_samples,
                ratio(r.p50),
                ratio(r.p99),
                ratio(r.total)
            )?;
        }
    }
    if c.recipe_cases != 0 {
        table(out, "recipe vs obs-build", &report.recipe_vs_obs)?;
        table(out, "recipe vs legacy", &report.recipe_vs_legacy)?;
        writeln!(out, "\n<details><summary>Legacy baseline</summary>")?;
    }
    table(out, "legacy vs obs-build", &report.legacy_vs_obs)?;
    if c.recipe_cases != 0 {
        writeln!(out, "\n</details>")?;
    }
    Ok(())
}

pub(crate) fn write(run: &Run, registry_path: &Path, output: &Path) -> Result<bool> {
    let registry = Registry::load(registry_path)?;
    let report = evaluate(run, &registry)?;
    fs::create_dir_all(output)?;
    let mut md = BufWriter::new(File::create(output.join("report.md"))?);
    markdown(&report, &mut md)?;
    md.flush()?;
    let mut json = BufWriter::new(File::create(output.join("report.json"))?);
    #[derive(Serialize)]
    struct Wire<'a> {
        #[serde(flatten)]
        report: &'a Report<'a>,
        budget_peaks: Vec<NamedPeak<'a>>,
    }
    let wire = Wire {
        report: &report,
        budget_peaks: peak_rows(&report).collect(),
    };
    serde_json::to_writer(&mut json, &wire).context("write structured parity report")?;
    json.flush()?;
    Ok(report.passed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_rank_percentiles_and_paired_ratio_use_actual_samples() {
        let mut old: Vec<_> = (1..=100).rev().collect();
        let mut new: Vec<_> = (1..=100).map(|n| 2 * n).collect();
        let (old, new) = (timing(&mut old), timing(&mut new));
        assert_eq!((old.p50_ns, old.p99_ns, old.total_ns), (50, 99, 5050));
        assert_eq!((new.p50_ns, new.p99_ns, new.total_ns), (100, 198, 10100));
        assert_eq!(ratios(&old, &new).and_then(|r| r.p99), Some(2.0));
        assert!(ratios(&Timing::default(), &new).is_none());
    }

    #[test]
    fn allocation_headroom_uses_rfc_limit_and_named_legacy_meters_stay_unbounded() {
        assert_eq!(budget("spec", "input_bytes"), Some(4_194_304));
        assert_eq!(budget("spec", "diagnostics"), Some(4096));
        assert_eq!(budget("spec", "expansion_bytes"), None);
    }

    #[test]
    fn nested_parser_limits_count_but_only_recognize_error_fields() {
        assert_eq!(
            limits(&json!({
                "x86_64":{"error":"recipe parsing resource limit exceeded"},
                "aarch64":{"error":"ResourceLimit"},
                "i586":{"error":"malformed"},
                "s390x":{"not_error":"ResourceLimit"}
            })),
            2
        );
    }

    #[test]
    fn timeouts_fail_even_when_other_cases_are_known_and_recipe_is_absent() -> Result<()> {
        let registry: Registry = toml::from_str("difference = []")?;
        let run = Run {
            family: "versions".into(),
            revision: "locked".into(),
            cases: vec![CaseResult {
                id: "comparison".into(),
                kind: "version".into(),
                profiles: Vec::new(),
                config_id: None,
                limit: false,
                auxiliary: false,
                expected: None,
                obs: Outcome::Timeout,
                legacy: Outcome::Success {
                    result: json!({"results":[0]}),
                    measurement: Measurement::default(),
                },
                recipe: Outcome::Skipped,
            }],
        };
        let report = evaluate(&run, &registry)?;
        assert!(!report.passed);
        assert_eq!(report.counts.timeouts, 1);
        assert_eq!(report.counts.missing_outputs, 0);
        assert_eq!(report.counts.regressions, 0);
        Ok(())
    }

    #[test]
    fn markdown_identifies_the_two_reference_columns_and_fixed_points() -> Result<()> {
        let mut report = Report {
            family: "spec-leap",
            revision: "locked",
            passed: true,
            ..Report::default()
        };
        report.counts.cases = 1;
        report.counts.recipe_cases = 1;
        report.counts.fixed = 1;
        report.recipe_vs_legacy.push(Difference {
            case: "example|flavor",
            pointer: "/x86_64/backend/result/name".into(),
            left: Some(json!([97])),
            right: Some(json!([98])),
            verdict: Some(Verdict::Fixed),
            registration: None,
        });
        let mut bytes = Vec::new();
        markdown(&report, &mut bytes)?;
        assert_eq!(
            String::from_utf8(bytes)?,
            concat!(
                "# Recipe parity: spec-leap\n\nRevision: `locked`\n\nGate: **pass**\n",
                "\nCases: 1 (recipe: 1). Fixed: 1. Registered: 0. Regressions: 0.\n",
                "Unregistered legacy points: 0 (0 gated).\n\n",
                "Timeouts: 0. Runner errors: 0. Corpus limits: 0. Synthetic limits: 0.\n",
                "Fixture drift: 0. Missing outputs: 0.\n",
                "\n## recipe vs obs-build\n\n0 differing points.\n",
                "\n## recipe vs legacy\n\n1 differing points.\n",
                "\n| Case | JSON Pointer | Reference | Candidate | Classification |\n",
                "| --- | --- | --- | --- | --- |\n",
                "| example&#124;flavor | /x86_64/backend/result/name | [97] | [98] | fixed |\n",
                "\n<details><summary>Legacy baseline</summary>\n",
                "\n## legacy vs obs-build\n\n0 differing points.\n",
                "\n</details>\n",
            )
        );
        Ok(())
    }
}
