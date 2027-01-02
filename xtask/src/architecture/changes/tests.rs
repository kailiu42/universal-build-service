use super::*;
use crate::architecture::{CrateInfo, DepEdge};
use crate::verify_plan::FuzzTarget;

fn fixture() -> (Workspace, Plan) {
    let mut workspace = Workspace {
        root: "/repo".into(),
        forbids_unsafe: true,
        crates: BTreeMap::new(),
    };
    for (name, edges) in [
        ("ubs-admin", &[("config", "normal")][..]),
        ("ubs-api", &[]),
        ("ubs-builder", &[("ubs-proto", "normal")]),
        ("ubs-model", &[]),
        ("ubs-proto", &[("model", "normal")]),
        ("ubs-publisher", &[]),
        ("ubs-qa", &[]),
        (
            "ubs-repostore",
            &[("ubs-storage-client", "normal"), ("unrelated", "dev")],
        ),
        ("ubs-signer", &[]),
        ("ubs-solv", &[("ubs-solv-sys", "normal")]),
        ("ubs-solv-sys", &[("helper", "build"), ("unrelated", "dev")]),
        ("ubs-source", &[("config", "normal"), ("recipe", "dev")]),
        ("ubs-storage-client", &[]),
        ("ubs-worker", &[]),
        ("config", &[("model", "normal"), ("unrelated", "dev")]),
        ("recipe", &[("model", "normal"), ("helper", "dev")]),
        ("helper", &[("config", "normal")]),
        ("model", &[]),
        ("unrelated", &[]),
    ] {
        workspace.crates.insert(
            name.into(),
            CrateInfo {
                dir: workspace.root.join("crates").join(name),
                dependencies: edges
                    .iter()
                    .map(|&(package, kind)| DepEdge {
                        package: package.into(),
                        kind,
                        alias: None,
                        optional: false,
                        target: None,
                    })
                    .collect(),
                license: None,
                publish_disabled: true,
                lints: Default::default(),
                lib_name: None,
                sources: BTreeMap::new(),
            },
        );
    }
    let mut plan = Plan::default();
    plan.fuzz.push(FuzzTarget {
        package: "recipe".into(),
        dir: "crates/recipe/fuzz".into(),
        regressions: "testdata/recipe/fuzz".into(),
        target: "parse".into(),
    });
    (workspace, plan)
}

#[test]
fn selects_only_affected_jobs() -> Result<()> {
    let (workspace, plan) = fixture();
    let all_ci = concat!(
        "helm seed proto fuzz loom miri asan_solv source_corpus builder_corpus ",
        "binary_corpus podman_smoke rpm_changelog",
    );
    for (path, jobs) in [
        ("README.md", ""),
        ("crates/unrelated/lib.rs", ""),
        ("crates/ubs-api/src/lib.rs", ""),
        (
            "crates/ubs-builder/tests/corpus/rpms.lock",
            "builder_corpus",
        ),
        (
            "crates/ubs-builder/tests/corpus/full.lock",
            "builder_corpus",
        ),
        (
            "crates/ubs-builder/src/runtime/diagnostic/tar.rs",
            "builder_corpus binary_corpus podman_smoke",
        ),
        (
            "crates/ubs-builder/tests/package_diff.rs",
            "builder_corpus binary_corpus",
        ),
        (
            "crates/ubs-builder/tests/package_diff/corpus.rs",
            "builder_corpus binary_corpus",
        ),
        (
            "crates/ubs-builder/src/core/alpine.rs",
            "builder_corpus binary_corpus",
        ),
        (
            "crates/ubs-publisher/tests/publish_round.rs",
            "binary_corpus",
        ),
        ("crates/ubs-qa/src/main.rs", ""),
        ("crates/ubs-repostore/tests/signing.rs", "binary_corpus"),
        ("crates/ubs-signer/tests/service_pg.rs", "binary_corpus"),
        ("crates/ubs-storage-client/src/lib.rs", "binary_corpus"),
        (
            "crates/config/src/lib.rs",
            "helm miri asan_solv source_corpus",
        ),
        (
            "crates/model/src/lib.rs",
            "helm fuzz miri asan_solv source_corpus builder_corpus",
        ),
        ("crates/helper/src/lib.rs", "miri asan_solv"),
        ("crates/recipe/fuzz/Cargo.toml", "fuzz"),
        ("crates/ubs-solv/src/lib.rs", "asan_solv"),
        ("crates/ubs-solv-sys/build.rs", "miri asan_solv"),
        ("third_party/libsolv/libsolv/src/pool.c", "miri asan_solv"),
        ("third_party/libsolv-other/src/pool.c", ""),
        ("testdata/solver/real/manifest.toml", ""),
        ("tools/solver-oracle/run.sh", ""),
        (".github/actions/verify-solv/action.yml", "miri asan_solv"),
        ("crates/ubs-source/src/lib.rs", "source_corpus"),
        (
            "crates/ubs-source/tests/fixtures/source-corpus/index.json",
            "source_corpus",
        ),
        ("crates/ubs-proto/x.proto", "proto builder_corpus"),
        ("crates/unrelated/Cargo.toml", ""),
        ("build/component.rs", ""),
        ("crates/ubs-worker/src/provider/podman.rs", "podman_smoke"),
        (
            "crates/ubs-worker/src/provider/podman/probe.rs",
            "podman_smoke",
        ),
        ("crates/ubs-worker/src/provider/kvm.rs", ""),
        ("crates/ubs-worker/src/executor/podman.rs", "podman_smoke"),
        (
            "crates/ubs-builder/src/runtime/isolation/preflight.rs",
            "builder_corpus podman_smoke",
        ),
        ("crates/ubs-builder/src/runtime.rs", "builder_corpus"),
        (
            "crates/ubs-builder/src/bin/ubs-builder-runner.rs",
            "builder_corpus podman_smoke",
        ),
        ("deploy/container/Containerfile", "podman_smoke"),
        ("deploy/container/smoke.sh", "helm podman_smoke"),
        ("deploy/container/check.sh", "helm"),
        ("deploy/container/source-services/rpms.tsv", ""),
        ("deploy/container/source-services/smoke.sh", ""),
        (".github/scripts/worker-podman-smoke.sh", "podman_smoke"),
        (
            "crates/ubs-builder/tests/fixtures/rpm-fetch.sh",
            "builder_corpus podman_smoke",
        ),
        ("crates/ubs-worker/tests/rootless_podman.rs", "podman_smoke"),
        (
            "crates/ubs-worker/tests/fixtures/podman-smoke.spec",
            "podman_smoke",
        ),
        (
            "crates/ubs-worker/tests/fixtures/project-public-key.asc",
            "podman_smoke",
        ),
        ("crates/ubs-worker/tests/support/gateway.rs", "podman_smoke"),
        ("crates/ubs-worker/tests/support/idp.rs", "podman_smoke"),
        (
            "crates/ubs-worker/tests/support/leap_rpm.rs",
            "podman_smoke",
        ),
        ("crates/ubs-worker/tests/support/mod.rs", "podman_smoke"),
        (
            "crates/ubs-worker/tests/support/openeuler_rpm.rs",
            "podman_smoke",
        ),
        ("crates/ubs-worker/tests/support/replay.rs", "podman_smoke"),
        ("crates/ubs-worker/tests/support/rpm.rs", "podman_smoke"),
        ("crates/ubs-worker/tests/support/storage.rs", "podman_smoke"),
        ("crates/ubs-worker/tests/support/tls.rs", "podman_smoke"),
        ("crates/ubs-worker/tests/support/worker.rs", "podman_smoke"),
        ("crates/ubs-worker/tests/support/native_kvm.rs", ""),
        (
            "crates/ubs-builder/tests/fixtures/leap_patch/file-attributes.spec",
            "builder_corpus podman_smoke",
        ),
        (
            "crates/ubs-builder/tests/fixtures/leap_patch/inspection-rpms.lock",
            "builder_corpus podman_smoke",
        ),
        (
            "crates/ubs-builder/tests/fixtures/leap_patch/prepare.sh",
            "builder_corpus podman_smoke",
        ),
        (
            "crates/ubs-builder/tests/fixtures/leap_patch/rpms.lock",
            "builder_corpus podman_smoke",
        ),
        (
            "crates/ubs-builder/tests/fixtures/leap_patch/support.rs",
            "builder_corpus podman_smoke",
        ),
        (
            "crates/ubs-builder/tests/fixtures/leap_patch/hello.txt",
            "builder_corpus",
        ),
        (
            "crates/ubs-builder/tests/fixtures/openeuler_zlib/rpms.lock",
            "builder_corpus podman_smoke",
        ),
        (
            "crates/ubs-builder/tests/fixtures/openeuler_zlib/prepare.sh",
            "builder_corpus podman_smoke",
        ),
        ("deploy/kind/run.sh", "helm"),
        ("deploy/helm/chart.yaml", "helm"),
        ("deploy/helm/ubs/tests/seed_contract.py", "helm seed"),
        ("deploy/helm/ubs/tests/seed_contract.py.bak", "helm"),
        ("deploy/staging/postgresql.yaml", "helm"),
        ("deploy/staging/valkey.yaml", "helm"),
        ("deploy/staging/deployer-cronjob.yaml", "helm seed"),
        ("deploy/staging/deployer-cronjob.yaml.bak", "helm"),
        ("deploy/staging/seed/seed.sh", "helm seed"),
        ("deploy/staging/seed/base.lock", "helm seed"),
        ("deploy/staging/seed-old/seed.sh", "helm"),
        ("deploy/worker/kernel-ubs/rpm/kernel-ubs.spec", "seed"),
        ("deploy/worker/kernel-ubs/rpm-old/kernel-ubs.spec", ""),
        ("webui/openapi/ui-api-v1.json", "seed"),
        ("webui/openapi/ui-api-v1.json.bak", ""),
        ("webui/security-headers.json", ""),
        ("docs/overview.md", ""),
        ("testdata/binary-corpus/manifest.tsv", "binary_corpus"),
        ("testdata/binary-corpus-old/manifest.tsv", ""),
        (".github/corpus-images.txt", "binary_corpus"),
        ("architecture.toml", "fuzz loom miri asan_solv"),
        (".github/verify-tools.env", "fuzz loom miri asan_solv"),
        (".github/scripts/verify-plan.jq", "fuzz loom miri asan_solv"),
        (".github/actions/ci-changes/action.yml", all_ci),
        (".github/workflows/ci.yml", all_ci),
        (".github/workflows/images.yml", ""),
        ("Cargo.toml", all_ci),
        ("Cargo.lock", all_ci),
        ("rust-toolchain.toml", all_ci),
        (".cargo/config.toml", all_ci),
        ("crates/model-old/src/lib.rs", all_ci),
        ("xtask/src/main.rs", all_ci),
        (
            "crates/ubs-builder/src/runtime/rpm/changelog.rs",
            "builder_corpus podman_smoke rpm_changelog",
        ),
        (
            "crates/ubs-builder/src/runtime/rpm/changelog/date.rs",
            "builder_corpus podman_smoke rpm_changelog",
        ),
        (
            "crates/ubs-builder/src/runtime/rpm.rs",
            "builder_corpus podman_smoke",
        ),
        (
            "crates/ubs-builder/tests/changelog_corpus.rs",
            "builder_corpus rpm_changelog",
        ),
        (
            "crates/ubs-builder/tests/fixtures/changelogs/convert/zlib.changes",
            "builder_corpus rpm_changelog",
        ),
        (
            "crates/ubs-builder/tests/changelog-dataset/fetch.py",
            "builder_corpus rpm_changelog",
        ),
        (
            "crates/ubs-builder/tests/fixtures/changelogs-old/a",
            "builder_corpus",
        ),
        (
            "crates/ubs-builder/tests/changelog-dataset-old/fetch.py",
            "builder_corpus",
        ),
    ] {
        let result = select(&workspace, &plan, path)?;
        let selected = [
            ("helm", result.helm),
            ("seed", result.seed),
            ("proto", result.proto),
            ("fuzz", result.fuzz),
            ("loom", result.loom),
            ("miri", result.miri),
            ("asan_solv", result.asan_solv),
            ("source_corpus", result.source_corpus),
            ("builder_corpus", result.builder_corpus),
            ("binary_corpus", result.binary_corpus),
            ("podman_smoke", result.podman_smoke),
            ("rpm_changelog", result.rpm_changelog),
        ]
        .into_iter()
        .filter_map(|(name, run)| run.then_some(name))
        .collect::<Vec<_>>();
        assert_eq!(selected.join(" "), jobs, "{path}");
        assert_eq!(
            result.reasons.get("seed").copied(),
            result.seed.then_some(path),
            "{path}"
        );
    }
    Ok(())
}

#[test]
fn selects_solver_corpus_only_for_its_own_inputs() -> Result<()> {
    let (workspace, plan) = fixture();
    for (path, expected) in [
        ("testdata/solver/real/manifest.toml", true),
        ("testdata/solver/tools/run-golden.sh", true),
        ("third_party/libsolv/libsolv/src/pool.c", true),
        ("tools/solver-oracle/run.sh", true),
        ("crates/ubs-solv-sys/build.rs", true),
        ("crates/ubs-scheduler/tests/real_graph.rs", true),
        ("deploy/staging/seed/slfo.prjconf", true),
        (".github/actions/ci-changes/action.yml", true),
        (".github/workflows/ci.yml", true),
        (".github/workflows/solv.yml", true),
        ("xtask/src/ci_changes.rs", true),
        ("xtask/src/architecture/changes.rs", true),
        ("xtask/src/architecture/changes/tests.rs", true),
        ("crates/ubs-source/src/lib.rs", false),
        ("crates/helper/src/lib.rs", false),
        ("crates/ubs-solv-other/src/lib.rs", false),
        ("testdata/solver-other/real/manifest.toml", false),
        ("third_party/libsolv-other/src/pool.c", false),
        ("tools/solver-oracle-other/run.sh", false),
        ("deploy/staging/seed/other.prjconf", false),
        ("docs/overview.md", false),
        ("Cargo.lock", false),
        ("xtask/src/main.rs", false),
    ] {
        let result = select(&workspace, &plan, path)?;
        assert_eq!(result.solver_corpus, expected, "{path}");
        assert_eq!(
            result.reasons.get("solver_corpus").copied(),
            expected.then_some(path),
            "{path}"
        );
    }
    Ok(())
}

#[test]
fn selects_loom_models_and_their_production_dependencies() -> Result<()> {
    let (workspace, mut plan) = fixture();
    plan.loom.push("ubs-admin".into());
    for (path, run) in [
        ("crates/ubs-admin/src/lib.rs", true),
        ("crates/config/src/lib.rs", true),
        ("crates/model/src/lib.rs", true),
        ("crates/unrelated/src/lib.rs", false),
    ] {
        assert_eq!(select(&workspace, &plan, path)?.loom, run, "{path}");
    }
    Ok(())
}

#[test]
fn selects_xml_corpus_only_for_corpus_crates_and_ci_wiring() -> Result<()> {
    let (workspace, plan) = fixture();
    for (path, run) in [
        ("crates/ubs-model/tests/real_xml_corpus.rs", true),
        ("crates/ubs-model/tests/fixtures/upstream/result.xml", true),
        ("crates/ubs-source/src/lib.rs", true),
        ("crates/ubs-source/Cargo.toml", true),
        ("xtask/src/ci_changes.rs", true),
        ("xtask/src/architecture/changes.rs", true),
        ("xtask/src/architecture/changes/tests.rs", true),
        (".github/actions/ci-changes/action.yml", true),
        (".github/workflows/ci.yml", true),
        ("crates/ubs-model-old/tests/real_xml_corpus.rs", false),
        ("crates/ubs-source-old/src/lib.rs", false),
        ("crates/ubs-api/src/lib.rs", false),
        ("xtask/src/main.rs", false),
        ("xtask/src/architecture.rs", false),
        ("xtask/src/architecture/changes/other.rs", false),
        (".github/actions/ci-changes-old/action.yml", false),
        (".github/workflows/images.yml", false),
        ("Cargo.toml", false),
        ("Cargo.lock", false),
        ("rust-toolchain.toml", false),
        (".cargo/config.toml", false),
        ("docs/overview.md", false),
    ] {
        let result = select(&workspace, &plan, path)?;
        assert_eq!(result.xml_corpus, run, "{path}");
        assert_eq!(
            result.reasons.get("xml_corpus").copied(),
            run.then_some(path),
            "{path}"
        );
    }
    Ok(())
}

#[test]
fn xml_corpus_keeps_the_first_matching_reason() -> Result<()> {
    let (workspace, plan) = fixture();
    let result = select(
        &workspace,
        &plan,
        "Cargo.lock\0crates/ubs-source/src/lib.rs\0crates/ubs-model/src/lib.rs\0",
    )?;
    assert_eq!(result.reasons["rust_tests"], "Cargo.lock");
    assert_eq!(result.reasons["xml_corpus"], "crates/ubs-source/src/lib.rs");
    Ok(())
}

#[test]
fn solver_checks_keep_independent_first_reasons_for_renamed_files() -> Result<()> {
    let (workspace, plan) = fixture();
    // With --no-renames, both ends of a rename are present.
    let result = select(
        &workspace,
        &plan,
        "crates/ubs-solv/src/copied.rs\0crates/ubs-solv-sys/src/copied.rs\0Cargo.lock\0",
    )?;
    assert_eq!(result.reasons["asan_solv"], "crates/ubs-solv/src/copied.rs");
    assert_eq!(
        result.reasons["solver_corpus"],
        "crates/ubs-solv/src/copied.rs"
    );
    assert_eq!(result.reasons["miri"], "crates/ubs-solv-sys/src/copied.rs");
    assert_eq!(result.reasons["loom"], "Cargo.lock");
    Ok(())
}

#[test]
fn preserves_first_reason_across_nul_delimited_paths() -> Result<()> {
    let (workspace, plan) = fixture();
    let fixture_path = "crates/ubs-source/tests/fixtures/source-corpus/index.json";
    let seed_path = "webui/openapi/ui-api-v1.json";
    let paths = format!(
        "deploy/helm/a\nb\0crates/ubs-proto/x.proto\0deploy/helm/c\0\
         deploy/container/Containerfile\0deploy/container/smoke.sh\0\
         {fixture_path}\0{seed_path}\0deploy/staging/seed/seed.sh\0\
         crates/ubs-builder/src/runtime/rpm.rs\0\
         crates/ubs-builder/tests/changelog_corpus.rs\0Cargo.lock\0"
    );
    let result = select(&workspace, &plan, &paths)?;
    assert_eq!(result.reasons["helm"], "deploy/helm/a\nb");
    assert_eq!(result.reasons["proto"], "crates/ubs-proto/x.proto");
    assert_eq!(result.reasons["seed"], seed_path);
    assert_eq!(result.reasons["source_corpus"], fixture_path);
    assert_eq!(
        result.reasons["podman_smoke"],
        "deploy/container/Containerfile"
    );
    assert_eq!(
        result.reasons["rpm_changelog"],
        "crates/ubs-builder/tests/changelog_corpus.rs"
    );
    Ok(())
}

#[test]
fn rust_tests_skip_only_known_frontend_and_documentation_paths() -> Result<()> {
    let (workspace, plan) = fixture();
    for (input, reason) in [
        ("webui/src/app.ts\0webui/package-lock.json\0", None),
        (
            "README.md\0CONTRIBUTING.md\0docs/overview.md\0docs/guide/setup.md\0",
            None,
        ),
        (
            "webui/openapi/ui-api-v1.json\0webui/security-headers.json\0",
            None,
        ),
        ("webui/src/app.ts\0docs/overview.md\0", None),
        (
            "crates/ubs-qa/src/main.rs\0",
            Some("crates/ubs-qa/src/main.rs"),
        ),
        (
            "crates/ubs-api/src/lib.rs\0",
            Some("crates/ubs-api/src/lib.rs"),
        ),
        (
            "docs/overview.md\0webui/src/app.ts\0Cargo.lock\0crates/ubs-api/src/lib.rs\0",
            Some("Cargo.lock"),
        ),
        ("docs/diagram.svg\0", Some("docs/diagram.svg")),
        ("README.md.bak\0", Some("README.md.bak")),
        ("webui-old/src/app.ts\0", Some("webui-old/src/app.ts")),
        ("other/README.md\0", Some("other/README.md")),
    ] {
        let result = select(&workspace, &plan, input)?;
        assert_eq!(result.rust_tests, reason.is_some(), "{input:?}");
        assert_eq!(
            result.reasons.get("rust_tests").copied(),
            reason,
            "{input:?}"
        );
    }
    Ok(())
}

#[test]
fn rust_tests_run_for_cross_directory_renames_in_no_renames_diff() -> Result<()> {
    let (workspace, plan) = fixture();
    // With --no-renames both the old and new paths are present.
    for input in [
        "crates/ubs-api/README.md\0webui/README.md\0",
        "webui/README.md\0crates/ubs-api/README.md\0",
    ] {
        let result = select(&workspace, &plan, input)?;
        assert!(result.rust_tests, "{input:?}");
        assert_eq!(result.reasons["rust_tests"], "crates/ubs-api/README.md");
    }
    Ok(())
}

#[test]
fn recipe_corpus_runs_only_for_its_inputs_and_ci_controls() -> Result<()> {
    let (workspace, plan) = fixture();
    for (path, run) in [
        ("crates/ubs-buildrecipe/Cargo.toml", true),
        ("crates/ubs-buildrecipe/tests/real_corpus.rs", true),
        ("crates/ubs-buildrecipe-old/tests/real_corpus.rs", false),
        ("testdata/recipe/real-corpus/spec/input.spec", true),
        ("testdata/recipe/golden/spec/result.json", true),
        ("testdata/recipe/limits/prjconf/input.conf", true),
        ("testdata/recipe/fuzz/parse/input", true),
        ("testdata/recipe/datasets/lock.toml", true),
        ("testdata/recipe-old/golden/spec/result.json", false),
        ("tools/recipe-parity/src/main.rs", true),
        ("tools/recipe-parity/oracle/run.sh", true),
        ("tools/recipe-parity-old/src/main.rs", false),
        ("tools/recipe-corpus/fetch.py", true),
        ("tools/recipe-corpus-old/fetch.py", false),
        ("crates/ubs-worker/src/executor/native_inputs.rs", true),
        (
            "crates/ubs-worker/src/executor/native_inputs/tests/real_corpus.rs",
            true,
        ),
        (
            "crates/ubs-worker/src/executor/native_inputs_extra.rs",
            false,
        ),
        ("crates/ubs-worker/src/executor/native.rs", false),
        ("deploy/staging/seed/slfo.prjconf", true),
        ("deploy/staging/seed/prjconf", true),
        ("deploy/staging/seed/slfo.prjconf.bak", false),
        ("deploy/staging/seed/seed.sh", false),
        ("xtask/src/ci_changes.rs", true),
        ("xtask/src/architecture/changes.rs", true),
        ("xtask/src/architecture/changes/tests.rs", true),
        ("xtask/src/main.rs", false),
        (".github/actions/ci-changes/action.yml", true),
        (".github/actions/ci-changes/scripts/plan.sh", true),
        (".github/actions/ci-changes-other/action.yml", false),
        (".github/workflows/ci.yml", true),
        (".github/workflows/recipe-parity.yml", true),
        (".github/scripts/test-gate.jq", true),
        (".github/scripts/test-gate-test.sh", true),
        (".github/workflows/images.yml", false),
        ("crates/ubs-api/src/lib.rs", false),
        ("docs/overview.md", false),
        ("Cargo.lock", false),
    ] {
        let result = select(&workspace, &plan, path)?;
        assert_eq!(result.recipe_corpus, run, "{path}");
        assert_eq!(
            result.reasons.get("recipe_corpus").copied(),
            run.then_some(path),
            "{path}"
        );
    }
    Ok(())
}

#[test]
fn fuzz_smoke_selects_shared_regression_changes() -> Result<()> {
    let (workspace, plan) = fixture();
    for (path, run) in [
        ("testdata/recipe/fuzz/parse/input", true),
        ("testdata/recipe/fuzz-old/parse/input", false),
        ("testdata/recipe/real-corpus/spec/input.spec", false),
    ] {
        let result = select(&workspace, &plan, path)?;
        assert_eq!(result.fuzz, run, "{path}");
        assert_eq!(result.reasons.get("fuzz").copied(), run.then_some(path));
    }
    Ok(())
}

#[test]
fn recipe_corpus_keeps_its_own_first_reason_in_mixed_diffs() -> Result<()> {
    let (workspace, plan) = fixture();
    let result = select(
        &workspace,
        &plan,
        "docs/overview.md\0Cargo.lock\0deploy/staging/seed/prjconf\0crates/ubs-buildrecipe/src/lib.rs\0",
    )?;
    assert!(result.recipe_corpus);
    assert_eq!(
        result.reasons["recipe_corpus"],
        "deploy/staging/seed/prjconf"
    );
    assert_eq!(result.reasons["rust_tests"], "Cargo.lock");
    Ok(())
}

#[test]
fn package_diff_selects_its_inputs_and_ci_controls() -> Result<()> {
    let (workspace, plan) = fixture();
    for (path, run) in [
        ("crates/ubs-builder/src/runtime/diagnostic/mod.rs", true),
        (
            "crates/ubs-builder/src/runtime/diagnostic/format/rpm.rs",
            true,
        ),
        ("crates/ubs-builder/src/bin/ubs-package-diff.rs", true),
        ("crates/ubs-qa/src/denoise/classify.rs", true),
        ("crates/ubs-qa/tests/denoise.rs", true),
        ("crates/ubs-qa/tests/denoise_classify.rs", true),
        ("crates/ubs-qa/e2e/denoise/recipes/rpm/probe.spec", true),
        ("crates/ubs-qa/e2e/denoise/upstream.lock", true),
        ("crates/ubs-qa/e2e/images.toml", true),
        (".github/actions/ci-changes/action.yml", true),
        (".github/workflows/ci.yml", true),
        (".github/workflows/package-oracle.yml", true),
        (".github/scripts/pull-test-images.sh", true),
        (".github/scripts/test-gate.jq", true),
        (".github/scripts/test-gate-test.sh", true),
        ("xtask/src/ci_changes.rs", true),
        ("xtask/src/architecture/changes.rs", true),
        ("xtask/src/architecture/changes/tests.rs", true),
        (
            "crates/ubs-builder/src/runtime/diagnostic-old/mod.rs",
            false,
        ),
        ("crates/ubs-builder/src/bin/ubs-package-diff.rs.bak", false),
        ("crates/ubs-qa/src/denoise-old/mod.rs", false),
        ("crates/ubs-qa/tests/support/denoise.rs", false),
        ("crates/ubs-qa/e2e/denoise-old/upstream.lock", false),
        ("crates/ubs-qa/e2e/images.toml.bak", false),
        (".github/actions/ci-changes-old/action.yml", false),
        (".github/workflows/package-oracle.yml.bak", false),
        ("crates/ubs-qa/tests/builder.rs", false),
        ("docs/overview.md", false),
    ] {
        let result = select(&workspace, &plan, path)?;
        assert_eq!(result.package_diff, run, "{path}");
        assert_eq!(
            result.reasons.get("package_diff").copied(),
            run.then_some(path),
            "{path}"
        );
    }
    Ok(())
}

#[test]
fn package_diff_keeps_the_first_input_when_files_move() -> Result<()> {
    let (workspace, plan) = fixture();
    // A --no-renames diff includes the old path after a move out of the subtree.
    let input = "crates/ubs-qa/e2e/other/renamed.lock\0crates/ubs-qa/e2e/denoise/upstream.lock\0\
                 crates/ubs-qa/tests/denoise_classify.rs\0";
    let result = select(&workspace, &plan, input)?;
    assert!(result.package_diff);
    assert_eq!(
        result.reasons["package_diff"],
        "crates/ubs-qa/e2e/denoise/upstream.lock"
    );
    Ok(())
}

#[test]
fn rejects_invalid_paths_even_after_a_full_run_trigger() {
    let (workspace, plan) = fixture();
    for input in [
        "",
        "\0",
        "/abs",
        "Cargo.lock\0\0",
        "webui/src/app.ts\0docs/../outside.md\0",
        "a/../b",
        "../x",
    ] {
        assert!(select(&workspace, &plan, input).is_err(), "{input:?}");
    }
}

#[test]
fn image_matrices_cover_all_container_stages() -> Result<()> {
    let workflow = include_str!("../../../../.github/workflows/images.yml");
    let (_, jobs) = workflow
        .split_once("\n  smoke:\n")
        .context("missing smoke job")?;
    let (smoke, jobs) = jobs
        .split_once("\n  publish-worker-candidate:\n")
        .context("missing worker candidate job")?;
    let targets = smoke
        .lines()
        .find_map(|line| line.trim().strip_prefix("target: &image-targets ["))
        .and_then(|targets| targets.strip_suffix(']'))
        .context("missing static smoke matrix")?;
    let mut targets = targets.split(',').map(str::trim).collect::<Vec<_>>();
    targets.sort_unstable();
    let mut stages = include_str!("../../../../deploy/container/Containerfile")
        .lines()
        .filter_map(|line| line.strip_prefix("FROM runtime AS "))
        .collect::<Vec<_>>();
    stages.sort_unstable();
    assert_eq!(targets, stages);
    let (_, jobs) = jobs
        .split_once("\n  publish:\n")
        .context("missing publish job")?;
    let (publish, _) = jobs
        .split_once("\n  merge:\n")
        .context("missing merge job")?;
    assert!(
        publish
            .lines()
            .any(|line| line.trim() == "target: *image-targets")
    );
    Ok(())
}
