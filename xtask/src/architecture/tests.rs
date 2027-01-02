use super::*;

const STRICT_LOCAL_LINTS: &str = r#"
    [rust]
    rust_2018_idioms = "warn"
    unsafe_op_in_unsafe_fn = "deny"

    [clippy]
    dbg_macro = "warn"
    todo = "warn"
    unwrap_used = "warn"
    undocumented_unsafe_blocks = "deny"
    multiple_unsafe_ops_per_block = "deny"
"#;

fn fixture() -> Result<(Architecture, Workspace)> {
    let architecture: Architecture = toml::from_str(include_str!("../../../architecture.toml"))?;
    let mut crates = BTreeMap::new();
    for name in architecture.crates.keys() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../crates")
            .join(name);
        let lints = if UNSAFE_EXCEPTIONS.contains(&name.as_str()) {
            toml::from_str(STRICT_LOCAL_LINTS)?
        } else {
            Lints {
                workspace: true,
                ..Lints::default()
            }
        };
        crates.insert(
            name.clone(),
            CrateInfo {
                license: Some(expected_license(name).into()),
                publish_disabled: true,
                lints,
                dependencies: Vec::new(),
                lib_name: Some(name.replace('-', "_")),
                sources: BTreeMap::new(),
                dir,
            },
        );
    }
    Ok((
        architecture,
        Workspace {
            root: Path::new(env!("CARGO_MANIFEST_DIR")).join(".."),
            forbids_unsafe: true,
            crates,
        },
    ))
}

fn krate<'a>(workspace: &'a mut Workspace, name: &str) -> Result<&'a mut CrateInfo> {
    workspace
        .crates
        .get_mut(name)
        .with_context(|| format!("missing test fixture crate {name}"))
}

fn normal_dependency(name: &str) -> DepEdge {
    DepEdge {
        package: name.into(),
        alias: None,
        kind: "normal",
        optional: false,
        target: None,
    }
}

fn assert_diagnostic(violations: &[String], expected: &str) {
    assert!(
        violations.iter().any(|message| message.contains(expected)),
        "missing {expected:?} in {violations:#?}"
    );
}

#[test]
fn forbidden_normal_edges() -> Result<()> {
    let (architecture, mut workspace) = fixture()?;
    let forbidden = [
        ("ubs-worker", "ubs-db"),
        ("ubs-api", "ubs-scheduler"),
        ("ubs-backend", "ubs-scheduler"),
        ("ubs-api", "ubs-backend-server"),
        ("ubs-storage-client", "ubs-config"),
        ("ubs-qa", "ubs-model"),
    ];
    for (from, to) in forbidden {
        krate(&mut workspace, from)?
            .dependencies
            .push(normal_dependency(to));
    }
    let violations = validate(&architecture, &workspace);
    for (from, to) in forbidden {
        assert_diagnostic(&violations, &format!("{from} -> {to} is not allowed"));
    }
    assert!(
        violations
            .iter()
            .all(|message| message.contains("RFC-0001 §4"))
    );
    Ok(())
}

#[test]
fn renamed_dev_edge_uses_package_name() -> Result<()> {
    let (architecture, mut workspace) = fixture()?;
    let dependency: Dependency = toml::from_str(
        r#"
        name = "ubs-backend"
        rename = "ubs-model"
        req = "*"
        kind = "dev"
        optional = false
        uses_default_features = true
        features = []
        "#,
    )?;
    krate(&mut workspace, "ubs-worker")?
        .dependencies
        .push(dependency.into());

    let violations = validate(&architecture, &workspace);
    assert_diagnostic(&violations, "ubs-worker -> ubs-backend is not allowed");
    assert_diagnostic(&violations, "dev dependency, renamed to ubs-model");
    Ok(())
}

#[test]
fn target_specific_optional_build_edge_is_checked() -> Result<()> {
    let (architecture, mut workspace) = fixture()?;
    let dependency: Dependency = toml::from_str(
        r#"
        name = "ubs-db"
        req = "*"
        kind = "build"
        optional = true
        uses_default_features = true
        target = "cfg(windows)"
        features = []
        "#,
    )?;
    krate(&mut workspace, "ubs-worker")?
        .dependencies
        .push(dependency.into());

    let violations = validate(&architecture, &workspace);
    assert_diagnostic(&violations, "ubs-worker -> ubs-db is not allowed");
    assert_diagnostic(
        &violations,
        "build dependency, optional, target cfg(windows)",
    );
    Ok(())
}

#[test]
fn workspace_and_policy_membership_must_match() -> Result<()> {
    let (architecture, mut workspace) = fixture()?;
    let model = workspace
        .crates
        .remove("ubs-model")
        .context("missing test fixture crate ubs-model")?;
    workspace.crates.insert("ubs-unreviewed".into(), model);

    let violations = validate(&architecture, &workspace);
    assert_diagnostic(
        &violations,
        "ubs-model is listed in architecture.toml but missing from the workspace",
    );
    assert_diagnostic(
        &violations,
        "ubs-unreviewed is a workspace member not listed in architecture.toml",
    );
    Ok(())
}

#[test]
fn missing_lint_inheritance_is_rejected() -> Result<()> {
    let (architecture, mut workspace) = fixture()?;
    krate(&mut workspace, "ubs-model")?.lints = Lints::default();

    assert_diagnostic(
        &validate(&architecture, &workspace),
        "ubs-model must inherit workspace lints with [lints] workspace = true",
    );
    Ok(())
}

#[test]
fn unsafe_exception_requires_local_guard() -> Result<()> {
    let (architecture, mut workspace) = fixture()?;
    for name in ["ubs-libsolv-sys", "ubs-solv-sys"] {
        krate(&mut workspace, name)?
            .lints
            .clippy
            .remove("undocumented_unsafe_blocks");
    }

    let violations = validate(&architecture, &workspace);
    for name in ["ubs-libsolv-sys", "ubs-solv-sys"] {
        assert_diagnostic(
            &violations,
            &format!(r#"{name} must set [lints.clippy] undocumented_unsafe_blocks = "deny""#),
        );
    }
    Ok(())
}

#[test]
fn unsafe_opt_in_is_required_for_both_bindings_and_forbidden_elsewhere() -> Result<()> {
    let (mut architecture, workspace) = fixture()?;
    rule(&mut architecture, "ubs-libsolv-sys")?.allow_unsafe = false;
    rule(&mut architecture, "ubs-solv-sys")?.allow_unsafe = false;
    rule(&mut architecture, "ubs-resolver")?.allow_unsafe = true;

    let violations = validate(&architecture, &workspace);
    for name in ["ubs-libsolv-sys", "ubs-solv-sys"] {
        assert_diagnostic(&violations, &format!("{name} must set allow-unsafe = true"));
    }
    assert_diagnostic(&violations, "ubs-resolver must not set allow-unsafe = true");
    Ok(())
}

#[test]
fn wrong_license_and_enabled_publish_are_rejected() -> Result<()> {
    let (architecture, mut workspace) = fixture()?;
    let model = krate(&mut workspace, "ubs-model")?;
    model.license = Some("MIT".into());
    model.publish_disabled = false;

    let violations = validate(&architecture, &workspace);
    assert_diagnostic(&violations, r#"ubs-model must have license = "Apache-2.0""#);
    assert_diagnostic(&violations, "ubs-model must have publish = false");
    Ok(())
}

#[test]
fn license_exception_matches_exactly() -> Result<()> {
    let (architecture, mut workspace) = fixture()?;
    let violations = validate(&architecture, &workspace);
    assert!(
        !violations.iter().any(|message| message.contains("license")),
        "{violations:#?}"
    );

    krate(&mut workspace, "ubs-solv-sys")?.license = Some(LICENSE.into());
    krate(&mut workspace, "ubs-libsolv-sys")?.license = Some(LICENSE.into());
    krate(&mut workspace, "ubs-model")?.license = Some("GPL-2.0-or-later AND BSD-3-Clause".into());
    let violations = validate(&architecture, &workspace);
    assert_diagnostic(
        &violations,
        r#"ubs-solv-sys must have license = "GPL-2.0-or-later AND BSD-3-Clause""#,
    );
    assert_diagnostic(
        &violations,
        r#"ubs-libsolv-sys must have license = "Apache-2.0 AND BSD-3-Clause""#,
    );
    assert_diagnostic(&violations, r#"ubs-model must have license = "Apache-2.0""#);

    for variant in [
        "BSD-3-Clause AND GPL-2.0-or-later",
        "gpl-2.0-or-later and bsd-3-clause",
        "GPL-2.0-or-later OR BSD-3-Clause",
    ] {
        krate(&mut workspace, "ubs-solv-sys")?.license = Some(variant.into());
        assert_diagnostic(
            &validate(&architecture, &workspace),
            r#"ubs-solv-sys must have license = "GPL-2.0-or-later AND BSD-3-Clause""#,
        );
    }
    Ok(())
}

#[test]
fn legal_edges_and_external_dependencies_are_allowed() -> Result<()> {
    let (architecture, mut workspace) = fixture()?;
    for (from, to) in [
        ("ubs-api", "ubs-backend"),
        ("ubs-backend", "ubs-storage-client"),
        ("ubs-backend-server", "ubs-scheduler"),
        ("ubs-storage-client", "ubs-proto"),
        ("ubs-service-runner", "ubs-db"),
        ("ubs-worker", "ubs-storage-client"),
        ("xtask", "cargo_metadata"),
    ] {
        krate(&mut workspace, from)?
            .dependencies
            .push(normal_dependency(to));
    }

    let violations = validate(&architecture, &workspace);
    assert!(violations.is_empty(), "{violations:#?}");
    Ok(())
}

#[test]
fn real_workspace_passes_policy() -> Result<()> {
    check()
}

#[test]
fn dev_allowlist_leaves_build_and_runtime_dependencies_forbidden() -> Result<()> {
    let (architecture, mut workspace) = fixture()?;
    let worker = krate(&mut workspace, "ubs-worker")?;
    for (package, kind) in [
        ("ubs-cachestore", "dev"),
        ("ubs-cachestore", "normal"),
        ("ubs-db", "build"),
        ("ubs-backend-server", "dev"),
    ] {
        worker.dependencies.push(DepEdge {
            kind,
            ..normal_dependency(package)
        });
    }

    let violations = validate(&architecture, &workspace);
    assert_diagnostic(
        &violations,
        "ubs-worker -> ubs-cachestore is not allowed (ubs-worker, normal dependency)",
    );
    assert_diagnostic(
        &violations,
        "ubs-worker -> ubs-db is not allowed (ubs-worker, build dependency)",
    );
    assert_diagnostic(
        &violations,
        "ubs-worker -> ubs-backend-server is not allowed (ubs-worker, dev dependency)",
    );
    assert!(!violations.iter().any(|message| {
        message.contains("ubs-worker -> ubs-cachestore is not allowed (ubs-worker, dev dependency)")
            || message.contains("ubs-worker's dependency closure")
    }));
    Ok(())
}

fn rule<'a>(architecture: &'a mut Architecture, name: &str) -> Result<&'a mut CrateRule> {
    architecture
        .crates
        .get_mut(name)
        .with_context(|| format!("missing test policy for {name}"))
}

#[test]
fn closure_detects_policy_only_transitive_dependencies() -> Result<()> {
    let (mut architecture, workspace) = fixture()?;
    rule(&mut architecture, "ubs-proto")?
        .allowed_dependencies
        .insert("ubs-config".into());
    rule(&mut architecture, "ubs-storage-client")?
        .allowed_dependencies
        .insert("ubs-db".into());

    let violations = validate(&architecture, &workspace);
    assert_diagnostic(
        &violations,
        "ubs-worker's dependency closure reaches ubs-config via ubs-worker -> ubs-proto -> ubs-config",
    );
    assert_diagnostic(
        &violations,
        "ubs-worker's dependency closure reaches ubs-db via ubs-worker -> ubs-storage-client -> ubs-db",
    );
    Ok(())
}

#[test]
fn closure_policy_requires_known_crates_and_all_direct_dependencies() -> Result<()> {
    let (mut architecture, workspace) = fixture()?;
    let closure = rule(&mut architecture, "ubs-worker")?
        .allowed_closure
        .as_mut()
        .context("worker fixture has no allowed-closure")?;
    closure.remove("ubs-telemetry");
    closure.insert("ubs-typo".into());

    let violations = validate(&architecture, &workspace);
    assert_diagnostic(
        &violations,
        "ubs-worker's allowed-closure omits direct dependency ubs-telemetry",
    );
    assert_diagnostic(
        &violations,
        "ubs-worker's allowed-closure names unknown crate ubs-typo",
    );
    Ok(())
}

#[test]
fn closure_handles_cycles_in_the_policy_graph() -> Result<()> {
    let (mut architecture, workspace) = fixture()?;
    rule(&mut architecture, "ubs-proto")?
        .allowed_dependencies
        .insert("ubs-storage-client".into());
    // Allow the artificial edge in every closure that reaches the cycle.
    // The production guest policy still excludes the storage client.
    rule(&mut architecture, "ubs-guest-agent")?
        .allowed_closure
        .as_mut()
        .context("guest fixture has no allowed-closure")?
        .insert("ubs-storage-client".into());

    let violations = validate(&architecture, &workspace);
    assert!(violations.is_empty(), "{violations:#?}");
    Ok(())
}

#[test]
fn facade_allowlist_cannot_expand_dependency_access() -> Result<()> {
    let (mut architecture, workspace) = fixture()?;
    rule(&mut architecture, "ubs-backend")?
        .allowed_reexports
        .as_mut()
        .context("backend fixture has no allowed-reexports")?
        .extend(["ubs-source".into(), "ubs-solv".into()]);

    let violations = validate(&architecture, &workspace);
    assert_diagnostic(
        &violations,
        "ubs-backend's allowed-reexports includes ubs-source, which is not an allowed dependency of ubs-api",
    );
    assert_diagnostic(
        &violations,
        "ubs-backend's allowed-reexports includes ubs-solv, which is not an allowed dependency of ubs-backend",
    );
    Ok(())
}

#[test]
fn facade_checks_library_target_names_and_cargo_aliases() -> Result<()> {
    let (architecture, mut workspace) = fixture()?;
    krate(&mut workspace, "ubs-source")?.lib_name = Some("source_lib".into());
    let facade = krate(&mut workspace, "ubs-backend")?;
    let mut source = normal_dependency("ubs-source");
    source.alias = Some("source-renamed".into());
    facade.dependencies.push(source);
    facade.sources.insert(
        "crates/ubs-backend/src/lib.rs".into(),
        "pub use source_lib::Item; pub use source_renamed::Other; pub use ubs_model::Allowed;"
            .into(),
    );

    let violations = validate(&architecture, &workspace);
    assert_eq!(violations.len(), 2, "{violations:#?}");
    assert_diagnostic(&violations, "source_lib");
    assert_diagnostic(&violations, "source_renamed");
    Ok(())
}
