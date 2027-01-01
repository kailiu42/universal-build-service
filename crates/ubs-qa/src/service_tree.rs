//! Black-box proof of OBS service tree identities and their HTTP references.

use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
use md5::{Digest, Md5};
use roxmltree::{Document, Node};

use crate::checksum::lowercase_hex;
use crate::http::Response;
use crate::rewrite::Rewrites;
use crate::scenario::{Body, Scenario, Step};
use crate::xml;

const SCENARIO: &str = "p2-source/service-tree";
const TOKEN_SCENARIO: &str = "p2-source/token-runservice";
const FAILURE_SCENARIO: &str = "p2-source/service-failure";
const PROJECT: &str = "home:alice:q0-services";
const CHAIN: &str = "chain";
const LINK: &str = "linked";
const CHAIN_PACKAGE: Package = Package {
    project: PROJECT,
    name: CHAIN,
};
const LINK_PACKAGE: Package = Package {
    project: PROJECT,
    name: LINK,
};
const TOKEN_PACKAGE: Package = Package {
    project: "home:alice:q0-token-service",
    name: "observed",
};
const FAILED_PACKAGE: Package = Package {
    project: "home:alice:q0-service-failure",
    name: "demo",
};
const FIRST_REV: &str = "2";
const RERUN_REV: &str = "3";
const MERGED_REV: &str = "4";

pub(crate) fn applies(scenario: &Scenario) -> bool {
    matches!(
        scenario.id.as_str(),
        SCENARIO | TOKEN_SCENARIO | FAILURE_SCENARIO
    )
}

/// Recompute service and link identities from a single target's responses.
pub(crate) fn validate(scenario: &Scenario, responses: &[Response]) -> Result<()> {
    let observed = Observed {
        steps: &scenario.steps,
        responses,
    };
    match scenario.id.as_str() {
        SCENARIO => verify_service_chain(&observed),
        TOKEN_SCENARIO => verify_token_chain(&observed),
        FAILURE_SCENARIO => verify_failed_chain(&observed),
        _ => Ok(()),
    }
}

fn verify_service_chain(observed: &Observed<'_>) -> Result<()> {
    let history_sample = observed.xml("tree-history", "revisionlist")?;
    let final_history_sample = observed.xml("tree-merged-history", "revisionlist")?;
    let history = history_sample.history::<3>()?;
    let final_history = final_history_sample.history::<4>()?;
    ensure!(
        history
            .iter()
            .zip(&final_history)
            .all(|(before, after)| before.digest == after.digest && before.time == after.time),
        "merging the service result changed revision history"
    );

    let first = Run::load(observed, "first", FIRST_REV)?;
    let first_tree = first.verify(observed, &history[1], None)?;
    let rerun = Run::load(observed, "rerun", RERUN_REV)?;
    let rerun_tree = rerun.verify(observed, &history[2], Some(&first_tree))?;

    verify_seed(&first_tree.raw, &history[0])?;
    verify_commit(observed, "tree-seed", "1", &history[0])?;
    verify_commit(observed, "tree-first-commit", FIRST_REV, &history[1])?;
    ensure!(
        first_tree.raw == rerun_tree.raw,
        "runservice rerun changed the original source files"
    );
    ensure!(
        first_tree.mark != rerun_tree.mark && history[1].digest != history[2].digest,
        "runservice rerun reused the previous tree identity"
    );
    verify_link(observed, &rerun_tree)?;
    verify_merge(observed, &rerun_tree, &final_history[3])
}

fn verify_seed(entries: &Entries<'_>, seed: &Revision<'_>) -> Result<()> {
    let digest = tree_digest(digests(entries).filter(|(name, _)| *name != "_service"));
    equals("seed history srcmd5", seed.digest, &digest)
}

fn verify_token_chain(observed: &Observed<'_>) -> Result<()> {
    let history_sample = observed.xml("token-service-history", "revisionlist")?;
    let history = history_sample.history::<4>()?;
    let raw_samples = [
        observed.xml("settle-initial-run", "directory")?,
        observed.xml("generic-run-produced-new-revision", "directory")?,
        observed.xml("dedicated-run-produced-new-revision", "directory")?,
    ];
    let runs = [
        ("2", "token-initial-by-mark"),
        ("3", "token-generic-by-mark"),
        ("4", "token-dedicated-by-mark"),
    ];
    let mut previous = None;
    for ((sample, (rev, by_mark)), revision) in raw_samples.iter().zip(runs).zip(&history[1..]) {
        let entries = sample.directory(TOKEN_PACKAGE.name, rev)?;
        let mark = verify_raw(
            sample,
            TOKEN_PACKAGE,
            &entries,
            revision,
            ServiceState::Succeeded,
        )?;
        if let Some((previous_entries, previous_mark, previous_digest)) = &previous {
            ensure!(
                *previous_entries == entries,
                "Token service rerun changed the original files"
            );
            ensure!(
                *previous_mark != mark && *previous_digest != revision.digest,
                "Token service rerun reused the previous tree identity"
            );
        } else {
            verify_seed(&entries, &history[0])?;
            observed.verify_files(
                "token-service",
                TOKEN_PACKAGE,
                rev,
                &entries,
                None,
                |_, _| None,
            )?;
        }
        // verify_file only validates its input; the successful result has no
        // generated members and must be an unchanged real-file manifest.
        let by_mark = observed.xml(by_mark, "directory")?;
        verify_result(&by_mark, TOKEN_PACKAGE.name, &entries, mark, revision)?;
        previous = Some((entries, mark, revision.digest));
    }
    Ok(())
}

fn verify_failed_chain(observed: &Observed<'_>) -> Result<()> {
    let history_sample = observed.xml("failure-history", "revisionlist")?;
    let history = history_sample.history::<2>()?;
    let sample = observed.xml("failure-raw", "directory")?;
    let raw = sample.directory(FAILED_PACKAGE.name, FIRST_REV)?;
    verify_raw(
        &sample,
        FAILED_PACKAGE,
        &raw,
        &history[1],
        ServiceState::Failed,
    )?;
    verify_seed(&raw, &history[0])?;
    observed.verify_files("failure", FAILED_PACKAGE, FIRST_REV, &raw, None, |_, _| {
        None
    })?;
    Ok(())
}

#[derive(Clone, Copy)]
struct Package {
    project: &'static str,
    name: &'static str,
}

struct Observed<'a> {
    steps: &'a [Step],
    responses: &'a [Response],
}

impl<'a> Observed<'a> {
    fn xml(&self, name: &str, element: &str) -> Result<XmlSample<'a>> {
        let (index, step) = self
            .steps
            .iter()
            .enumerate()
            .find(|(_, step)| step.name == name)
            .with_context(|| format!("missing service tree step {name}"))?;
        ensure!(
            matches!(step.body, Body::Xml),
            "{name}: service tree evidence must be XML"
        );
        let body = retained(step, &self.responses[index])?;
        let document = parse_xml(body).with_context(|| format!("parse {name}"))?;
        ensure!(
            document.root_element().has_tag_name(element),
            "{name}: expected <{element}>"
        );
        Ok(XmlSample { step, document })
    }

    fn verify_files<'sample>(
        &self,
        label: &str,
        package: Package,
        rev: &str,
        raw: &Entries<'sample>,
        expanded: Option<&Entries<'sample>>,
        previous: impl Fn(&str, &Entry<'_>) -> Option<&'sample [u8]>,
    ) -> Result<BTreeMap<&'sample str, &'sample [u8]>>
    where
        'a: 'sample,
    {
        let step_prefix = format!("{label}-file-");
        let Package {
            project,
            name: package,
        } = package;
        let path_prefix = format!("/source/{project}/{package}/");
        let mut files = BTreeMap::new();
        for (step, response) in self.steps.iter().zip(self.responses) {
            if !step.name.starts_with(&step_prefix) {
                continue;
            }
            let (path, query) =
                step.request.path.split_once('?').with_context(|| {
                    format!("{}: file request must select rev={rev}", step.name)
                })?;
            let name = path.strip_prefix(&path_prefix).with_context(|| {
                format!("{}: file request must be under {path_prefix}", step.name)
            })?;
            let entries = if query.split('&').any(|field| field == "expand=1") {
                expanded.context("file request refers to an unobserved expanded directory")?
            } else {
                raw
            };
            ensure!(
                step.request.method == "GET"
                    && matches!(step.body, Body::Bytes | Body::Text)
                    && query_value(query, "rev") == Some(rev),
                "{}: file request must use a GET pinned to rev={rev}",
                step.name
            );
            let entry = entries
                .get(name)
                .with_context(|| format!("{}: {name} not in its directory", step.name))?;
            let body = retained(step, response)?;
            let size = body.len() as u64;
            let digest = md5(body);
            ensure!(
                entry.size == size && entry.digest == digest,
                "{}: {name} bytes do not match directory size/MD5",
                step.name
            );
            files.insert(name, body);
        }
        for (&name, entry) in raw.iter().chain(expanded.into_iter().flatten()) {
            if let std::collections::btree_map::Entry::Vacant(file) = files.entry(name) {
                let bytes = previous(name, entry)
                    .with_context(|| format!("missing file bytes for {label} {package}/{name}"))?;
                file.insert(bytes);
            }
        }
        Ok(files)
    }
}

struct XmlSample<'a> {
    step: &'a Step,
    document: Document<'a>,
}

impl XmlSample<'_> {
    fn root(&self) -> Node<'_, '_> {
        self.document.root_element()
    }

    fn attr(&self, node: Node<'_, '_>, name: &str, expected: &str) -> Result<()> {
        let attribute = node.attribute_node(name).with_context(|| {
            format!(
                "{}: missing {}@{name}",
                self.step.name,
                node.tag_name().name()
            )
        })?;
        equals(
            &format!("{} @{name}", self.step.name),
            attribute.value(),
            expected,
        )?;
        Ok(())
    }

    fn directory<'a>(&'a self, package: &str, rev: &str) -> Result<Entries<'a>> {
        let root = self.root();
        ensure!(
            root.attribute("name") == Some(package)
                && root.attribute("rev") == Some(rev)
                && root.attribute("error").is_none(),
            "{}: expected successful directory for {package} rev={rev}",
            self.step.name
        );
        let mut entries = Entries::new();
        for entry in root.children().filter(|node| node.has_tag_name("entry")) {
            let name = required(entry, "name")?;
            let digest = required(entry, "md5")?;
            let size = required(entry, "size")?
                .parse()
                .context("invalid entry size")?;
            ensure!(
                !name.is_empty()
                    && !name.contains(['/', '\n', '\r'])
                    && entry.attribute("error").is_none()
                    && valid_digest(digest),
                "{}: invalid real file entry {name:?}",
                self.step.name
            );
            ensure!(
                entries.insert(name, Entry { digest, size }).is_none(),
                "{}: duplicate file {name}",
                self.step.name
            );
        }
        Ok(entries)
    }

    fn history<const N: usize>(&self) -> Result<[Revision<'_>; N]> {
        let mut records: Vec<Revision<'_>> = Vec::with_capacity(N);
        for node in self.root().children().filter(Node::is_element) {
            let expected = records.len() + 1;
            let record = revision(node)?;
            ensure!(
                record.number as usize == expected,
                "{}: expected revision {expected}",
                self.step.name
            );
            if let Some(prior) = records.last() {
                ensure!(prior.time <= record.time, "nonmonotonic revision times");
            }
            records.push(record);
        }
        records.try_into().ok().with_context(|| {
            format!(
                "{}: history must contain exactly {N} revisions",
                self.step.name
            )
        })
    }
}

type Entries<'a> = BTreeMap<&'a str, Entry<'a>>;

#[derive(Clone, Copy, Eq, PartialEq)]
struct Entry<'a> {
    digest: &'a str,
    size: u64,
}

struct Revision<'doc> {
    number: u32,
    digest: &'doc str,
    time: u64,
}

fn revision<'doc, 'body>(node: Node<'doc, 'body>) -> Result<Revision<'doc>> {
    ensure!(node.has_tag_name("revision"), "expected <revision>");
    let number = required(node, "rev")?
        .parse()
        .context("invalid revision number")?;
    let digest = child(node, "srcmd5")?;
    let digest_node = digest.first_child().context("empty revision srcmd5")?;
    ensure!(
        digest_node.is_text() && digest_node.next_sibling().is_none(),
        "invalid revision srcmd5"
    );
    let digest = digest_node.text().context("invalid revision srcmd5")?;
    ensure!(valid_digest(digest), "invalid revision srcmd5");
    let time = child(node, "time")?
        .text()
        .context("missing revision time")?
        .parse()
        .context("invalid revision time")?;
    Ok(Revision {
        number,
        digest,
        time,
    })
}

fn verify_commit(
    observed: &Observed<'_>,
    step_name: &str,
    rev: &str,
    expected: &Revision<'_>,
) -> Result<()> {
    let sample = observed.xml(step_name, "revision")?;
    let root = sample.root();
    equals(step_name, required(root, "rev")?, rev)?;
    let commit = revision(root)?;
    equals(step_name, commit.digest, expected.digest)?;
    ensure!(
        commit.time == expected.time,
        "{step_name}: time differs from history"
    );
    Ok(())
}

struct Run<'a> {
    label: &'static str,
    rev: &'static str,
    raw: XmlSample<'a>,
    expanded: XmlSample<'a>,
    by_mark: XmlSample<'a>,
    info: XmlSample<'a>,
}

struct RunTrees<'a> {
    raw: Entries<'a>,
    expanded: Entries<'a>,
    files: BTreeMap<&'a str, &'a [u8]>,
    mark: &'a str,
}

impl<'a> Run<'a> {
    fn load(observed: &Observed<'a>, label: &'static str, rev: &'static str) -> Result<Self> {
        Ok(Self {
            label,
            rev,
            raw: observed.xml(&format!("tree-{label}-raw"), "directory")?,
            expanded: observed.xml(&format!("tree-{label}-expanded"), "directory")?,
            by_mark: observed.xml(&format!("tree-{label}-by-mark"), "directory")?,
            info: observed.xml(&format!("tree-{label}-info"), "sourceinfo")?,
        })
    }

    fn verify<'doc>(
        &'doc self,
        observed: &Observed<'doc>,
        history: &Revision<'_>,
        previous_run: Option<&RunTrees<'doc>>,
    ) -> Result<RunTrees<'doc>> {
        let raw = self.raw.directory(CHAIN, self.rev)?;
        let expanded = self.expanded.directory(CHAIN, self.rev)?;
        ensure!(
            raw.iter()
                .all(|(name, entry)| expanded.get(name) == Some(entry))
                && expanded.keys().any(|name| generated(name)),
            "{}: service expansion must preserve input files and add generated output",
            self.label
        );
        let mark = verify_raw(
            &self.raw,
            CHAIN_PACKAGE,
            &raw,
            history,
            ServiceState::Succeeded,
        )?;
        check_unlinked(self.expanded.root())?;

        let expanded_info = serviceinfo(self.expanded.root(), ServiceState::Succeeded)?;
        self.expanded.attr(self.expanded.root(), "srcmd5", mark)?;
        self.expanded
            .attr(expanded_info, "lsrcmd5", history.digest)?;
        verify_result(&self.by_mark, CHAIN, &expanded, mark, history)?;

        let files = observed.verify_files(
            &format!("tree-{}", self.label),
            CHAIN_PACKAGE,
            self.rev,
            &raw,
            Some(&expanded),
            |name, entry| {
                let run = previous_run?;
                run.verified_file(&run.raw, name, entry)
            },
        )?;
        verify_info(&self.info, CHAIN, self.rev, &expanded, mark, None)?;
        Ok(RunTrees {
            raw,
            expanded,
            files,
            mark,
        })
    }
}

fn verify_raw<'doc>(
    sample: &'doc XmlSample<'_>,
    package: Package,
    files: &Entries<'_>,
    history: &Revision<'_>,
    state: ServiceState,
) -> Result<&'doc str> {
    check_unlinked(sample.root())?;
    ensure!(
        files.contains_key("_service") && files.keys().all(|name| !generated(name)),
        "{}: raw revision must contain its service definition and no generated files",
        sample.step.name
    );
    let ordinary_info = serviceinfo(sample.root(), state)?;
    let attribute = ordinary_info
        .attribute_node("xsrcmd5")
        .context("missing serviceinfo@xsrcmd5")?;
    let mark = attribute.value();
    // The mark writer and revision writer read wall time separately; a commit
    // crossing a second boundary may use the preceding second for its mark.
    let previous = history.number.checked_sub(1).filter(|number| *number != 0);
    ensure!(
        [history.time, history.time.saturating_sub(1)]
            .into_iter()
            .any(|second| mark == service_mark(package, second, previous, digests(files))),
        "{}: service mark does not match project, revision time, previous rev and files",
        sample.step.name
    );
    let raw_digest = original_tree(mark, digests(files));
    equals("history srcmd5", history.digest, &raw_digest)?;
    sample.attr(sample.root(), "srcmd5", &raw_digest)?;
    Ok(mark)
}

fn verify_result(
    sample: &XmlSample<'_>,
    package: &str,
    expected_files: &Entries<'_>,
    mark: &str,
    history: &Revision<'_>,
) -> Result<()> {
    // Unlike numeric expand=1, a direct lookup reads the stored /LSERVICE
    // back-reference instead of filling it from the selected user revision.
    check_unlinked(sample.root())?;
    let stored = sample.directory(package, mark)?;
    ensure!(
        stored == *expected_files,
        "{}: numeric and mark trees differ",
        sample.step.name
    );
    let info = serviceinfo(sample.root(), ServiceState::Stored)?;
    sample.attr(info, "lsrcmd5", history.digest)?;
    for name in ["rev", "srcmd5"] {
        sample.attr(sample.root(), name, mark)?;
    }
    Ok(())
}

fn verify_info(
    sample: &XmlSample<'_>,
    package: &str,
    rev: &str,
    entries: &Entries<'_>,
    effective: &str,
    local: Option<&str>,
) -> Result<()> {
    let root = sample.root();
    ensure!(
        root.attribute("package") == Some(package)
            && root.attribute("rev") == Some(rev)
            && optional_child(root, "error")?.is_none(),
        "{}: invalid sourceinfo for {package} rev={rev}",
        sample.step.name
    );
    sample.attr(root, "srcmd5", effective)?;
    equals(
        "real-file verifymd5",
        required(root, "verifymd5")?,
        &tree_digest(digests(entries)),
    )?;
    ensure!(
        root.attribute("lsrcmd5") == local,
        "{}: wrong local source reference",
        sample.step.name
    );
    Ok(())
}

fn verify_link(observed: &Observed<'_>, target: &RunTrees<'_>) -> Result<()> {
    let raw_sample = observed.xml("tree-linked-raw", "directory")?;
    let expanded_sample = observed.xml("tree-linked-expanded", "directory")?;
    let info = observed.xml("tree-linked-info", "sourceinfo")?;
    let raw = raw_sample.directory(LINK, "1")?;
    let local_digest = tree_digest(digests(&raw));
    let expanded_digest = linked_tree(target.mark, &local_digest);
    let expanded = expanded_sample.directory(LINK, &expanded_digest)?;
    let files = observed.verify_files(
        "tree-linked",
        LINK_PACKAGE,
        "1",
        &raw,
        Some(&expanded),
        |name, entry| target.verified_file(&target.expanded, name, entry),
    )?;
    let link = parse_xml(files.get("_link").context("missing _link file")?)?;
    let definition = link.root_element();
    ensure!(
        definition.has_tag_name("link")
            && definition.attribute("package") == Some(CHAIN)
            && definition.attribute("project").unwrap_or(PROJECT) == PROJECT
            && definition.attribute("rev") == Some(RERUN_REV)
            && !definition.children().any(|node| node.is_element()),
        "linked fixture must select the unpatched rerun tree"
    );
    let mut overlay: Entries<'_> = target.expanded.clone();
    overlay.extend(raw.iter().filter(|(name, _)| **name != "_link"));
    ensure!(
        overlay == expanded,
        "link expansion differs from the target tree and local overlay"
    );

    raw_sample.attr(raw_sample.root(), "srcmd5", &local_digest)?;
    let raw_link = linkinfo(raw_sample.root())?;
    raw_sample.attr(raw_link, "lsrcmd5", &local_digest)?;
    raw_sample.attr(raw_link, "srcmd5", target.mark)?;
    raw_sample.attr(raw_link, "xsrcmd5", &expanded_digest)?;
    expanded_sample.attr(expanded_sample.root(), "srcmd5", &expanded_digest)?;
    expanded_sample.attr(expanded_sample.root(), "rev", &expanded_digest)?;
    let expanded_link = linkinfo(expanded_sample.root())?;
    expanded_sample.attr(expanded_link, "lsrcmd5", &local_digest)?;
    expanded_sample.attr(expanded_link, "srcmd5", target.mark)?;
    verify_info(
        &info,
        LINK,
        "1",
        &expanded,
        &expanded_digest,
        Some(&local_digest),
    )
}

fn verify_merge(
    observed: &Observed<'_>,
    run: &RunTrees<'_>,
    final_revision: &Revision<'_>,
) -> Result<()> {
    let sample = observed.xml("tree-merged-raw", "directory")?;
    let merged = sample.directory(CHAIN, MERGED_REV)?;
    check_unlinked(sample.root())?;
    ensure!(
        optional_child(sample.root(), "serviceinfo")?.is_none(),
        "merge scheduled another service run"
    );
    let mut expected = run.expanded.clone();
    for (&name, entry) in &run.expanded {
        if generated(name) {
            expected.remove(name);
            let unprefixed = name
                .rsplit_once(':')
                .context("malformed generated filename")?
                .1;
            expected.insert(unprefixed, *entry);
        }
    }
    // The service definition is rewritten and is checked structurally below.
    expected.remove("_service");
    ensure!(
        expected
            .iter()
            .eq(merged.iter().filter(|(name, _)| **name != "_service")),
        "merge did not promote the generated files to ordinary files"
    );
    let files = observed.verify_files(
        "tree-merged",
        CHAIN_PACKAGE,
        MERGED_REV,
        &merged,
        None,
        |_, _| None,
    )?;
    verify_buildtime(
        run.files
            .get("_service")
            .context("missing original _service file")?,
        files
            .get("_service")
            .context("merge lost the buildtime service definition")?,
    )?;
    let digest = tree_digest(digests(&merged));
    equals("merge history srcmd5", final_revision.digest, &digest)?;
    sample.attr(sample.root(), "srcmd5", &digest)?;
    verify_commit(observed, "tree-merge", MERGED_REV, final_revision)
}

impl<'a> RunTrees<'a> {
    fn verified_file(
        &self,
        entries: &Entries<'_>,
        name: &str,
        entry: &Entry<'_>,
    ) -> Option<&'a [u8]> {
        if entries.get(name)? == entry {
            self.files.get(name).copied()
        } else {
            None
        }
    }
}

fn verify_buildtime(original: &[u8], merged: &[u8]) -> Result<()> {
    let original_doc = parse_xml(original)?;
    let merged_doc = parse_xml(merged)?;
    let original_root = original_doc.root_element();
    let merged_root = merged_doc.root_element();
    ensure!(
        original_root.has_tag_name("services") && merged_root.has_tag_name("services"),
        "invalid _service definition"
    );
    let mut expected = original_root
        .children()
        .filter(|node| node.has_tag_name("service") && node.attribute("mode") == Some("buildtime"));
    ensure!(
        expected.clone().next().is_some(),
        "fixture has no buildtime service"
    );
    for service in merged_root.children().filter(Node::is_element) {
        let original_service = expected
            .next()
            .context("merge kept a non-buildtime service")?;
        let normalize = |body| xml::normalize(body, &xml::Options::default(), &Rewrites::default());
        ensure!(
            normalize(&original[original_service.range()])?.canonical
                == normalize(&merged[service.range()])?.canonical,
            "merge changed the buildtime service definition"
        );
    }
    ensure!(
        expected.next().is_none(),
        "merge lost a buildtime service definition"
    );
    Ok(())
}

#[derive(Clone, Copy)]
enum ServiceState {
    Succeeded,
    Failed,
    Stored,
}

fn serviceinfo<'doc, 'body>(
    node: Node<'doc, 'body>,
    state: ServiceState,
) -> Result<Node<'doc, 'body>> {
    let info = child(node, "serviceinfo")?;
    let error = optional_child(info, "error")?;
    let (code, correct_error) = match state {
        ServiceState::Succeeded => (Some("succeeded"), error.is_none()),
        ServiceState::Failed => (
            Some("failed"),
            error
                .and_then(|node| node.text())
                .is_some_and(|text| !text.trim().is_empty()),
        ),
        ServiceState::Stored => (None, error.is_none()),
    };
    ensure!(
        info.attribute("code") == code && correct_error,
        "invalid serviceinfo for expected code {code:?}"
    );
    Ok(info)
}

fn linkinfo<'doc, 'body>(node: Node<'doc, 'body>) -> Result<Node<'doc, 'body>> {
    let info = child(node, "linkinfo")?;
    ensure!(
        info.attribute("project") == Some(PROJECT)
            && info.attribute("package") == Some(CHAIN)
            && info.attribute("rev") == Some(RERUN_REV)
            && info.attribute("error").is_none()
            && optional_child(node, "serviceinfo")?.is_none(),
        "invalid linkinfo for service-backed target"
    );
    Ok(info)
}

fn check_unlinked(node: Node<'_, '_>) -> Result<()> {
    ensure!(
        optional_child(node, "linkinfo")?.is_none(),
        "unexpected link in service tree"
    );
    Ok(())
}

fn generated(name: &str) -> bool {
    name.starts_with("_service:") || name.starts_with("_service_")
}

fn required<'doc>(node: Node<'doc, '_>, attribute: &str) -> Result<&'doc str> {
    node.attribute(attribute)
        .with_context(|| format!("missing {}@{attribute}", node.tag_name().name()))
}

fn child<'doc, 'body>(node: Node<'doc, 'body>, name: &str) -> Result<Node<'doc, 'body>> {
    optional_child(node, name)?.with_context(|| format!("missing <{name}>"))
}

fn optional_child<'doc, 'body>(
    node: Node<'doc, 'body>,
    name: &str,
) -> Result<Option<Node<'doc, 'body>>> {
    let mut children = node.children().filter(|node| node.has_tag_name(name));
    let first = children.next();
    ensure!(children.next().is_none(), "duplicate <{name}>");
    Ok(first)
}

fn parse_xml(bytes: &[u8]) -> Result<Document<'_>> {
    let text = std::str::from_utf8(bytes)?;
    Document::parse(text).map_err(|_| anyhow::anyhow!("invalid source tree XML"))
}

fn retained<'a>(step: &Step, response: &'a Response) -> Result<&'a [u8]> {
    ensure!(
        response.status == 200,
        "{}: HTTP {}",
        step.name,
        response.status
    );
    response
        .body
        .as_deref()
        .with_context(|| format!("{}: missing retained response body", step.name))
}

fn query_value<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query.split('&').find_map(|field| {
        let (name, value) = field.split_once('=')?;
        (name == key).then_some(value)
    })
}

fn equals(field: &str, actual: &str, expected: &str) -> Result<()> {
    ensure!(
        actual == expected,
        "{field}: inconsistent source tree reference"
    );
    Ok(())
}

fn valid_digest(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn md5(bytes: &[u8]) -> String {
    lowercase_hex(&Md5::digest(bytes))
}

fn digests<'a>(entries: &'a Entries<'_>) -> impl Iterator<Item = (&'a str, &'a str)> {
    entries.iter().map(|(&name, entry)| (name, entry.digest))
}

fn line(hash: &mut Md5, name: &str, digest: &str) {
    hash.update(digest);
    hash.update(b"  ");
    hash.update(name);
    hash.update(b"\n");
}

fn file_lines<'a>(hash: &mut Md5, files: impl IntoIterator<Item = (&'a str, &'a str)>) {
    for (name, digest) in files {
        line(hash, name, digest);
    }
}

// OBS BSSrcServer/Service.pm:76–116. A previous rev, if present, is not
// terminated by a delimiter; the very next byte is the first file's MD5.
fn service_mark<'a>(
    package: Package,
    second: u64,
    previous: Option<u32>,
    files: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> String {
    let mut hash = Md5::new();
    let Package { project, name } = package;
    hash.update(format!("sourceservice/{project}/{name}/{second}\n"));
    if let Some(previous) = previous {
        hash.update(previous.to_string());
    }
    file_lines(&mut hash, files);
    lowercase_hex(&hash.finalize())
}

fn tree_digest<'a>(files: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    let mut hash = Md5::new();
    file_lines(&mut hash, files);
    lowercase_hex(&hash.finalize())
}

fn original_tree<'a>(mark: &str, files: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    let mut hash = Md5::new();
    let mut mark = Some(mark);
    for (name, digest) in files {
        if name > "/SERVICE"
            && let Some(mark) = mark.take()
        {
            line(&mut hash, "/SERVICE", mark);
        }
        line(&mut hash, name, digest);
    }
    if let Some(mark) = mark {
        line(&mut hash, "/SERVICE", mark);
    }
    lowercase_hex(&hash.finalize())
}

fn linked_tree(target: &str, local: &str) -> String {
    // OBS BSSrcServer/Link.pm:638–645. Only the two tree references are hashed.
    tree_digest([("/LINK", target), ("/LOCAL", local)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_a_service_mark_from_another_revision() -> Result<()> {
        let source = r#"
kind = "http"
name = "service-directory"
identity = "alice"
request = { method = "GET", path = "/source/test/demo" }
expect = { status = 200 }
body = { kind = "xml" }
"#;
        let step: Step = toml::from_str(source)?;
        let files = Entries::from([(
            "_service",
            Entry {
                digest: "d41d8cd98f00b204e9800998ecf8427e",
                size: 0,
            },
        )]);
        let mark = service_mark(CHAIN_PACKAGE, 1000, Some(1), digests(&files));
        let digest = original_tree(&mark, digests(&files));
        let directory = |digest: &str, mark: &str| {
            format!(
                r#"<directory srcmd5="{digest}"><serviceinfo code="succeeded" xsrcmd5="{mark}"/></directory>"#
            )
        };
        let body = directory(&digest, &mark);
        let sample = XmlSample {
            step: &step,
            document: parse_xml(body.as_bytes())?,
        };
        let revision = Revision {
            number: 2,
            time: 1000,
            digest: &digest,
        };
        assert_eq!(
            verify_raw(
                &sample,
                CHAIN_PACKAGE,
                &files,
                &revision,
                ServiceState::Succeeded
            )?,
            mark
        );

        let stale = service_mark(CHAIN_PACKAGE, 998, Some(1), digests(&files));
        let body = directory(&digest, &stale);
        let sample = XmlSample {
            step: &step,
            document: parse_xml(body.as_bytes())?,
        };
        let error = verify_raw(
            &sample,
            CHAIN_PACKAGE,
            &files,
            &revision,
            ServiceState::Succeeded,
        )
        .expect_err("a stale mark must not validate against this revision");
        assert!(
            error
                .to_string()
                .contains("does not match project, revision time")
        );
        Ok(())
    }
}
