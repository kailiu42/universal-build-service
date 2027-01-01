use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::Read as _,
    path::Path,
    process::Command,
};

use anyhow::{Context, Result, ensure};
use reqwest::Url;
use roxmltree::{Document, Node};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use super::{checksum, hex, read_json};

const MODES: [&str; 3] = ["unconfigured", "legacy", "observe"];
const SURFACES: [&str; 6] = [
    "reason",
    "result",
    "buildinfo",
    "history",
    "jobs",
    "rebuild",
];
const OSC_REVISION: &str = "5471c710af05139f9e39b2fad3b43e425629e69f";
const DEBIAN_PACKAGES: [&str; 3] = ["ubs-app", "ubs-lib", "ubs-support"];
const INSTALL_COMMAND: &str = concat!(
    "grep -qx ID=debian /etc/os-release;",
    " test \"$(dpkg --print-architecture)\" = amd64;",
    " sha256sum /packages/ubs-app/*.deb /packages/ubs-lib/*.deb /packages/ubs-support/*.deb;",
    " exec /bin/sh /fixture/install.sh debian"
);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    project: String,
    repository: String,
    arch: String,
    package: String,
}

impl Target {
    fn validate(&self) -> Result<()> {
        for field in [&self.project, &self.repository, &self.arch, &self.package] {
            ensure!(
                !field.is_empty()
                    && field
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
                    && field != "."
                    && field != "..",
                "invalid fixture coordinate {field:?}"
            );
        }
        Ok(())
    }

    fn path(&self, surface: &str) -> String {
        let project = &self.project;
        let repo = &self.repository;
        let arch = &self.arch;
        let package = &self.package;
        match surface {
            "reason" => format!("/build/{project}/{repo}/{arch}/{package}/_reason"),
            "result" => format!("/build/{project}/_result"),
            "buildinfo" => format!("/build/{project}/{repo}/{arch}/{package}/_buildinfo"),
            "history" => format!("/build/{project}/{repo}/{arch}/{package}/_history"),
            "jobs" => format!("/build/{project}/{repo}/{arch}/_jobhistory?package={package}"),
            "rebuild" => {
                format!(
                    "/build/{project}?cmd=rebuild&package={package}&repository={repo}&arch={arch}"
                )
            }
            "policy" => format!("/ubs/v1/projects/{project}/scc-policy"),
            "source" => format!("/source/{project}/{package}"),
            "binaries" => format!("/build/{project}/{repo}/{arch}/{package}"),
            _ => unreachable!("hardcoded surface"),
        }
    }

    fn argv(&self, surface: &str) -> Vec<String> {
        match surface {
            "result" => vec!["prjresults".into(), "--xml".into(), self.project.clone()],
            "buildinfo" | "rebuild" => vec![
                surface.into(),
                self.project.clone(),
                self.package.clone(),
                self.repository.clone(),
                self.arch.clone(),
            ],
            _ => vec!["api".into(), self.path(surface)],
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    method: String,
    path: String,
    body: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    request: Request,
    status: u16,
    body: String,
}

fn verify_request(
    request: &Request,
    method: &str,
    path: &str,
    allow_debug_zero: bool,
) -> Result<()> {
    fn parse(path: &str) -> Result<(String, BTreeMap<String, Vec<String>>)> {
        ensure!(
            path.starts_with('/') && !path.starts_with("//"),
            "not an API path"
        );
        let parsed = Url::parse(&format!("http://localhost{path}"))?;
        ensure!(parsed.fragment().is_none(), "fragment in request path");
        // The fixture alphabet needs no escaping except for ':' in project or package.
        let mut query = BTreeMap::<_, Vec<_>>::new();
        for (key, value) in parsed.query_pairs() {
            query
                .entry(key.into_owned())
                .or_default()
                .push(value.into_owned());
        }
        Ok((parsed.path().replace("%3A", ":").replace("%3a", ":"), query))
    }
    let (actual, mut query) = parse(&request.path)?;
    let (expected, wanted) = parse(path)?;
    if allow_debug_zero && query.get("debug").is_some_and(|v| v == &["0"]) {
        query.remove("debug");
    }
    ensure!(
        actual == expected
            && query == wanted
            && request.method == method
            && request.body.is_empty(),
        "expected {method} {path} with an empty body, got {} {}",
        request.method,
        request.path
    );
    Ok(())
}

fn response(reply: &Reply, target: &Target, surface: &str) -> Result<()> {
    let method = if surface == "rebuild" { "POST" } else { "GET" };
    verify_request(
        &reply.request,
        method,
        &target.path(surface),
        surface == "buildinfo",
    )?;
    ensure!(
        reply.status == 200 && !reply.body.trim().is_empty(),
        "{}: expected HTTP 200 with a body, got {}",
        reply.request.path,
        reply.status
    );
    Ok(())
}

#[derive(Debug, Eq, PartialEq)]
struct Xml<'a> {
    name: &'a str,
    attrs: BTreeMap<&'a str, &'a str>,
    children: Vec<Xml<'a>>,
    text: Vec<&'a str>,
}

fn xml<'a>(node: Node<'a, '_>) -> Result<Xml<'a>> {
    ensure!(
        node.tag_name().namespace().is_none()
            && node.attributes().all(|attr| attr.namespace().is_none()),
        "unexpected XML namespace on {}",
        node.tag_name().name()
    );
    Ok(Xml {
        name: node.tag_name().name(),
        attrs: node
            .attributes()
            .map(|attr| (attr.name(), attr.value()))
            .collect(),
        children: node
            .children()
            .filter(Node::is_element)
            .map(xml)
            .collect::<Result<_>>()?,
        text: node
            .children()
            .filter_map(|child| child.is_text().then(|| child.text()).flatten())
            .filter(|text| !text.trim().is_empty())
            .collect(),
    })
}

fn attr<'a, 'input>(node: Node<'a, 'input>, name: &str) -> Result<&'a str> {
    node.attribute(name)
        .filter(|value| !value.is_empty())
        .with_context(|| format!("missing {} @{name}", node.tag_name().name()))
}

fn child_text<'a, 'input>(node: Node<'a, 'input>, name: &str) -> Result<&'a str> {
    let mut matching = node.children().filter(|child| child.has_tag_name(name));
    let value = matching
        .next()
        .and_then(|child| child.text())
        .filter(|value| !value.is_empty());
    ensure!(matching.next().is_none(), "duplicate XML element {name}");
    value.with_context(|| format!("missing XML element {name}"))
}

fn root<'a, 'input>(document: &'a Document<'input>, name: &str) -> Result<Node<'a, 'input>> {
    let node = document.root_element();
    ensure!(node.has_tag_name(name), "expected XML root {name}");
    Ok(node)
}

fn status<'a, 'input>(result: Node<'a, 'input>, target: &Target) -> Result<Node<'a, 'input>> {
    let mut rows = result.children().filter(|row| {
        row.has_tag_name("result")
            && row.attribute("project") == Some(target.project.as_str())
            && row.attribute("repository") == Some(target.repository.as_str())
            && row.attribute("arch") == Some(target.arch.as_str())
    });
    let row = rows.next().context("result has no fixture target")?;
    ensure!(rows.next().is_none(), "duplicate fixture target result");
    let mut packages = row.children().filter(|package| {
        package.has_tag_name("status")
            && package.attribute("package") == Some(target.package.as_str())
    });
    let package = packages.next().context("result has no fixture package")?;
    ensure!(
        packages.next().is_none(),
        "duplicate fixture package status"
    );
    Ok(package)
}

fn positive(value: &str) -> Result<u64> {
    let value = value.parse::<u64>()?;
    ensure!(value > 0, "expected positive observation");
    Ok(value)
}

fn history_identity<'a, 'input>(node: Node<'a, 'input>) -> Result<(&'a str, &'a str, u64)> {
    let source = attr(node, "srcmd5")?;
    ensure!(hex(source, 32), "invalid build source checksum");
    Ok((
        source,
        attr(node, "versrel")?,
        positive(attr(node, "bcnt")?)?,
    ))
}

fn jobs<'a, 'input>(
    document: &'a Document<'input>,
    target: &Target,
) -> Result<Vec<Node<'a, 'input>>> {
    let rows = root(document, "jobhistlist")?
        .children()
        .filter(Node::is_element);
    let mut completed = Vec::new();
    let mut last_finished = 0;
    for row in rows {
        ensure!(
            row.has_tag_name("jobhist") && attr(row, "package")? == target.package,
            "unexpected dispatch history row"
        );
        history_identity(row)?;
        attr(row, "rev")?;
        attr(row, "code")?;
        attr(row, "reason")?;
        attr(row, "workerid")?;
        let times =
            ["readytime", "starttime", "endtime"].map(|key| attr(row, key).and_then(positive));
        let [ready, started, finished] = times;
        let (ready, started, finished) = (ready?, started?, finished?);
        ensure!(
            ready <= started && started <= finished && last_finished <= finished,
            "invalid dispatch timing"
        );
        last_finished = finished;
        completed.push(row);
    }
    ensure!(!completed.is_empty(), "no dispatched jobs");
    Ok(completed)
}

fn history<'a, 'input>(document: &'a Document<'input>) -> Result<Vec<Node<'a, 'input>>> {
    let rows = root(document, "buildhistory")?
        .children()
        .filter(Node::is_element);
    let mut entries = Vec::new();
    let mut last = 0;
    for row in rows {
        ensure!(row.has_tag_name("entry"), "unexpected build history row");
        history_identity(row)?;
        attr(row, "rev")?;
        let now = positive(attr(row, "time")?)?;
        ensure!(now >= last, "build history out of order");
        last = now;
        entries.push(row);
    }
    ensure!(!entries.is_empty(), "no successful build history entries");
    Ok(entries)
}

fn buildinfo(node: Node<'_, '_>, target: &Target) -> Result<()> {
    ensure!(
        attr(node, "project")? == target.project
            && attr(node, "repository")? == target.repository
            && attr(node, "package")? == target.package
            && child_text(node, "arch")? == target.arch
            && hex(child_text(node, "srcmd5")?, 32)
            && !node.children().any(|child| child.has_tag_name("error")),
        "buildinfo is not a resolved input set for the fixture target"
    );
    child_text(node, "rev")?;
    child_text(node, "versrel")?;
    positive(child_text(node, "bcnt")?)?;
    ensure!(
        node.children().any(|child| child.has_tag_name("bdep")),
        "buildinfo captured no build dependencies"
    );
    Ok(())
}

fn parsed(surface: &str, document: &Document<'_>, target: &Target) -> Result<()> {
    match surface {
        "reason" => {
            let reason = root(document, "reason")?;
            child_text(reason, "explain")?;
            positive(child_text(reason, "time")?)?;
        }
        "result" => {
            let list = root(document, "resultlist")?;
            ensure!(hex(attr(list, "state")?, 32), "invalid result cursor");
            attr(status(list, target)?, "code")?;
        }
        "buildinfo" => buildinfo(root(document, "buildinfo")?, target)?,
        "history" => {
            history(document)?;
        }
        "jobs" => {
            jobs(document, target)?;
        }
        "rebuild" => {
            let reply = root(document, "status")?;
            ensure!(
                attr(reply, "code")? == "ok" && child_text(reply, "summary")? == "Ok",
                "rebuild was not acknowledged"
            );
        }
        _ => unreachable!("hardcoded surface"),
    }
    Ok(())
}

fn stable<'a>(node: Node<'a, '_>, surface: &str) -> Result<Xml<'a>> {
    let mut value = xml(node)?;
    match surface {
        // Opaque polling cursor, wall clocks and lab worker endpoints can
        // differ between independent deployments. Row order and everything
        // else, including build reasons, are part of the comparison.
        "result" => {
            value.attrs.remove("state");
        }
        "reason" => {
            for child in &mut value.children {
                if child.name == "time" {
                    child.text.clear();
                }
            }
        }
        "history" | "jobs" => {
            let volatile: &[&str] = if surface == "history" {
                &["time", "duration"]
            } else {
                &["readytime", "starttime", "endtime", "workerid", "uri"]
            };
            for row in &mut value.children {
                for key in volatile {
                    row.attrs.remove(key);
                }
            }
        }
        _ => {}
    }
    Ok(value)
}

type Capture = BTreeMap<String, Reply>;

fn reply<'a>(capture: &'a Capture, surface: &str) -> Result<&'a Reply> {
    capture
        .get(surface)
        .with_context(|| format!("missing {surface} reply"))
}

fn body<'a>(capture: &'a Capture, surface: &str) -> Result<Document<'a>> {
    Ok(Document::parse(&reply(capture, surface)?.body)?)
}

fn surfaces(capture: &Capture, target: &Target, expected: &[&str]) -> Result<()> {
    ensure!(
        capture.len() == expected.len(),
        "unexpected or missing HTTP captures"
    );
    for &surface in expected {
        response(reply(capture, surface)?, target, surface)?;
        parsed(surface, &body(capture, surface)?, target)
            .with_context(|| format!("validating {surface} XML"))?;
    }
    Ok(())
}

fn compare(obs: &Capture, ubs: &Capture) -> Result<()> {
    for surface in SURFACES {
        let (obs, ubs) = (body(obs, surface)?, body(ubs, surface)?);
        ensure!(
            stable(obs.root_element(), surface)? == stable(ubs.root_element(), surface)?,
            "OBS and UBS {surface} differ"
        );
    }
    Ok(())
}

fn settled(result: &Document<'_>, target: &Target) -> Result<()> {
    let package = status(result.root_element(), target)?;
    let repo = package.parent_element().context("status without result")?;
    ensure!(
        attr(package, "code")? == "succeeded"
            && repo.attribute("dirty").is_none()
            && matches!(
                attr(repo, "state")?,
                "published" | "unpublished" | "finished"
            ),
        "fixture result not settled and succeeded"
    );
    Ok(())
}

fn verify_policy(policy: &Reply, target: &Target, mode: &str) -> Result<()> {
    response(policy, target, "policy")?;
    let doc: Value = serde_json::from_str(&policy.body)?;
    let explicit = doc["explicit"]
        .as_object()
        .context("missing explicit SCC policy")?;
    let configured = mode != "unconfigured";
    ensure!(
        doc["revision"]
            .as_u64()
            .is_some_and(|revision| (revision > 0) == configured)
            && doc["effective_revision"].as_u64().is_some()
            && doc["effective"]["mode"] == if configured { mode } else { "legacy" }
            && if configured {
                explicit.get("mode").and_then(Value::as_str) == Some(mode)
            } else {
                explicit.is_empty()
            },
        "policy capture does not prove {mode}"
    );
    Ok(())
}

fn rebuilt(capture: &Capture, before: &Reply, target: &Target) -> Result<()> {
    settled(&body(capture, "result")?, target)?;
    response(before, target, "jobs")?;
    let before_doc = Document::parse(&before.body)?;
    let after_doc = body(capture, "jobs")?;
    let before = jobs(&before_doc, target)?;
    let after = jobs(&after_doc, target)?;
    ensure!(
        after.len() == before.len() + 1,
        "expected exactly one rebuild dispatch"
    );
    for (&old, &same) in before.iter().zip(&after) {
        ensure!(
            xml(old)? == xml(same)?,
            "prior dispatch history was rewritten"
        );
    }
    let last = after[before.len()];
    let predecessor = before.last().context("missing pre-rebuild job")?;
    let (srcmd5, _, counter) = history_identity(last)?;
    let (old_srcmd5, _, old_counter) = history_identity(*predecessor)?;
    let info = body(capture, "buildinfo")?;
    let history_doc = body(capture, "history")?;
    let history = history(&history_doc)?;
    ensure!(
        attr(last, "code")? == "succeeded"
            && srcmd5 == old_srcmd5
            && counter > old_counter
            && positive(attr(last, "starttime")?)? >= positive(attr(*predecessor, "endtime")?)?
            && child_text(info.root_element(), "srcmd5")? == srcmd5
            && history_identity(*history.last().context("missing rebuilt history entry")?)?
                == history_identity(last)?,
        "rebuild dispatch does not link the same source to a new successful history entry"
    );
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Client {
    version: String,
    executable_sha256: String,
    revision: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Frozen {
    osc: Client,
    ubsc: Client,
    commands: BTreeMap<String, CliPair>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CliPair {
    osc: Invocation,
    ubsc: Invocation,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Invocation {
    argv: Vec<String>,
    exit: i32,
    stdout: String,
    stderr: String,
    requests: Vec<Request>,
}

fn frozen(data: &Frozen, obs: &Capture, target: &Target, revision: &str) -> Result<()> {
    ensure!(
        data.osc.revision == OSC_REVISION
            && data.osc.version.trim() == "1.28.0"
            && data.ubsc.revision == revision
            && !data.ubsc.version.trim().is_empty()
            && hex(&data.osc.executable_sha256, 64)
            && hex(&data.ubsc.executable_sha256, 64)
            && data.osc.executable_sha256 != data.ubsc.executable_sha256
            && data.commands.len() == SURFACES.len(),
        "missing pinned client executable observations"
    );
    for surface in SURFACES {
        let CliPair { osc, ubsc } = data
            .commands
            .get(surface)
            .context("missing frozen command")?;
        let argv = target.argv(surface);
        let server = reply(obs, surface)?;
        for (command, python) in [(osc, true), (ubsc, false)] {
            let [request] = command.requests.as_slice() else {
                anyhow::bail!("{surface}: expected exactly one HTTP request from each client");
            };
            ensure!(
                command.argv == argv && command.exit == 0 && command.stderr.is_empty(),
                "{surface}: wrong argv, execution failed, or unexpected stderr"
            );
            verify_request(
                request,
                &server.request.method,
                &target.path(surface),
                surface == "buildinfo" && python,
            )?;
            // Both prjresults implementations print a trailing LF. Only
            // Python does so for buildinfo (see ubs-cli golden PROVENANCE).
            let output = match surface {
                "rebuild" => command.stdout == "ok\n",
                "result" | "buildinfo" if surface == "result" || python => {
                    command.stdout.strip_suffix('\n') == Some(server.body.as_str())
                }
                _ => command.stdout == server.body,
            };
            ensure!(output, "{surface}: changed frozen CLI output");
        }
    }
    Ok(())
}

fn bounded(path: &Path, target: &Target, ordinary: &Capture) -> Result<()> {
    let policy = read_json(&path.join("policy.json"))?;
    verify_policy(&policy, target, "bounded")?;
    let before: Capture = read_json(&path.join("before.json"))?;
    let core = ["reason", "result", "buildinfo", "history", "jobs"];
    surfaces(&before, target, &core)?;
    settled(&body(&before, "result")?, target)?;

    let mut waiting_generation = None;
    for phase in ["waiting", "frozen"] {
        let current: Capture = read_json(&path.join(format!("{phase}.json")))?;
        surfaces(&current, target, &core)?;
        let current_result = body(&current, "result")?;
        let before_result = body(&before, "result")?;
        let package = status(current_result.root_element(), target)?;
        let details = child_text(package, "details")?;
        let words = details.split_whitespace().collect::<Vec<_>>();
        let code = attr(package, "code")?;
        ensure!(
            words.len() >= 6
                && words[..2] == ["SCC", "generation"]
                && positive(words[2]).is_ok()
                && words[3] == "wave"
                && positive(words[4].trim_end_matches(':')).is_ok_and(|wave| wave <= 16)
                && words[4].ends_with(':')
                && if phase == "waiting" {
                    code == "blocked"
                        && words[5..]
                            == [
                                "waiting",
                                "for",
                                target.package.as_str(),
                                "and",
                                "its",
                                "cycle",
                            ]
                } else {
                    matches!(
                        (code, words[5]),
                        ("blocked", "held" | "discarded") | ("failed", "failed")
                    )
                },
            "unexpected bounded {phase} diagnostic: {code} {details}"
        );
        let generation = positive(words[2])?;
        if phase == "waiting" {
            waiting_generation = Some(generation);
        } else {
            ensure!(
                waiting_generation == Some(generation),
                "freeze was not in the waiting generation"
            );
        }
        let mut actual = stable(current_result.root_element(), "result")?;
        let mut expected = stable(before_result.root_element(), "result")?;
        for (is_waiting, result) in [(true, &mut actual), (false, &mut expected)] {
            let repo = result
                .children
                .iter_mut()
                .find(|row| {
                    row.attrs.get("project") == Some(&target.project.as_str())
                        && row.attrs.get("repository") == Some(&target.repository.as_str())
                        && row.attrs.get("arch") == Some(&target.arch.as_str())
                })
                .context("missing bounded target")?;
            if is_waiting {
                ensure!(
                    ["code", "state"].iter().all(|key| {
                        matches!(
                            repo.attrs.get(key).copied(),
                            Some("blocked" | "building" | "finished" | "published" | "unpublished")
                        )
                    }) && matches!(repo.attrs.get("dirty").copied(), None | Some("true")),
                    "unexpected public repository state in bounded {phase}"
                );
            }
            for key in ["code", "state", "dirty"] {
                repo.attrs.remove(key);
            }
            let member = repo
                .children
                .iter_mut()
                .find(|row| row.attrs.get("package") == Some(&target.package.as_str()))
                .context("missing bounded member result")?;
            member.attrs.remove("code");
            member.children.retain(|node| node.name != "details");
        }
        ensure!(
            actual == expected,
            "bounded {phase} changed unrelated result fields"
        );
        for surface in ["reason", "buildinfo", "history", "jobs"] {
            ensure!(
                xml(body(&current, surface)?.root_element())?
                    == xml(body(&before, surface)?.root_element())?,
                "bounded {phase} leaked into the public {surface}"
            );
        }
    }

    let promoted: Capture = read_json(&path.join("promoted.json"))?;
    surfaces(&promoted, target, &SURFACES)?;
    settled(&body(&promoted, "result")?, target)?;
    // Promotion may expose a new ordinary build/history row. The selected
    // build still uses the same public XML and rebuild/dispatch contract.
    rebuilt(&promoted, reply(&before, "jobs")?, target)?;
    compare(ordinary, &promoted)
        .context("promoted output differs from the ordinary public contract")?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Debian {
    target: Target,
    policy: Reply,
    buildconfig: Reply,
    result: Reply,
    packages: BTreeMap<String, DebianPackage>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DebianPackage {
    source: Reply,
    buildinfo: Reply,
    history: Reply,
    jobs: Reply,
    binaries: Reply,
    download: Download,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Download {
    request: Request,
    status: u16,
    filename: String,
    size: u64,
    sha256: String,
    etag: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Install {
    image: String,
    inspect: Value,
    stdout: String,
    stderr: String,
    exit: i32,
}

fn artifact(path: &Path, download: &Download) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file() && metadata.len() == download.size && download.size > 0,
        "download size/type mismatch for {}",
        path.display()
    );
    let mut sha = Sha256::new();
    let mut file = File::open(path)?;
    let mut block = [0; 8192];
    loop {
        let read = file.read(&mut block)?;
        if read == 0 {
            break;
        }
        sha.update(&block[..read]);
    }
    ensure!(
        checksum::lowercase_hex(&sha.finalize()) == download.sha256,
        "download checksum mismatch for {}",
        path.display()
    );
    Ok(())
}

fn debian(path: &Path, rpm: &Target) -> Result<()> {
    let mut data: Debian = read_json(&path.join("capture.json"))?;
    let target = &mut data.target;
    target.validate()?;
    ensure!(
        target.project == "ubs-e2e:debian"
            && target.repository == "standard"
            && target.arch == "x86_64"
            && target.package == "ubs-app"
            && target.project != rpm.project,
        "expected the existing Debian fixture on a non-RPM target"
    );
    verify_policy(&data.policy, target, "bounded")?;
    verify_request(
        &data.buildconfig.request,
        "GET",
        &format!(
            "/build/{}/{}/_buildconfig",
            target.project, target.repository
        ),
        false,
    )?;
    ensure!(
        data.buildconfig.status == 200
            && data
                .buildconfig
                .body
                .lines()
                .any(|line| matches!(line.trim(), "Type: dsc" | "Type: debian"))
            && data
                .buildconfig
                .body
                .lines()
                .any(|line| line.trim() == "Binarytype: deb"),
        "effective build config is not Debian"
    );
    response(&data.result, target, "result")?;
    let result = Document::parse(&data.result.body)?;
    ensure!(
        data.packages.len() == DEBIAN_PACKAGES.len(),
        "wrong Debian package inventory"
    );
    let mut expected_hashes = BTreeSet::new();
    let mut expected_status = BTreeSet::new();
    for package in DEBIAN_PACKAGES {
        let record = data
            .packages
            .get(package)
            .with_context(|| format!("missing {package}"))?;
        target.package = package.into();
        settled(&result, target)?;
        for (surface, reply) in [
            ("source", &record.source),
            ("buildinfo", &record.buildinfo),
            ("history", &record.history),
            ("jobs", &record.jobs),
            ("binaries", &record.binaries),
        ] {
            response(reply, target, surface)?;
        }
        let source_doc = Document::parse(&record.source.body)?;
        let source = root(&source_doc, "directory")?;
        let srcmd5 = attr(source, "srcmd5")?;
        let revision = attr(source, "rev")?;
        let dsc = format!("{package}_1.0.dsc");
        ensure!(
            hex(srcmd5, 32)
                && source.children().any(|node| node.has_tag_name("entry")
                    && node.attribute("name") == Some(dsc.as_str())),
            "{package}: expected source snapshot with checked-in fixture recipe"
        );

        let info_doc = Document::parse(&record.buildinfo.body)?;
        let info = root(&info_doc, "buildinfo")?;
        parsed("buildinfo", &info_doc, target)?;
        ensure!(
            child_text(info, "srcmd5")? == srcmd5
                && child_text(info, "rev")? == revision
                && child_text(info, "file")? == dsc,
            "{package}: buildinfo did not use the Debian source snapshot"
        );
        if package == "ubs-app" {
            for (name, arch, notmeta) in [
                ("ubs-lib", "amd64", None),
                ("ubs-support", "all", Some("1")),
            ] {
                let mut deps = info.children().filter(|child| {
                    child.has_tag_name("bdep") && child.attribute("name") == Some(name)
                });
                let dep = deps
                    .next()
                    .with_context(|| format!("missing Debian dependency {name}"))?;
                ensure!(
                    attr(dep, "project")? == target.project
                        && attr(dep, "repository")? == target.repository
                        && attr(dep, "arch")? == arch
                        && dep.attribute("notmeta") == notmeta
                        && deps.next().is_none(),
                    "unexpected Debian dependency origin or tracking for {name}"
                );
            }
        }
        let jobs_doc = Document::parse(&record.jobs.body)?;
        let rows = jobs(&jobs_doc, target)?;
        let latest = *rows.last().context("missing Debian dispatch job")?;
        let history_doc = Document::parse(&record.history.body)?;
        let entries = history(&history_doc)?;
        let (built_source, version, _) = history_identity(latest)?;
        ensure!(
            built_source == srcmd5
                && attr(latest, "rev")? == revision
                && attr(latest, "code")? == "succeeded"
                && history_identity(*entries.last().context("missing Debian history entry")?)?
                    == history_identity(latest)?,
            "{package}: failed to relate the successful dispatch/history to source"
        );
        let arch = if package == "ubs-support" {
            "all"
        } else {
            "amd64"
        };
        let download = &record.download;
        ensure!(
            version.starts_with("1.0-")
                && download.filename == format!("{package}_{version}_{arch}.deb")
                && !download.filename.contains('/')
                && hex(&download.sha256, 64)
                && download
                    .etag
                    .strip_prefix('"')
                    .and_then(|tag| tag.strip_suffix('"'))
                    == Some(download.sha256.as_str())
                && download.status == 200,
            "{package}: malformed binary download or wrong build version"
        );
        verify_request(
            &download.request,
            "GET",
            &format!("{}/{}", target.path("binaries"), download.filename),
            false,
        )?;
        let binaries_doc = Document::parse(&record.binaries.body)?;
        let mut listed = root(&binaries_doc, "binarylist")?
            .children()
            .filter(|node| {
                node.has_tag_name("binary")
                    && node.attribute("filename") == Some(download.filename.as_str())
            });
        let entry = listed
            .next()
            .context("binary not in public package inventory")?;
        ensure!(
            positive(attr(entry, "size")?)? == download.size
                && positive(attr(entry, "mtime")?)? >= positive(attr(latest, "starttime")?)?
                && listed.next().is_none(),
            "{package}: public binary inventory does not link to the completed build"
        );

        let file = path
            .join("artifacts")
            .join(package)
            .join(&download.filename);
        artifact(&file, download)?;
        let control = Command::new("dpkg-deb")
            .arg("--show")
            .arg("--showformat=${Package} ${Version} ${Architecture}\n")
            .arg(&file)
            .output()
            .context("dpkg-deb is required to inspect the archived actual Debian binaries")?;
        ensure!(
            control.status.success()
                && control.stdout == format!("{package} {version} {arch}\n").as_bytes(),
            "{package}: archive control metadata does not match the job"
        );
        expected_hashes.insert(format!(
            "{}  /packages/{package}/{}",
            download.sha256, download.filename
        ));
        expected_status.insert(format!("{package}: installed {version} {arch}"));
    }
    let install: Install = read_json(&path.join("install.json"))?;
    let digest = install.image.split_once('@').map(|(_, digest)| digest);
    let inspect = &install.inspect;
    let args = inspect["Args"]
        .as_array()
        .context("missing installed process arguments")?;
    ensure!(
        digest.is_some_and(|digest| {
            digest
                .strip_prefix("sha256:")
                .is_some_and(|hash| hex(hash, 64))
                && inspect["ImageDigest"].as_str() == Some(digest)
        }) && hex(inspect["Id"].as_str().unwrap_or(""), 64)
            && inspect["Config"]["Image"] == install.image
            && inspect["Path"] == "/bin/sh"
            && args
                .iter()
                .map(Value::as_str)
                .eq([Some("-ec"), Some(INSTALL_COMMAND)])
            && inspect["HostConfig"]["NetworkMode"] == "none"
            && inspect["HostConfig"]["Privileged"] == false
            && inspect["State"]["ExitCode"] == 0
            && inspect["State"]["StartedAt"]
                .as_str()
                .is_some_and(|time| time.starts_with("20"))
            && inspect["State"]["FinishedAt"]
                .as_str()
                .is_some_and(|time| time.starts_with("20"))
            && inspect["State"]["FinishedAt"].as_str() >= inspect["State"]["StartedAt"].as_str()
            && install.exit == 0
            && install.stderr.is_empty(),
        "missing a successful, network-isolated digest-pinned native install"
    );
    let mounts = inspect["Mounts"]
        .as_array()
        .context("missing install mounts")?;
    ensure!(
        mounts.len() == 2
            && ["/packages", "/fixture"].into_iter().all(|destination| {
                mounts.iter().any(|mount| {
                    mount["Destination"] == destination
                        && mount["Type"] == "bind"
                        && mount["RW"] == false
                })
            }),
        "native installer did not consume the read-only package and fixture mounts"
    );
    let mut lines = install.stdout.lines();
    let actual_hashes: BTreeSet<_> = lines.by_ref().take(DEBIAN_PACKAGES.len()).collect();
    ensure!(
        expected_hashes
            .iter()
            .all(|line| actual_hashes.contains(line.as_str())),
        "native installer did not observe the downloaded artifact bytes"
    );
    let mut markers = BTreeSet::new();
    for line in lines {
        if expected_status.contains(line)
            || matches!(
                line,
                "installed support marker: support=1" | "installed ubs-app: compiled=1 runtime=1"
            )
        {
            ensure!(markers.insert(line), "duplicate native install marker");
        }
    }
    ensure!(
        markers.len() == 5,
        "missing native dpkg-query or installed runtime proof"
    );
    Ok(())
}

fn ordinary(path: &Path, target: &Target, revision: &str) -> Result<()> {
    let mut failures = Vec::new();
    let mut previous = None;
    for mode in MODES {
        let verified = (|| {
            let dir = path.join(mode);
            let policy = read_json(&dir.join("policy.json"))?;
            verify_policy(&policy, target, mode)?;
            let obs: Capture = read_json(&dir.join("obs.json"))?;
            surfaces(&obs, target, &SURFACES).context("OBS live XML")?;
            rebuilt(&obs, &read_json(&dir.join("obs-before.json"))?, target)?;
            let live = (|| {
                let ubs: Capture = read_json(&dir.join("ubs.json"))?;
                surfaces(&ubs, target, &SURFACES).context("UBS live XML")?;
                rebuilt(&ubs, &read_json(&dir.join("ubs-before.json"))?, target)?;
                compare(&obs, &ubs)?;
                if let Some(previous) = &previous {
                    compare(previous, &ubs)?;
                }
                previous = Some(ubs);
                Ok(())
            })();
            let cli = (|| {
                frozen(
                    &read_json(&dir.join("frozen.json"))?,
                    &obs,
                    target,
                    revision,
                )
            })();
            collected([("live", live), ("frozen CLI", cli)])
        })();
        if let Err(failure) = verified {
            failures.push(format!("{mode}: {failure:#}"));
        }
    }
    ensure!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}

fn collected<const N: usize>(checks: [(&str, Result<()>); N]) -> Result<()> {
    let mut failures = Vec::new();
    for (name, result) in checks {
        if let Err(err) = result {
            failures.push(format!("{name}: {err:#}"));
        }
    }
    ensure!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}

pub(super) fn verify(path: &Path) -> Result<()> {
    let parent: Value = read_json(&path.join("manifest.json"))?;
    let revision = parent["revision"]
        .as_str()
        .context("missing capture revision")?;
    let path = path.join("compat");
    let target: Target = read_json(&path.join("target.json"))?;
    target.validate()?;
    collected([
        (
            "OBS and CLI compatibility",
            ordinary(&path, &target, revision),
        ),
        (
            "bounded public compatibility",
            (|| {
                let observe = read_json(&path.join("observe/ubs.json"))?;
                surfaces(&observe, &target, &SURFACES).context("observe-mode public control")?;
                bounded(&path.join("bounded"), &target, &observe)
            })(),
        ),
        (
            "Debian non-target qualification",
            debian(&path.join("debian"), &target),
        ),
    ])
}

#[test]
fn obs_reason_xml_with_a_ubs_not_found_status_is_not_compatible() -> Result<()> {
    let target = Target {
        project: "QA:Cycle".into(),
        repository: "standard".into(),
        arch: "x86_64".into(),
        package: "a".into(),
    };
    let mut observation = Reply {
        request: Request {
            method: "GET".into(),
            path: target.path("reason"),
            body: String::new(),
        },
        status: 200,
        body: "<reason><explain>rebuild triggered</explain><time>1800000000</time></reason>".into(),
    };
    response(&observation, &target, "reason")?;
    parsed("reason", &Document::parse(&observation.body)?, &target)?;
    observation.status = 404;
    let failure = response(&observation, &target, "reason")
        .expect_err("404 must fail even with matching XML");
    assert!(
        failure
            .to_string()
            .contains("/_reason: expected HTTP 200 with a body, got 404")
    );
    Ok(())
}

#[test]
fn absent_live_capture_cannot_be_replaced_by_client_or_artifact_notes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let mode = root.join("compat/unconfigured");
    fs::create_dir_all(&mode)?;
    fs::write(
        root.join("manifest.json"),
        format!(r#"{{"revision":"{}"}}"#, "a".repeat(40)),
    )?;
    fs::write(
        root.join("compat/target.json"),
        r#"{"project":"QA:Cycle","repository":"standard","arch":"x86_64","package":"a"}"#,
    )?;
    fs::write(
        mode.join("policy.json"),
        r#"{"request":{"method":"GET","path":"/ubs/v1/projects/QA:Cycle/scc-policy","body":""},"status":200,"body":"{\"revision\":0,\"effective_revision\":0,\"explicit\":{},\"effective\":{\"mode\":\"legacy\"}}"}"#,
    )?;
    fs::write(mode.join("frozen.json"), r#"{"success":true}"#)?;
    let failure = verify(root).expect_err("missing live OBS evidence must fail");
    assert!(format!("{failure:#}").contains("compat/unconfigured/obs.json"));
    Ok(())
}
