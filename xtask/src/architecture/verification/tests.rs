use super::*;
use crate::architecture::{DepEdge, LintSetting, Lints};
use serde_json::json;
use tempfile::TempDir;

struct Fixture {
    temp: TempDir,
    architecture: Architecture,
    workspace: Workspace,
}

impl Fixture {
    fn new() -> Result<Self> {
        let temp = tempfile::tempdir()?;
        let workspace = Workspace {
            root: temp.path().to_path_buf(),
            forbids_unsafe: true,
            crates: BTreeMap::new(),
        };
        Ok(Self {
            temp,
            architecture: Architecture {
                crates: BTreeMap::new(),
            },
            workspace,
        })
    }

    fn add(&mut self, name: &str, policy: &str) -> Result<&mut CrateInfo> {
        let rule = toml::from_str(&format!(
            "domain = \"test\"\nallowed-dependencies = []\n{policy}"
        ))?;
        self.architecture.crates.insert(name.to_owned(), rule);
        let dir = self.temp.path().join(name);
        let krate = CrateInfo {
            license: None,
            publish_disabled: true,
            lints: Lints::default(),
            dependencies: Vec::new(),
            lib_name: Some(name.replace('-', "_")),
            sources: BTreeMap::new(),
            dir,
        };
        Ok(self
            .workspace
            .crates
            .entry(name.to_owned())
            .or_insert(krate))
    }

    fn write(&self, path: &str, content: &str) -> Result<()> {
        let path = self.temp.path().join(path);
        fs::create_dir_all(path.parent().context("fixture path has no parent")?)?;
        fs::write(path, content)?;
        Ok(())
    }

    fn check(&self) -> (Plan, Vec<String>) {
        let mut violations = Vec::new();
        let plan = validate(&self.architecture, &self.workspace, &mut violations);
        (plan, violations)
    }
}

fn assert_violation(violations: &[String], expected: &str) {
    assert!(
        violations.iter().any(|message| message.contains(expected)),
        "expected {expected:?} in {violations:#?}"
    );
}

#[test]
fn policy_rejects_unknown_fields_and_runners() {
    for text in ["fuzz_target = []", "fuzz-runner = 'unknown'"] {
        assert!(toml::from_str::<Verification>(text).is_err(), "{text}");
    }
    assert!(
        toml::from_str::<CrateRule>(
            "domain = 'test'\nallowed-dependencies = []\nunsafe-lints = 'loose'"
        )
        .is_err()
    );
}

#[test]
fn fuzz_policy_checks_both_directions_and_regression_inputs() -> Result<()> {
    let mut fixture = Fixture::new()?;
    fixture.add(
        "parser",
        r#"
        [verification]
        fuzz-targets = ["absent", "missing_source", "no_regressions", "empty_regressions", "ready"]
    "#,
    )?;
    fixture.add("unlisted", "")?;
    fixture.write("unlisted/fuzz/Cargo.toml", "")?;
    fixture.write(
        "parser/fuzz/Cargo.toml",
        r#"
        [[bin]]
        name = "missing_source"
        path = "missing.rs"
        [[bin]]
        name = "no_regressions"
        path = "target.rs"
        [[bin]]
        name = "empty_regressions"
        path = "target.rs"
        [[bin]]
        name = "ready"
        path = "target.rs"
        [[bin]]
        name = "undeclared"
        path = "target.rs"
    "#,
    )?;
    fixture.write("parser/fuzz/target.rs", "fn main() {}")?;
    fixture.write("parser/fuzz/regressions/missing_source/input", "input")?;
    fixture.write("parser/fuzz/regressions/ready/input", "input")?;
    fs::create_dir_all(
        fixture
            .temp
            .path()
            .join("parser/fuzz/regressions/empty_regressions"),
    )?;
    let (plan, violations) = fixture.check();
    assert_eq!(
        plan.fuzz
            .iter()
            .find(|target| target.target == "ready")
            .map(|target| target.regressions.as_path()),
        Some(Path::new("parser/fuzz/regressions"))
    );
    for message in [
        "unlisted: fuzz directory needs a verification policy",
        "absent has no [[bin]]",
        "missing_source has a missing or invalid bin path",
        "no_regressions needs a nonempty",
        "empty_regressions needs a nonempty",
        "undeclared is not listed",
    ] {
        assert_violation(&violations, message);
    }
    assert_eq!(violations.len(), 6, "{violations:#?}");
    Ok(())
}

#[test]
fn shared_fuzz_regressions_resolve_from_workspace_root() -> Result<()> {
    let mut fixture = Fixture::new()?;
    let policy = "[verification]\nfuzz-targets = ['parse']";
    fixture.add(
        "parser",
        &format!("{policy}\nfuzz-regressions = 'testdata/recipe/fuzz'"),
    )?;
    fixture.write(
        "parser/fuzz/Cargo.toml",
        "[[bin]]\nname = 'parse'\npath = 'target.rs'",
    )?;
    fixture.write("parser/fuzz/target.rs", "fn main() {}")?;
    fixture.write("parser/fuzz/regressions/parse/default", "input")?;

    let (_, violations) = fixture.check();
    assert_violation(&violations, "needs a nonempty testdata/recipe/fuzz/parse/");
    fixture.write("testdata/recipe/fuzz/parse/input", "input")?;
    let (plan, violations) = fixture.check();
    assert!(violations.is_empty(), "{violations:#?}");
    assert_eq!(
        serde_json::to_value(plan)?["fuzz"],
        json!([{
            "package": "parser",
            "dir": "parser/fuzz",
            "regressions": "testdata/recipe/fuzz",
            "target": "parse"
        }])
    );

    for path in ["", ".", "../fuzz", "testdata/../fuzz", "/fuzz"] {
        fixture.add("parser", &format!("{policy}\nfuzz-regressions = '{path}'"))?;
        let (_, violations) = fixture.check();
        assert_violation(&violations, "fuzz-regressions must be");
    }
    Ok(())
}

#[test]
fn dedicated_fuzz_project_does_not_enter_the_shared_plan() -> Result<()> {
    let mut fixture = Fixture::new()?;
    let policy = "[verification]\nfuzz-runner = 'dedicated'";
    fixture.add("native", policy)?;
    fixture.write(
        "native/fuzz/Cargo.toml",
        "[[bin]]\nname = 'native_reader'\npath = 'reader.rs'",
    )?;
    fixture.write("native/fuzz/reader.rs", "fn main() {}")?;
    let (plan, violations) = fixture.check();
    assert!(violations.is_empty(), "{violations:#?}");
    assert!(
        plan.fuzz.is_empty(),
        "the dedicated workflow owns native_reader"
    );

    fixture.add("missing", policy)?;
    fixture.add(
        "native",
        &format!("{policy}\nfuzz-targets = ['native_reader']"),
    )?;
    let (_, violations) = fixture.check();
    assert_violation(
        &violations,
        "native: fuzz-runner = \"dedicated\" cannot also list fuzz-targets",
    );
    assert_violation(
        &violations,
        "missing: fuzz-runner = \"dedicated\" requires fuzz/Cargo.toml",
    );
    Ok(())
}

#[test]
fn strict_lints_reject_missing_or_weak_settings_and_require_allow_unsafe() -> Result<()> {
    let mut fixture = Fixture::new()?;
    fixture.add("strict", "allow-unsafe = true\nunsafe-lints = 'strict'")?;
    fixture.add("safe", "unsafe-lints = 'strict'")?.lints = toml::from_str(
        r#"
        [rust]
        unsafe_op_in_unsafe_fn = "forbid"
        [clippy]
        multiple_unsafe_ops_per_block = { level = "deny", priority = 1 }
        "#,
    )?;
    let (_, violations) = fixture.check();
    for message in [
        "strict: unsafe-lints = \"strict\" requires [lints.rust] unsafe_op_in_unsafe_fn",
        "strict: unsafe-lints = \"strict\" requires [lints.clippy] multiple_unsafe_ops_per_block",
        "safe: unsafe-lints = \"strict\" requires allow-unsafe = true",
    ] {
        assert_violation(&violations, message);
    }
    assert_eq!(violations.len(), 3, "{violations:#?}");
    let strict = fixture
        .workspace
        .crates
        .get_mut("strict")
        .context("strict crate missing")?;
    strict.lints.rust.insert(
        "unsafe_op_in_unsafe_fn".to_owned(),
        LintSetting::Level(LintLevel::Warn),
    );
    strict.lints.clippy.insert(
        "multiple_unsafe_ops_per_block".to_owned(),
        LintSetting::Level(LintLevel::Deny),
    );
    let (_, violations) = fixture.check();
    assert_violation(
        &violations,
        "strict: unsafe-lints = \"strict\" requires [lints.rust]",
    );
    assert_eq!(violations.len(), 2, "{violations:#?}");
    Ok(())
}

fn loom(kind: &'static str, target: Option<&str>) -> DepEdge {
    DepEdge {
        package: "loom".to_owned(),
        alias: Some("concurrency".to_owned()),
        optional: false,
        kind,
        target: target.map(str::to_owned),
    }
}

#[test]
fn loom_must_not_be_available_outside_its_cfg() -> Result<()> {
    let mut fixture = Fixture::new()?;
    fixture.add("unscoped", "")?.dependencies = vec![loom("dev", None)];
    fixture.add("unrelated", "")?.dependencies = vec![loom("normal", Some("cfg(unix)"))];
    fixture.add("build-only", "")?.dependencies = vec![loom("build", Some("cfg(loom)"))];
    let (_, violations) = fixture.check();
    for name in ["unscoped", "unrelated", "build-only"] {
        assert_violation(&violations, &format!("{name}: loom must be"));
    }
    Ok(())
}

#[test]
fn loom_plan_lists_only_scoped_dependencies_in_package_order() -> Result<()> {
    let mut fixture = Fixture::new()?;
    fixture.add("zeta", "")?.dependencies = vec![loom("dev", Some("cfg(loom)"))];
    fixture.add("beta", "")?;
    fixture.add("alpha", "")?.dependencies = vec![loom("normal", Some("cfg(loom)"))];
    let (plan, violations) = fixture.check();
    assert!(violations.is_empty(), "{violations:#?}");
    assert_eq!(
        serde_json::to_value(plan)?,
        json!({
            "schema": 1,
            "fuzz": [],
            "loom": ["alpha", "zeta"],
        })
    );
    Ok(())
}
