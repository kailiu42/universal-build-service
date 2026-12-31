use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Matrix, read_json};

const VECTORS: &str = include_str!("../../../e2e/check/contract/rules.txt");
const PROJECT: &str = "/ui-api/v1/projects/{project}";
const OPENAPI_KINDS: [&str; 5] = ["build", "publish", "useforbuild", "debuginfo", "check"];
const XML_KINDS: [&str; 5] = ["build", "publish", "debuginfo", "useforbuild", "check"];

#[derive(Deserialize, PartialEq, Debug)]
struct Reply {
    status: u16,
    etag: Option<String>,
    content_type: Option<String>,
    body: String,
}

impl Reply {
    fn ok(&self) -> Result<()> {
        ensure!(self.status == 200, "expected HTTP 200, got {}", self.status);
        Ok(())
    }

    fn tag(&self) -> Result<&str> {
        let tag = self.etag.as_deref().context("missing ETag")?;
        ensure!(
            tag.strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .is_some_and(|s| !s.is_empty() && !s.contains('"')),
            "not a strong ETag"
        );
        Ok(tag)
    }

    fn json(&self) -> Result<Value> {
        serde_json::from_str(&self.body).context("invalid response JSON")
    }

    fn problem(&self, status: u16, code: Option<&str>) -> Result<()> {
        ensure!(
            self.status == status,
            "expected HTTP {status}, got {}",
            self.status
        );
        ensure!(
            self.content_type.as_deref() == Some("application/problem+json"),
            "expected problem+json"
        );
        let body = self.json()?;
        ensure!(body["status"] == status, "incorrect problem status");
        if let Some(code) = code {
            ensure!(body["code"] == code, "expected problem code {code}");
        }
        Ok(())
    }
}

#[derive(Deserialize, PartialEq, Debug)]
struct StoredRule {
    position: u32,
    rule: Value,
}

#[derive(Deserialize, PartialEq, Debug)]
struct Snapshot {
    xml: Reply,
    flags: Reply,
    pg: Vec<StoredRule>,
}

impl Snapshot {
    fn verify(&self, root: &str, expected: &Value) -> Result<()> {
        self.xml.ok()?;
        self.flags.ok()?;
        ensure!(
            self.xml.tag()? == self.flags.tag()?,
            "XML/JSON ETags differ"
        );
        ensure!(
            self.flags.json()? == json!({"flags": expected}),
            "unexpected JSON flags"
        );
        ensure!(
            xml_flags(&self.xml.body, root)? == *expected,
            "unexpected XML flags or order"
        );
        verify_stored(&self.pg, expected)
    }
}

fn verify_stored(stored: &[StoredRule], expected: &Value) -> Result<()> {
    ensure!(
        stored
            .iter()
            .map(|row| &row.rule)
            .eq(expected.as_array().context("expected flags array")?),
        "unexpected stored flags or order"
    );
    ensure!(
        stored.windows(2).all(|pair| {
            pair[0].rule["kind"] != pair[1].rule["kind"] || pair[0].position < pair[1].position
        }),
        "stored flag positions do not preserve within-kind order"
    );
    Ok(())
}

fn xml_flags(body: &str, root: &str) -> Result<Value> {
    let doc = roxmltree::Document::parse(body)?;
    let element = doc.root_element();
    ensure!(element.has_tag_name(root), "unexpected metadata XML root");
    let mut seen = BTreeSet::new();
    let mut flags = Vec::new();
    for node in element.children().filter(roxmltree::Node::is_element) {
        let name = node.tag_name().name();
        if root != "check" && !XML_KINDS.contains(&name) {
            continue;
        }
        let kind = if root == "check" { root } else { name };
        let rules = if root == "check" {
            vec![node]
        } else {
            ensure!(seen.insert(name), "duplicate XML flag section {name}");
            node.children()
                .filter(roxmltree::Node::is_element)
                .collect()
        };
        for rule in rules {
            let state = rule.tag_name().name();
            ensure!(
                matches!(state, "enable" | "disable"),
                "unexpected XML rule {state}"
            );
            ensure!(
                rule.attributes()
                    .all(|attr| matches!(attr.name(), "repository" | "arch"))
                    && !rule.children().any(|child| child.is_element()),
                "unexpected XML rule attributes or children"
            );
            flags.push(json!({"kind":kind,"state":state,
                "repository":rule.attribute("repository"),"arch":rule.attribute("arch")}));
        }
    }
    Ok(Value::Array(flags))
}

fn rule(code: &str) -> Result<(&'static str, Option<&'static str>, Option<&'static str>)> {
    let state = match code.as_bytes().first() {
        Some(b'e') => "enable",
        Some(b'd') => "disable",
        _ => bail!("bad fixture rule {code}"),
    };
    let (repository, arch) = match code.as_bytes().get(1..) {
        Some(b"g") => (None, None),
        Some(b"r") => (Some("zeta"), None),
        Some(b"a") => (None, Some("x86_64")),
        Some(b"t") => (Some("zeta"), Some("x86_64")),
        _ => bail!("bad fixture scope {code}"),
    };
    Ok((state, repository, arch))
}

fn flags(codes: &str) -> Result<Value> {
    if codes == "-" {
        return Ok(json!([]));
    }
    codes
        .split(',')
        .map(|code| {
            let (state, repository, arch) = rule(code)?;
            Ok(json!({"kind":"check","state":state,"repository":repository,"arch":arch}))
        })
        .collect::<Result<Vec<_>>>()
        .map(Value::Array)
}

fn resolve_fixture(code: &str) -> Result<Value> {
    let source = match code.as_bytes().first() {
        Some(b'p') => "project",
        Some(b'k') => "package",
        Some(b'n') => "default",
        _ => bail!("bad fixture source {code}"),
    };
    let (state, repository, arch) = rule(&code[1..])?;
    Ok(json!({"state":state,"source":source,"repository":repository,"arch":arch}))
}

#[derive(Deserialize)]
struct Command {
    status: i32,
    stdout: String,
}

impl Command {
    fn success(&self) -> Result<()> {
        ensure!(self.status == 0, "command exited with {}", self.status);
        Ok(())
    }
}

fn ubsc_effective(command: &Command, expected: &Value) -> Result<()> {
    command.success()?;
    let scope = match (expected["repository"].as_str(), expected["arch"].as_str()) {
        (Some(repo), Some(arch)) => format!("repo={repo} arch={arch}"),
        (Some(repo), None) => format!("repo={repo}"),
        (None, Some(arch)) => format!("arch={arch}"),
        (None, None) => "global".to_owned(),
    };
    let expected = format!(
        "effective: {} ({}, {scope})",
        expected["state"].as_str().context("fixture state")?,
        expected["source"].as_str().context("fixture source")?
    );
    let mut reported = command
        .stdout
        .lines()
        .filter(|line| line.starts_with("effective:"));
    ensure!(
        reported.next() == Some(expected.as_str()) && reported.next().is_none(),
        "unexpected ubsc resolution, expected {expected}"
    );
    Ok(())
}

#[derive(Deserialize)]
struct Vector {
    id: String,
    project_name: String,
    package_name: String,
    repository: String,
    arch: String,
    project: Snapshot,
    package: Snapshot,
    baseline: Reply,
    ubsc: Command,
    head: Reply,
    job_floor: u64,
    job: FrozenJob,
    browser: VectorBrowser,
    before_removal: Option<Snapshot>,
}

#[derive(Deserialize)]
struct FrozenJob {
    id: u64,
    project: String,
    package: String,
    repository: String,
    arch: String,
    rev: String,
    srcmd5: String,
    buildinfo: String,
}

#[derive(Deserialize)]
struct VectorBrowser {
    id: String,
    repository: String,
    arch: String,
    project: BrowserCell,
    package: BrowserCell,
}

#[derive(Deserialize)]
struct BrowserCell {
    path: String,
    effective: String,
}

#[derive(Deserialize)]
struct RawConflict {
    id: String,
    repository: String,
    arch: String,
    project_xml: String,
    package_xml: String,
    reads: Vec<String>,
    ubsc: Command,
}

fn baseline(response: &Reply) -> Result<Value> {
    response.ok()?;
    let value = response.json()?;
    ensure!(
        value["version"]
            .as_str()
            .is_some_and(|version| !version.is_empty()),
        "missing project baseline version"
    );
    Ok(value)
}

fn target_pair(target: &str) -> Result<(&'static str, &'static str)> {
    match target {
        "z/x" => Ok(("zeta", "x86_64")),
        "a/y" => Ok(("alpha", "aarch64")),
        _ => bail!("unknown rule vector target: {target}"),
    }
}

fn browser_cell(cell: &BrowserCell, path: &str, expected: &Value) -> Result<()> {
    let state = match expected["state"].as_str() {
        Some("enable") => "Enabled",
        Some("disable") => "Disabled",
        _ => bail!("bad fixture state"),
    };
    let scope = match (expected["repository"].as_str(), expected["arch"].as_str()) {
        (Some(repo), Some(arch)) => format!("{repo} / {arch}"),
        (Some(repo), None) => format!("Repository {repo}"),
        (None, Some(arch)) => format!("Architecture {arch}"),
        (None, None) => "All".to_owned(),
    };
    let source = match expected["source"].as_str() {
        Some("project") => format!("Project · {scope}"),
        Some("package") => format!("Package · {scope}"),
        Some("default") => "Default".to_owned(),
        _ => bail!("bad fixture source"),
    };
    let rendered = format!("Final: {state} ({source})");
    ensure!(
        cell.path == path && cell.effective == rendered,
        "wrong browser route, Check value or source: expected {path} {rendered}"
    );
    Ok(())
}

fn verify_frozen(observation: &Vector, expected: &Value) -> Result<()> {
    let job = &observation.job;
    ensure!(
        job.id > observation.job_floor
            && job.project == observation.project_name
            && job.package == observation.package_name
            && job.repository == observation.repository
            && job.arch == observation.arch,
        "not a fresh frozen job for the vector's declared target"
    );
    observation.head.ok()?;
    let head = roxmltree::Document::parse(&observation.head.body)?;
    let head = head.root_element();
    ensure!(
        head.has_tag_name("directory")
            && head.attribute("rev") == Some(job.rev.as_str())
            && head.attribute("srcmd5") == Some(job.srcmd5.as_str())
            && job.rev == "1"
            && job.srcmd5.len() == 32
            && job.srcmd5.bytes().all(|b| b.is_ascii_hexdigit())
            && head
                .children()
                .any(|node| node.has_tag_name("entry")
                    && node.attribute("name") == Some("probe.spec")),
        "frozen job does not use the committed probe source revision"
    );
    let info = roxmltree::Document::parse(&job.buildinfo)?;
    let info = info.root_element();
    ensure!(
        info.has_tag_name("buildinfo")
            && info.attribute("project") == Some(job.project.as_str())
            && info.attribute("repository") == Some(job.repository.as_str())
            && info.attribute("package") == Some(job.package.as_str()),
        "frozen buildinfo identifies a different job target"
    );
    let check = if expected["state"] == "enable" {
        "1"
    } else {
        "0"
    };
    for (tag, value) in [
        ("arch", job.arch.as_str()),
        ("rev", job.rev.as_str()),
        ("srcmd5", job.srcmd5.as_str()),
        ("file", "probe.spec"),
        ("check", check),
    ] {
        let mut nodes = info.children().filter(|node| node.has_tag_name(tag));
        ensure!(
            nodes.next().and_then(|node| node.text()) == Some(value) && nodes.next().is_none(),
            "unexpected frozen buildinfo {tag}: expected {value}"
        );
    }
    Ok(())
}

fn verify_vector(observation: &Vector, fixture: &[&str; 6]) -> Result<()> {
    let [id, target, project, package, inherited, effective] = *fixture;
    let (repo, arch) = target_pair(target)?;
    let browser = &observation.browser;
    ensure!(
        observation.id == id
            && browser.id == id
            && observation.repository == repo
            && observation.arch == arch
            && browser.repository == repo
            && browser.arch == arch
            && observation.project_name.starts_with("QA-Check-")
            && observation.project_name.ends_with(&format!("-vector-{id}"))
            && observation.package_name == "probe",
        "wrong rule vector or target: expected {id} on {repo}/{arch}"
    );
    observation.project.verify("project", &flags(project)?)?;
    observation.package.verify("package", &flags(package)?)?;
    if id == "package-remove-project-fallback" {
        let before = observation
            .before_removal
            .as_ref()
            .context("missing package override before removal")?;
        before.verify("package", &flags("eg")?)?;
        ensure!(
            before.xml.tag()? != observation.package.xml.tag()?,
            "package rule removal did not advance the ETag"
        );
    }
    let p = &observation.project_name;
    let k = &observation.package_name;
    let project_xml = roxmltree::Document::parse(&observation.project.xml.body)?;
    let package_xml = roxmltree::Document::parse(&observation.package.xml.body)?;
    ensure!(
        project_xml.root_element().attribute("name") == Some(p.as_str())
            && package_xml.root_element().attribute("project") == Some(p.as_str())
            && package_xml.root_element().attribute("name") == Some(k.as_str()),
        "metadata XML is not for the vector's project and package"
    );
    let value = baseline(&observation.baseline)?;
    let targets = value["targets"].as_array().context("baseline targets")?;
    let target_order: Vec<_> = targets
        .iter()
        .map(|t| (t["repository"].as_str(), t["arch"].as_str()))
        .collect();
    ensure!(
        target_order
            == [
                (Some("zeta"), Some("x86_64")),
                (Some("alpha"), Some("aarch64"))
            ],
        "baseline lost or reordered declared targets"
    );
    let index = usize::from(target == "a/y");
    let inherited = resolve_fixture(inherited)?;
    let effective = resolve_fixture(effective)?;
    ensure!(
        targets[index]["check"] == inherited,
        "incorrect project provenance"
    );
    if id.starts_with("maintenance-") {
        let config = json!({"state":"enable","source":"config","repository":null,"arch":null});
        ensure!(
            targets[index]["debuginfo"] == config,
            "maintenance control did not read the effective prjconf"
        );
        ensure!(
            project_xml.root_element().attribute("kind") == Some("maintenance"),
            "not a maintenance project"
        );
    }
    verify_frozen(observation, &effective)?;
    browser_cell(
        &browser.project,
        &format!("/repositories/{p}#flags"),
        &inherited,
    )?;
    browser_cell(
        &browser.package,
        &format!("/package/flags/{p}/{k}"),
        &effective,
    )?;
    ubsc_effective(&observation.ubsc, &effective)
}

#[derive(Deserialize)]
struct Rejection {
    response: Reply,
    after: Snapshot,
}

#[derive(Deserialize)]
struct Edit {
    scope: String,
    initial: Snapshot,
    roles_write: Reply,
    stale: Rejection,
    roles_after: Snapshot,
    flags_write: Reply,
    current: Snapshot,
    roles_read: Reply,
    stale_roles: Reply,
    invalid_xml: Rejection,
    reverse_duplicate_xml: Rejection,
    invalid_json: Rejection,
    unauthorized: Rejection,
    csrf: Rejection,
    omitted_schema: Rejection,
    unchanged_without_schema: Reply,
    missing_match: Rejection,
    locked_before: Snapshot,
    locked: Rejection,
    cleared: Snapshot,
    before_unconditioned: Snapshot,
    unconditioned: Snapshot,
    ubsc_set: Command,
    ubsc_meta: Command,
    ubsc_after: Snapshot,
    ubsc_unset: Command,
    ubsc_cleared: Snapshot,
}

fn verify_edit(edit: &Edit, scope: &str, maintainer: &str, reader: &str) -> Result<()> {
    ensure!(edit.scope == scope, "expected {scope} edit evidence");
    let build = json!({"kind":"build","state":"disable","repository":"zeta","arch":null});
    let build_only = json!([build]);
    let enabled = flags("dt,ea")?;
    let combined = json!([build, enabled[0], enabled[1]]);
    edit.initial.verify(scope, &build_only)?;
    edit.roles_write.ok()?;
    edit.roles_after.verify(scope, &build_only)?;
    let roles = json!({"users":[{"login":maintainer,"role":"maintainer"},
        {"login":reader,"role":"reader"}],"groups":[]});
    ensure!(
        edit.roles_write.json()? == roles,
        "noncanonical role ordering"
    );
    ensure!(
        edit.initial.xml.tag()? != edit.roles_after.xml.tag()?
            && edit.roles_after.xml.tag()? == edit.roles_write.tag()?,
        "role edit did not advance the shared ETag"
    );
    edit.flags_write.ok()?;
    edit.current.verify(scope, &combined)?;
    edit.roles_read.ok()?;
    ensure!(
        edit.current.xml.tag()? != edit.roles_after.xml.tag()?
            && edit.current.xml.tag()? == edit.flags_write.tag()?
            && edit.current.xml.tag()? == edit.roles_read.tag()?
            && edit.flags_write.json()? == edit.current.flags.json()?
            && edit.roles_read.json()? == roles,
        "flags write lost a role or failed to update its tag"
    );
    let xml = roxmltree::Document::parse(&edit.current.xml.body)?;
    let bindings: Vec<_> = xml
        .root_element()
        .children()
        .filter(|node| node.has_tag_name("person"))
        .map(|node| (node.attribute("userid"), node.attribute("role")))
        .collect();
    ensure!(
        bindings
            == [
                (Some(maintainer), Some("maintainer")),
                (Some(reader), Some("reader"))
            ],
        "XML role preservation/order differs"
    );

    edit.stale_roles.problem(412, Some("precondition_failed"))?;
    edit.unchanged_without_schema.ok()?;
    ensure!(
        edit.unchanged_without_schema.tag()? == edit.current.xml.tag()?
            && edit.unchanged_without_schema.json()? == edit.current.flags.json()?,
        "no-op without a schema header changed document"
    );
    let denied = match scope {
        "project" => "change_project_no_permission",
        "package" => "update_project_not_authorized",
        _ => bail!("unexpected edit scope {scope}"),
    };
    for (rejection, unchanged, status, code) in [
        (
            &edit.stale,
            &edit.roles_after,
            412,
            Some("precondition_failed"),
        ),
        (&edit.invalid_json, &edit.current, 400, None),
        (&edit.unauthorized, &edit.current, 403, Some(denied)),
        (&edit.csrf, &edit.current, 403, Some("csrf_failed")),
        (
            &edit.omitted_schema,
            &edit.current,
            409,
            Some("flag_schema_outdated"),
        ),
        (
            &edit.missing_match,
            &edit.current,
            428,
            Some("precondition_required"),
        ),
        (&edit.locked, &edit.locked_before, 403, Some(denied)),
    ] {
        rejection.response.problem(status, code)?;
        if status == 412 {
            ensure!(
                rejection.response.tag()? == unchanged.xml.tag()?,
                "wrong stale ETag"
            );
        }
        ensure!(
            &rejection.after == unchanged,
            "HTTP {status} rejection modified metadata"
        );
    }
    for invalid in [&edit.invalid_xml, &edit.reverse_duplicate_xml] {
        ensure!(
            invalid.response.status == 400 && invalid.after == edit.current,
            "conflicting XML scopes were accepted or not rejected atomically"
        );
        let problem = roxmltree::Document::parse(&invalid.response.body)?;
        ensure!(
            problem.root_element().has_tag_name("status")
                && problem.root_element().attribute("code") == Some("validation_failed"),
            "XML duplicate was not rejected as invalid metadata"
        );
    }
    edit.locked_before.verify(scope, &combined)?;
    let xml = roxmltree::Document::parse(&edit.locked_before.xml.body)?;
    ensure!(
        xml.root_element()
            .children()
            .any(|node| node.has_tag_name("lock")
                && node.children().any(|child| child.has_tag_name("enable"))),
        "not locked"
    );
    edit.cleared.verify(scope, &build_only)?;
    edit.ubsc_set.success()?;
    edit.ubsc_meta.success()?;
    let set = flags("dt")?;
    let cli_flags = json!([build, set[0]]);
    edit.ubsc_after.verify(scope, &cli_flags)?;
    ensure!(
        xml_flags(&edit.ubsc_meta.stdout, scope)? == cli_flags,
        "ubsc meta failed to read the check rule"
    );
    edit.ubsc_unset.success()?;
    edit.ubsc_cleared.verify(scope, &build_only)?;
    edit.before_unconditioned.verify(scope, &combined)?;
    edit.unconditioned.verify(scope, &build_only)?;
    ensure!(
        edit.before_unconditioned.xml.tag()? != edit.unconditioned.xml.tag()?,
        "unconditional XML replacement did not change the tag"
    );
    Ok(())
}

#[derive(Deserialize)]
struct Combo {
    names: [String; 2],
    layer: String,
    layer_package: String,
    layer_before: Reply,
    layer_after: Reply,
    origins: [Value; 2],
    before: [Snapshot; 2],
    after_first: [Snapshot; 2],
    after_second: [Snapshot; 2],
    rejected: [Snapshot; 2],
    after_clear: [Snapshot; 2],
    stale: Reply,
    missing: Reply,
}

fn verify_combo(combo: &Combo) -> Result<()> {
    ensure!(
        combo.names[0] != combo.names[1] && combo.names.iter().all(|name| !name.is_empty()),
        "expected two distinct compositions"
    );
    ensure!(
        combo.origins[0] == combo.origins[1]
            && combo.origins[0]
                .as_array()
                .is_some_and(|origin| origin.len() == 3
                    && origin
                        .iter()
                        .all(|item| item.as_str().is_some_and(|s| !s.is_empty()))),
        "compositions do not share the same Layer origin"
    );
    combo.layer_before.ok()?;
    ensure!(
        combo.layer_before.tag()? == combo.layer_after.tag()?
            && combo.layer_before == combo.layer_after,
        "composition rule write changed Layer metadata"
    );
    let layer_xml = roxmltree::Document::parse(&combo.layer_before.body)?;
    ensure!(
        layer_xml.root_element().has_tag_name("package")
            && layer_xml.root_element().attribute("project") == Some(combo.layer.as_str())
            && layer_xml.root_element().attribute("name") == Some(combo.layer_package.as_str())
            && combo.origins[0][0] == combo.layer,
        "Layer metadata witness is not the planned Layer origin"
    );
    let empty = flags("-")?;
    let off = flags("dg")?;
    let on = flags("eg")?;
    for (stage, expected) in [
        (&combo.before, [&empty, &empty]),
        (&combo.after_first, [&off, &empty]),
        (&combo.after_second, [&off, &on]),
        (&combo.after_clear, [&empty, &on]),
    ] {
        for (saved, expected) in stage.iter().zip(expected) {
            saved.verify("check", expected)?;
        }
    }
    ensure!(
        combo.before[1] == combo.after_first[1]
            && combo.after_first[0] == combo.after_second[0]
            && combo.after_second[1] == combo.after_clear[1],
        "composition ETag changed across sibling write"
    );
    ensure!(
        combo.before[0].xml.tag()? != combo.after_first[0].xml.tag()?
            && combo.before[1].xml.tag()? != combo.after_second[1].xml.tag()?,
        "composition ETag did not track its rules"
    );
    combo.stale.problem(412, Some("precondition_failed"))?;
    combo.missing.problem(428, Some("precondition_required"))?;
    ensure!(
        combo.stale.tag()? == combo.after_second[0].xml.tag()?,
        "wrong composition stale tag"
    );
    ensure!(
        combo.rejected == combo.after_second,
        "rejected composition write modified metadata"
    );
    Ok(())
}

#[derive(Deserialize)]
struct BrowserWrite {
    path: String,
    status: u16,
    if_match: String,
    schema: String,
    flags: Value,
}

#[derive(Deserialize)]
struct Browser {
    project: String,
    package: String,
    other_package: String,
    repo: String,
    arch: String,
    horizontal_overflow: bool,
    project_write: BrowserWrite,
    baseline_write: BrowserWrite,
    package_write: BrowserWrite,
    competing_write: BrowserWrite,
    stale_write: BrowserWrite,
    project_final: String,
    stale_draft: String,
    reloaded_final: String,
    switched_final: String,
    unconfirmed_puts: usize,
    baseline_before: Reply,
    baseline_after: Reply,
    package_before: Reply,
    package_after: Reply,
}

fn verify_browser(ui: &Browser) -> Result<()> {
    let before = baseline(&ui.baseline_before)?;
    let after = baseline(&ui.baseline_after)?;
    let check = |value: &Value| -> Result<Value> {
        let target = value["targets"]
            .as_array()
            .context("browser baseline targets")?
            .iter()
            .find(|entry| entry["repository"] == ui.repo && entry["arch"] == ui.arch)
            .context("browser target was missing from baseline")?;
        Ok(target["check"].clone())
    };
    let exact = |state| json!({"kind":"check","state":state,"repository":ui.repo,"arch":ui.arch});
    let inherited =
        |state| json!({"state":state,"source":"project","repository":ui.repo,"arch":ui.arch});
    ensure!(
        before["version"] != after["version"]
            && check(&before)? == inherited("disable")
            && check(&after)? == inherited("enable"),
        "baseline did not track changed project check rule"
    );
    ui.package_before.ok()?;
    ensure!(
        ui.package_before.tag()? == ui.package_after.tag()?
            && ui.package_before == ui.package_after,
        "project-only change modified the package document or ETag"
    );
    ensure!(
        ui.horizontal_overflow && ui.unconfirmed_puts == 0,
        "browser layout or confirmation failed"
    );
    ensure!(
        ui.package != ui.other_package && !ui.other_package.is_empty(),
        "need a distinct sibling package"
    );
    let project_path = format!("/ui-api/v1/projects/{}/flags", ui.project);
    let package_path = format!(
        "/ui-api/v1/projects/{}/packages/{}/flags",
        ui.project, ui.package
    );
    for (write, path, status, expect) in [
        (
            &ui.project_write,
            &project_path,
            200,
            json!([exact("disable")]),
        ),
        (
            &ui.baseline_write,
            &project_path,
            200,
            json!([exact("enable")]),
        ),
        (&ui.package_write, &package_path, 200, flags("dg")?),
        (&ui.competing_write, &package_path, 200, flags("eg")?),
        (&ui.stale_write, &package_path, 412, flags("-")?),
    ] {
        ensure!(
            write.path == *path
                && write.status == status
                && write.schema == "2"
                && write.flags == expect
                && write.if_match.starts_with('"')
                && write.if_match.ends_with('"'),
            "unexpected browser save request for {path}"
        );
    }
    ensure!(
        ui.package_write.if_match == ui.package_before.tag()?
            && ui.competing_write.if_match == ui.stale_write.if_match
            && ui.competing_write.if_match != ui.package_write.if_match
            && ui.project_write.if_match != ui.baseline_write.if_match,
        "browser save used wrong validators"
    );
    ensure!(
        ui.project_final.contains(&format!(
            "Final: Disabled (Project · {} / {})",
            ui.repo, ui.arch
        )) && ui.stale_draft == "inherit"
            && ui.reloaded_final.contains("Final: Enabled (Package · All)")
            && ui.switched_final.contains(&format!(
                "Final: Enabled (Project · {} / {})",
                ui.repo, ui.arch
            )),
        "browser projection, draft, or sibling inheritance differed"
    );
    Ok(())
}

fn verify_openapi(openapi: &Value) -> Result<()> {
    ensure!(
        openapi.pointer("/components/schemas/BuildFlag/enum") == Some(&json!(OPENAPI_KINDS)),
        "unexpected flag OpenAPI enum"
    );
    for (path, get, put, schema_header) in [
        (
            format!("{PROJECT}/flags"),
            "getProjectFlags",
            "putProjectFlags",
            true,
        ),
        (
            format!("{PROJECT}/packages/{{package}}/flags"),
            "getPackageFlags",
            "putPackageFlags",
            true,
        ),
        (
            format!("{PROJECT}/yocto/packages/{{package}}/flags"),
            "getYoctoPackageFlags",
            "putYoctoPackageFlags",
            false,
        ),
    ] {
        let route = &openapi["paths"][path.as_str()];
        ensure!(
            route["get"]["operationId"] == get && route["put"]["operationId"] == put,
            "unexpected flag operation ID for {path}"
        );
        let put = &route["put"];
        let schema = put["parameters"]
            .as_array()
            .with_context(|| format!("missing PUT parameters for {path}"))?
            .iter()
            .find(|param| param["name"] == "X-UBS-Flags-Schema");
        ensure!(
            if schema_header {
                schema.is_some_and(|param| param["in"] == "header" && param["required"] != true)
            } else {
                schema.is_none()
            },
            "unexpected flags schema negotiation for {path}"
        );
        for status in ["412", "428"] {
            ensure!(
                put["responses"][status]["content"]["application/problem+json"].is_object(),
                "missing OpenAPI error {status} for {path}"
            );
        }
        if schema_header {
            let conflict = &put["responses"]["409"];
            ensure!(
                conflict["content"]["application/problem+json"]["schema"]["$ref"]
                    == "#/components/schemas/Problem"
                    && conflict["description"]
                        .as_str()
                        .is_some_and(|description| description.contains("flag_schema_outdated")),
                "missing OpenAPI schema conflict for {path}"
            );
        }
        ensure!(
            put["responses"]["412"]["headers"]["ETag"].is_object(),
            "missing conflict validator for {path}"
        );
    }
    let target = &openapi["components"]["schemas"]["ProjectFlagTarget"];
    ensure!(
        openapi["paths"][format!("{PROJECT}/flag-baseline")]["get"]["operationId"]
            == "getProjectFlagBaseline"
            && target["properties"]["check"]["$ref"] == "#/components/schemas/InheritedFlag"
            && target["required"]
                .as_array()
                .is_some_and(|fields| fields.iter().any(|field| field == "check")),
        "missing Check baseline OpenAPI"
    );
    Ok(())
}

fn catalog_actions(tool: &Value) -> Result<BTreeMap<&str, &Value>> {
    let input = &tool["inputSchema"];
    let mut actions = BTreeMap::new();
    for variant in input["oneOf"].as_array().context("MCP action schemas")? {
        let action = variant["properties"]["action"]["const"]
            .as_str()
            .context("MCP action schema name")?;
        ensure!(
            actions.insert(action, variant).is_none(),
            "duplicate MCP action schema {action}"
        );
    }
    let mut advertised = BTreeSet::new();
    for action in input["properties"]["action"]["enum"]
        .as_array()
        .context("MCP tool action enum")?
    {
        let action = action.as_str().context("MCP action name")?;
        ensure!(advertised.insert(action), "duplicate MCP action {action}");
    }
    ensure!(
        !advertised.is_empty() && advertised.into_iter().eq(actions.keys().copied()),
        "MCP action enum does not match its action schemas"
    );
    Ok(actions)
}

fn catalog(tools: &[Value], writable: bool) -> Result<BTreeMap<&str, &Value>> {
    let mut inventory = BTreeMap::new();
    for tool in tools {
        let name = tool["name"].as_str().context("MCP tool name")?;
        let read_only = tool["annotations"]["readOnlyHint"]
            .as_bool()
            .context("MCP tool missing read-only annotation")?;
        ensure!(
            (read_only && name.ends_with("_read"))
                || (writable
                    && ((!read_only && name.ends_with("_write"))
                        || (read_only && name == "ubs_build_evaluate"))),
            "MCP tool {name} has an invalid audience or annotation"
        );
        ensure!(
            inventory.insert(name, tool).is_none(),
            "duplicate MCP tool {name}"
        );
        catalog_actions(tool).with_context(|| format!("MCP tool {name}"))?;
    }
    Ok(inventory)
}

fn verify_catalogs(read_only: &[Value], read_write: &[Value]) -> Result<()> {
    let ro = catalog(read_only, false)?;
    let rw = catalog(read_write, true)?;
    let rw_reads = rw.iter().filter(|(name, _)| name.ends_with("_read"));
    ensure!(
        ro.iter()
            .map(|(name, tool)| (name, &tool["inputSchema"]))
            .eq(rw_reads.map(|(name, tool)| (name, &tool["inputSchema"]))),
        "MCP read inventory or input schemas differ across audiences"
    );
    ensure!(
        ro.contains_key("ubs_project_read"),
        "missing MCP project reader"
    );
    let reads = catalog_actions(
        ro.get("ubs_meta_read")
            .context("missing MCP metadata reader")?,
    )?;
    for action in ["get_project_flags", "get_package_flags"] {
        ensure!(reads.contains_key(action), "MCP missing {action}");
    }
    let writes = catalog_actions(
        rw.get("ubs_meta_write")
            .context("missing MCP metadata writer")?,
    )?;
    for action in ["put_project_flags", "put_package_flags"] {
        let schema = writes
            .get(action)
            .with_context(|| format!("MCP missing {action}"))?;
        let required = schema["required"]
            .as_array()
            .with_context(|| format!("MCP {action} required fields"))?;
        ensure!(
            required.iter().any(|field| field == "if_match")
                && required.iter().any(|field| field == "body")
                && schema["properties"]["body"]["contentMediaType"] == "application/json",
            "MCP {action} does not describe a conditional JSON write"
        );
    }
    ensure!(
        !reads.contains_key("get_project_flag_baseline")
            && !reads.contains_key("get_yocto_package_flags")
            && !writes.contains_key("put_yocto_package_flags"),
        "UI-only Check operations appeared in the MCP metadata tools"
    );
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Evidence {
    maintainer: String,
    reader: String,
    vectors: Vec<Vector>,
    raw_conflicts: Vec<RawConflict>,
    edits: [Edit; 2],
    combo: Combo,
    browser: Browser,
    openapi: Value,
    mcp_ro: Vec<Value>,
    mcp_rw: Vec<Value>,
}

fn fixtures(raw: bool) -> Result<Vec<[&'static str; 6]>> {
    VECTORS
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#') && !line.is_empty())
        .filter_map(|line| match (raw, line.strip_prefix("@raw ")) {
            (true, Some(row)) => Some(row),
            (false, None) => Some(line),
            _ => None,
        })
        .map(|line| {
            line.split_ascii_whitespace()
                .collect::<Vec<_>>()
                .try_into()
                .map_err(|_| anyhow::anyhow!("invalid rule fixture: {line}"))
        })
        .collect()
}

fn verify_vectors(vectors: &[Vector], conflicts: &[RawConflict]) -> Result<()> {
    let live = fixtures(false)?;
    ensure!(live.len() == vectors.len(), "missing or extra rule vectors");
    let mut job_ids = BTreeSet::new();
    for (observation, fixture) in vectors.iter().zip(&live) {
        verify_vector(observation, fixture)
            .with_context(|| format!("rule vector {}", fixture[0]))?;
        ensure!(job_ids.insert(observation.job.id), "reused frozen job ID");
    }
    let raw = fixtures(true)?;
    ensure!(
        raw.len() == conflicts.len(),
        "missing or extra raw conflicts"
    );
    for (observation, [id, target, project, package, _, effective]) in conflicts.iter().zip(raw) {
        let (repo, arch) = target_pair(target)?;
        let mut reads = vec![format!("/source/{id}/probe/_meta")];
        if package == "-" {
            reads.push(format!("/source/{id}/_meta"));
        }
        ensure!(
            observation.id == id
                && observation.repository == repo
                && observation.arch == arch
                && observation.reads == reads
                && xml_flags(&observation.project_xml, "project")? == flags(project)?
                && xml_flags(&observation.package_xml, "package")? == flags(package)?,
            "incorrect raw duplicate input or target for {id}"
        );
        ubsc_effective(&observation.ubsc, &resolve_fixture(effective)?)
            .with_context(|| format!("raw conflict {id}"))?;
    }
    Ok(())
}

pub(super) fn verify(root: &Path, _matrix: &Matrix) -> Result<()> {
    let evidence: Evidence = read_json(root, "contract.json")?;
    verify_vectors(&evidence.vectors, &evidence.raw_conflicts)?;
    ensure!(
        evidence.reader != evidence.maintainer
            && !evidence.reader.is_empty()
            && !evidence.maintainer.is_empty(),
        "need distinct actors"
    );
    for (edit, root) in evidence.edits.iter().zip(["project", "package"]) {
        verify_edit(edit, root, &evidence.maintainer, &evidence.reader)
            .with_context(|| format!("{root} metadata edits"))?;
    }
    verify_combo(&evidence.combo)?;
    verify_browser(&evidence.browser)?;
    verify_openapi(&evidence.openapi)?;
    verify_catalogs(&evidence.mcp_ro, &evidence.mcp_rw)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(body: &str, tag: &str) -> Value {
        json!({"status":200,"etag":format!("\"{tag}\""),"body":body})
    }

    fn metadata(element: &str, codes: &str, tag: &str) -> Result<Value> {
        use std::fmt::Write as _;
        let root = element
            .split_ascii_whitespace()
            .next()
            .context("XML root")?;
        let mut xml = format!("<{element}>");
        if codes != "-" {
            xml.push_str("<check>");
            for code in codes.split(',') {
                let (state, repo, arch) = rule(code)?;
                write!(xml, "<{state}")?;
                if let Some(repo) = repo {
                    write!(xml, " repository='{repo}'")?;
                }
                if let Some(arch) = arch {
                    write!(xml, " arch='{arch}'")?;
                }
                xml.push_str("/>");
            }
            xml.push_str("</check>");
        }
        write!(xml, "</{root}>")?;
        let flags = flags(codes)?;
        let rows = flags
            .as_array()
            .context("fixture flags")?
            .iter()
            .enumerate()
            .map(|(position, rule)| json!({"position":position,"rule":rule}))
            .collect::<Vec<_>>();
        Ok(json!({
            "xml":reply(&xml, tag),
            "flags":reply(&json!({"flags":flags}).to_string(),tag),
            "pg":rows
        }))
    }

    fn displays(code: &str) -> (String, String) {
        let (state, label) = if code.as_bytes()[1] == b'e' {
            ("enable", "Enabled")
        } else {
            ("disable", "Disabled")
        };
        let (cli_source, ui_source) = match code.as_bytes()[0] {
            b'p' => ("project", "Project"),
            b'k' => ("package", "Package"),
            _ => ("default", "Default"),
        };
        let (cli_scope, ui_scope) = match code.as_bytes()[2] {
            b'r' => ("repo=zeta", "Repository zeta"),
            b'a' => ("arch=x86_64", "Architecture x86_64"),
            b't' => ("repo=zeta arch=x86_64", "zeta / x86_64"),
            _ => ("global", "All"),
        };
        let ui_reason = if ui_source == "Default" {
            ui_source.to_owned()
        } else {
            format!("{ui_source} · {ui_scope}")
        };
        (
            format!("effective: {state} ({cli_source}, {cli_scope})\n"),
            format!("Final: {label} ({ui_reason})"),
        )
    }

    fn vector_record(
        [
            id,
            target,
            project_rules,
            package_rules,
            project_policy,
            package_policy,
        ]: [&str; 6],
        job: usize,
    ) -> Result<Value> {
        let (repo, arch) = target_pair(target)?;
        let name = format!("QA-Check-test-vector-{id}");
        let kind = if id.starts_with("maintenance-") {
            " kind='maintenance'"
        } else {
            ""
        };
        let package = format!("package project='{name}' name='probe'");
        let before_removal = if id == "package-remove-project-fallback" {
            metadata(&package, "eg", "before")?
        } else {
            Value::Null
        };
        let mut baseline = json!({"version":"tag","targets":[
            {"repository":"zeta","arch":"x86_64"},
            {"repository":"alpha","arch":"aarch64"}
        ]});
        let cell = &mut baseline["targets"][usize::from(target == "a/y")];
        cell["check"] = resolve_fixture(project_policy)?;
        cell["debuginfo"] =
            json!({"state":"enable","source":"config","repository":null,"arch":null});
        let (stdout, package_final) = displays(package_policy);
        let (_, project_final) = displays(project_policy);
        let digest = format!("{job:032x}");
        let bit = u8::from(package_policy.as_bytes()[1] == b'e');
        Ok(json!({
            "id":id, "project_name":name, "package_name":"probe", "repository":repo, "arch":arch,
            "project":metadata(&format!("project name='{name}'{kind}"),project_rules,"project")?,
            "package":metadata(&package,package_rules,"package")?,
            "before_removal":before_removal,
            "baseline":reply(&baseline.to_string(),"baseline"),
            "ubsc":{"status":0,"stdout":stdout},
            "head":reply(&format!("<directory rev='1' srcmd5='{digest}'><entry name='probe.spec'/></directory>"),"head"),
            "job_floor":job - 1,
            "job":{"id":job,"project":name,"package":"probe","repository":repo,"arch":arch,
                "rev":"1","srcmd5":digest,
                "buildinfo":format!("<buildinfo project='{name}' package='probe' repository='{repo}'><arch>{arch}</arch><rev>1</rev><srcmd5>{digest}</srcmd5><file>probe.spec</file><check>{bit}</check></buildinfo>")},
            "browser":{"id":id,"repository":repo,"arch":arch,
                "project":{"path":format!("/repositories/{name}#flags"),"effective":project_final},
                "package":{"path":format!("/package/flags/{name}/probe"),"effective":package_final}}
        }))
    }

    #[test]
    fn complete_vector_replay_rejects_stale_jobs_and_wrong_policy_or_provenance() -> Result<()> {
        let mut vectors = fixtures(false)?
            .into_iter()
            .enumerate()
            .map(|(i, fixture)| vector_record(fixture, i + 1))
            .collect::<Result<Vec<_>>>()?;
        let mut raw = fixtures(true)?
            .into_iter()
            .map(|[id, target, project, package, _, effective]| {
                let (repo, arch) = target_pair(target)?;
                let mut reads = vec![format!("/source/{id}/probe/_meta")];
                if package == "-" {
                    reads.push(format!("/source/{id}/_meta"));
                }
                Ok(json!({
                    "id":id,"repository":repo,"arch":arch,"reads":reads,
                    "project_xml":metadata("project",project,"raw")?["xml"]["body"],
                    "package_xml":metadata("package",package,"raw")?["xml"]["body"],
                    "ubsc":{"status":0,"stdout":displays(effective).0}
                }))
            })
            .collect::<Result<Vec<_>>>()?;
        let conflicts: Vec<RawConflict> = serde_json::from_value(json!(raw))?;
        let mut observations: Vec<Vector> = serde_json::from_value(json!(vectors))?;
        verify_vectors(&observations, &conflicts)?;

        let package_override = observations
            .iter()
            .position(|vector| vector.id == "package-global-enable")
            .context("package-global-enable fixture")?;
        let miss = observations
            .iter()
            .position(|vector| vector.id == "one-repo-miss")
            .context("one-repo-miss fixture")?;
        let vector = &mut vectors[package_override];
        let buildinfo = vector["job"]["buildinfo"].as_str().context("buildinfo")?;
        let wrong_bit = buildinfo.replace("<check>1</check>", "<check>0</check>");
        for (pointer, wrong, expected_error) in [
            ("/job/id", vector["job_floor"].clone(), "fresh frozen job"),
            ("/job/buildinfo", json!(wrong_bit), "frozen buildinfo check"),
            ("/job/rev", json!("2"), "committed probe source revision"),
            (
                "/browser/package/effective",
                json!("Final: Enabled (Project · All)"),
                "browser route",
            ),
        ] {
            let exact = vector.pointer_mut(pointer).context("mutation target")?;
            let saved = std::mem::replace(exact, wrong);
            observations[package_override] = serde_json::from_value(vector.clone())?;
            let error =
                verify_vectors(&observations, &conflicts).expect_err("accepted mismatched witness");
            assert!(format!("{error:#}").contains(expected_error));
            *vector.pointer_mut(pointer).context("mutation target")? = saved;
        }
        observations[package_override] = serde_json::from_value(vector.clone())?;
        observations[miss].browser.arch = "x86_64".to_owned();
        assert!(verify_vectors(&observations, &conflicts).is_err());
        observations[miss] = serde_json::from_value(vectors[miss].clone())?;

        raw[1]["project_xml"] = raw[0]["project_xml"].clone();
        let wrong_order = serde_json::from_value::<Vec<RawConflict>>(json!(raw))?;
        assert!(verify_vectors(&observations, &wrong_order).is_err());
        Ok(())
    }

    #[test]
    fn xml_preserves_rule_scope_order_and_rejects_unknown_attributes() -> Result<()> {
        let xml = r#"<package><check><disable repository="zeta" arch="x86_64"/><enable arch="x86_64"/></check></package>"#;
        assert_eq!(xml_flags(xml, "package")?, flags("dt,ea")?);
        assert_ne!(xml_flags(xml, "package")?, flags("ea,dt")?);
        assert!(xml_flags("<check><enable repo='a'/></check>", "check").is_err());
        Ok(())
    }

    #[test]
    fn wrong_owner_and_duplicate_ubsc_resolutions_are_rejected() -> Result<()> {
        let mut command = Command {
            status: 0,
            stdout: "effective: disable (project, global)\n".to_owned(),
        };
        let project = resolve_fixture("pdg")?;
        ubsc_effective(&command, &project)?;
        assert!(ubsc_effective(&command, &resolve_fixture("kdg")?).is_err());
        command
            .stdout
            .push_str("effective: disable (project, global)\n");
        assert!(ubsc_effective(&command, &project).is_err());
        Ok(())
    }

    #[test]
    fn catalog_rejects_actions_without_schemas_and_writes_on_read_only() -> Result<()> {
        let mut tool = json!({
            "name":"ubs_meta_write",
            "annotations":{"readOnlyHint":false},
            "inputSchema":{
                "properties":{"action":{"enum":["put_project_flags"]}},
                "oneOf":[{"properties":{"action":{"const":"put_project_flags"}}}]
            }
        });
        catalog(std::slice::from_ref(&tool), true)?;
        assert!(catalog(std::slice::from_ref(&tool), false).is_err());
        tool["inputSchema"]["properties"]["action"]["enum"] =
            json!(["put_project_flags", "set_check"]);
        assert!(catalog(&[tool], true).is_err());
        Ok(())
    }
}
