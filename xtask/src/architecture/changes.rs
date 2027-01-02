use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result, ensure};

use super::{Plan, Workspace};
use crate::ci_changes::ChangePlan;

// Include optional and target-specific edges conservatively; these gates
// exercise production dependencies, not workspace dev dependencies.
fn closure<'a, 'r>(
    workspace: &'a Workspace,
    roots: impl IntoIterator<Item = &'r str>,
) -> Result<BTreeSet<&'a str>> {
    let mut seen = BTreeSet::new();
    let mut pending = Vec::new();
    for root in roots {
        let (name, _) = workspace
            .crates
            .get_key_value(root)
            .with_context(|| format!("unknown CI package {root}"))?;
        if seen.insert(name.as_str()) {
            pending.push(name.as_str());
        }
    }
    while let Some(name) = pending.pop() {
        for edge in &workspace.crates[name].dependencies {
            let dep = edge.package.as_str();
            if edge.kind != "dev" && workspace.crates.contains_key(dep) && seen.insert(dep) {
                pending.push(dep);
            }
        }
    }
    Ok(seen)
}

fn affects_recipe_corpus(path: &str) -> bool {
    path.starts_with("crates/ubs-buildrecipe/")
        || path.starts_with("testdata/recipe/")
        || path.starts_with("tools/recipe-parity/")
        || path.starts_with("tools/recipe-corpus/")
        || path.starts_with("crates/ubs-worker/src/executor/native_inputs/")
        || path.starts_with(".github/actions/ci-changes/")
        || matches!(
            path,
            "crates/ubs-worker/src/executor/native_inputs.rs"
                | "deploy/staging/seed/slfo.prjconf"
                | "deploy/staging/seed/prjconf"
                | "xtask/src/ci_changes.rs"
                | "xtask/src/architecture/changes.rs"
                | "xtask/src/architecture/changes/tests.rs"
                | ".github/workflows/ci.yml"
                | ".github/workflows/recipe-parity.yml"
                | ".github/scripts/test-gate.jq"
                | ".github/scripts/test-gate-test.sh"
        )
}

fn affects_package_diff(path: &str) -> bool {
    path.starts_with("crates/ubs-builder/src/runtime/diagnostic/")
        || path.starts_with("crates/ubs-qa/src/denoise/")
        || path.starts_with("crates/ubs-qa/tests/denoise")
        || path.starts_with("crates/ubs-qa/e2e/denoise/")
        || path.starts_with(".github/actions/ci-changes/")
        || matches!(
            path,
            "crates/ubs-builder/src/bin/ubs-package-diff.rs"
                | "crates/ubs-qa/e2e/images.toml"
                | "xtask/src/ci_changes.rs"
                | "xtask/src/architecture/changes.rs"
                | "xtask/src/architecture/changes/tests.rs"
                | ".github/workflows/ci.yml"
                | ".github/workflows/package-oracle.yml"
                | ".github/scripts/pull-test-images.sh"
                | ".github/scripts/test-gate.jq"
                | ".github/scripts/test-gate-test.sh"
        )
}

pub(super) fn select<'a>(
    workspace: &Workspace,
    plan: &Plan,
    input: &'a str,
) -> Result<ChangePlan<'a>> {
    ensure!(!input.is_empty(), "empty change list");
    let mut members = BTreeMap::new();
    for (name, info) in &workspace.crates {
        members.insert(info.dir.strip_prefix(&workspace.root)?, name.as_str());
    }
    let helm = closure(workspace, ["ubs-admin"])?;
    let fuzz = closure(workspace, plan.fuzz.iter().map(|f| f.package.as_str()))?;
    let loom = closure(workspace, plan.loom.iter().map(String::as_str))?;
    let miri = closure(workspace, ["ubs-solv-sys"])?;
    let asan_solv = closure(workspace, ["ubs-solv-sys", "ubs-solv"])?;
    let source_corpus = closure(workspace, ["ubs-source"])?;
    let builder_corpus = closure(workspace, ["ubs-builder"])?;
    let binary_corpus = closure(workspace, ["ubs-publisher", "ubs-repostore", "ubs-signer"])?;
    let mut reasons = BTreeMap::new();
    for path in input.split_terminator('\0') {
        ensure!(
            path.split('/').all(|part| !matches!(part, "" | "." | "..")),
            "invalid repository path: {path:?}"
        );
        if !(path.starts_with("webui/")
            || matches!(path, "README.md" | "CONTRIBUTING.md")
            || (path.starts_with("docs/") && path.ends_with(".md")))
        {
            reasons.entry("rust_tests").or_insert(path);
        }
        if affects_recipe_corpus(path) {
            reasons.entry("recipe_corpus").or_insert(path);
        }
        if affects_package_diff(path) {
            reasons.entry("package_diff").or_insert(path);
        }
        if path.starts_with("crates/ubs-model/")
            || path.starts_with("crates/ubs-source/")
            || path.starts_with(".github/actions/ci-changes/")
            || matches!(
                path,
                "xtask/src/ci_changes.rs"
                    | "xtask/src/architecture/changes.rs"
                    | "xtask/src/architecture/changes/tests.rs"
                    | ".github/workflows/ci.yml"
            )
        {
            reasons.entry("xml_corpus").or_insert(path);
        }
        let file = Path::new(path);
        let member = file.ancestors().find_map(|dir| members.get(dir));
        let affected =
            |packages: &BTreeSet<&str>| member.is_some_and(|name| packages.contains(name));
        let planning =
            path.starts_with("xtask/") || path.starts_with(".github/actions/ci-changes/");
        let all = planning
            || matches!(path, "Cargo.toml" | "Cargo.lock" | "rust-toolchain.toml")
            || path.starts_with(".cargo/")
            || (path.starts_with("crates/") && member.is_none());
        let ci = all || path == ".github/workflows/ci.yml";
        let verify = ci
            || matches!(
                path,
                "architecture.toml" | ".github/verify-tools.env" | ".github/scripts/verify-plan.jq"
            );
        if ci
            || affected(&helm)
            || path.starts_with("deploy/helm/")
            || path.starts_with("deploy/kind/")
            || path.starts_with("deploy/staging/")
            || path
                .strip_prefix("deploy/container/")
                .is_some_and(|file| !file.contains('/') && file.ends_with(".sh"))
        {
            reasons.entry("helm").or_insert(path);
        }
        if ci
            || path.starts_with("deploy/staging/seed/")
            || path.starts_with("deploy/worker/kernel-ubs/rpm/")
            || matches!(
                path,
                "deploy/helm/ubs/tests/seed_contract.py"
                    | "deploy/staging/deployer-cronjob.yaml"
                    | "webui/openapi/ui-api-v1.json"
            )
        {
            reasons.entry("seed").or_insert(path);
        }
        if ci || path.starts_with("crates/ubs-proto/") {
            reasons.entry("proto").or_insert(path);
        }
        if verify || affected(&fuzz) || plan.fuzz.iter().any(|f| file.starts_with(&f.regressions)) {
            reasons.entry("fuzz").or_insert(path);
        }
        if verify || affected(&loom) {
            reasons.entry("loom").or_insert(path);
        }
        let verify_solv = verify || path.starts_with(".github/actions/verify-solv/");
        let vendored_libsolv = path.starts_with("third_party/libsolv/");
        if verify_solv || vendored_libsolv || affected(&miri) {
            reasons.entry("miri").or_insert(path);
        }
        if verify_solv || vendored_libsolv || affected(&asan_solv) {
            reasons.entry("asan_solv").or_insert(path);
        }
        if path.starts_with("crates/ubs-solv/")
            || path.starts_with("crates/ubs-solv-sys/")
            || path.starts_with("crates/ubs-scheduler/")
            || path.starts_with("testdata/solver/")
            || vendored_libsolv
            || path.starts_with("tools/solver-oracle/")
            || path.starts_with(".github/actions/ci-changes/")
            || matches!(
                path,
                "deploy/staging/seed/slfo.prjconf"
                    | ".github/workflows/ci.yml"
                    | ".github/workflows/solv.yml"
                    | "xtask/src/ci_changes.rs"
                    | "xtask/src/architecture/changes.rs"
                    | "xtask/src/architecture/changes/tests.rs"
            )
        {
            reasons.entry("solver_corpus").or_insert(path);
        }
        if ci || affected(&source_corpus) {
            reasons.entry("source_corpus").or_insert(path);
        }
        if ci || affected(&builder_corpus) {
            reasons.entry("builder_corpus").or_insert(path);
        }
        if ci
            || affected(&binary_corpus)
            || path.starts_with("testdata/binary-corpus/")
            || path.starts_with("crates/ubs-builder/src/runtime/diagnostic/")
            || path.starts_with("crates/ubs-builder/tests/package_diff/")
            || matches!(
                path,
                ".github/corpus-images.txt"
                    | "crates/ubs-builder/src/bin/ubs-package-diff.rs"
                    | "crates/ubs-builder/src/core/alpine.rs"
                    | "crates/ubs-builder/src/runtime/diagnostic.rs"
                    | "crates/ubs-builder/tests/package_diff.rs"
            )
        {
            reasons.entry("binary_corpus").or_insert(path);
        }
        if ci
            || path.starts_with("crates/ubs-worker/src/provider/podman")
            || path.starts_with("crates/ubs-builder/src/runtime/")
            || path.starts_with("crates/ubs-builder/tests/fixtures/openeuler_zlib/")
            || matches!(
                path,
                "crates/ubs-worker/src/executor/podman.rs"
                    | "crates/ubs-builder/src/bin/ubs-builder-runner.rs"
                    | "deploy/container/Containerfile"
                    | "deploy/container/smoke.sh"
                    | ".github/scripts/worker-podman-smoke.sh"
                    | "crates/ubs-worker/tests/rootless_podman.rs"
                    | "crates/ubs-worker/tests/fixtures/podman-smoke.spec"
                    | "crates/ubs-worker/tests/fixtures/project-public-key.asc"
                    | "crates/ubs-worker/tests/support/gateway.rs"
                    | "crates/ubs-worker/tests/support/idp.rs"
                    | "crates/ubs-worker/tests/support/leap_rpm.rs"
                    | "crates/ubs-worker/tests/support/mod.rs"
                    | "crates/ubs-worker/tests/support/openeuler_rpm.rs"
                    | "crates/ubs-worker/tests/support/replay.rs"
                    | "crates/ubs-worker/tests/support/rpm.rs"
                    | "crates/ubs-worker/tests/support/storage.rs"
                    | "crates/ubs-worker/tests/support/tls.rs"
                    | "crates/ubs-worker/tests/support/worker.rs"
                    | "crates/ubs-builder/tests/fixtures/leap_patch/file-attributes.spec"
                    | "crates/ubs-builder/tests/fixtures/leap_patch/inspection-rpms.lock"
                    | "crates/ubs-builder/tests/fixtures/leap_patch/prepare.sh"
                    | "crates/ubs-builder/tests/fixtures/leap_patch/rpms.lock"
                    | "crates/ubs-builder/tests/fixtures/leap_patch/support.rs"
                    | "crates/ubs-builder/tests/fixtures/rpm-fetch.sh"
            )
        {
            reasons.entry("podman_smoke").or_insert(path);
        }
        if ci
            || path
                .strip_prefix("crates/ubs-builder/")
                .is_some_and(|path| {
                    matches!(
                        path,
                        "src/runtime/rpm/changelog.rs" | "tests/changelog_corpus.rs"
                    ) || path.starts_with("src/runtime/rpm/changelog/")
                        || path.starts_with("tests/fixtures/changelogs/")
                        || path.starts_with("tests/changelog-dataset/")
                })
        {
            reasons.entry("rpm_changelog").or_insert(path);
        }
    }

    Ok(ChangePlan {
        schema: 1,
        helm: reasons.contains_key("helm"),
        seed: reasons.contains_key("seed"),
        proto: reasons.contains_key("proto"),
        fuzz: reasons.contains_key("fuzz"),
        loom: reasons.contains_key("loom"),
        miri: reasons.contains_key("miri"),
        asan_solv: reasons.contains_key("asan_solv"),
        solver_corpus: reasons.contains_key("solver_corpus"),
        source_corpus: reasons.contains_key("source_corpus"),
        builder_corpus: reasons.contains_key("builder_corpus"),
        podman_smoke: reasons.contains_key("podman_smoke"),
        rust_tests: reasons.contains_key("rust_tests"),
        recipe_corpus: reasons.contains_key("recipe_corpus"),
        binary_corpus: reasons.contains_key("binary_corpus"),
        xml_corpus: reasons.contains_key("xml_corpus"),
        rpm_changelog: reasons.contains_key("rpm_changelog"),
        package_diff: reasons.contains_key("package_diff"),
        reasons,
    })
}

#[cfg(test)]
mod tests;
