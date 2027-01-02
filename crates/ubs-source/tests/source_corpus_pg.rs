#[path = "support/srcstore_pg.rs"]
mod srcstore_pg;
mod support;

use std::collections::{BTreeMap, btree_map::Entry};
use std::fs;
use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::http::{Method, StatusCode};
use serde::Deserialize;
use ubs_db::source::packages::Package;
use ubs_db::source::projects::Project;
use ubs_db::source::revisions::{
    PgSources, PseudoEntry, SourceRepository, SourceRevision, TreeEntry,
};
use ubs_model::types::{FileName, Md5, Rev, SrcMd5, VRev};
use ubs_model::xml::Directory;
use ubs_model::xml::directory::{DirectoryItem, DirectorySource, LinkInfo};
use ubs_source::{
    self,
    manifest::{link_digest, tree_digest, verify_digest},
    srcstore::SrcstoreState,
};
use ubs_storage_client::v1::{CommitTarget, ExpandRequest, ExpandResponse, encode_binary_name};

use srcstore_pg::Fixture;

const CORPUS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/source-corpus");

#[derive(Deserialize)]
struct Sample {
    id: String,
    source: String,
    version: String,
    covers: Vec<String>,
}

#[derive(Deserialize)]
struct ExpectedRevision {
    version: String,
    vrev: VRev,
}

struct CommittedSample {
    path: PathBuf,
    project: Project,
    package: Package,
    raw: Directory,
    srcmd5: SrcMd5,
    base_expansion: bool,
    historical_service: bool,
}

type Files = BTreeMap<FileName, (Md5, u64)>;

fn read(path: &Path) -> Vec<u8> {
    fs::read(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn directory(path: &Path) -> Directory {
    let xml =
        fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    quick_xml::de::from_str(&xml).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn identity(directory: &Directory) -> &SrcMd5 {
    let Some(DirectorySource::Digest(digest)) = &directory.srcmd5 else {
        panic!("expected a source-tree digest, got {:?}", directory.srcmd5);
    };
    digest
}

fn link_info(directory: &Directory) -> Option<&LinkInfo> {
    directory.items.iter().find_map(|item| match item {
        DirectoryItem::LinkInfo(link) => Some(link),
        _ => None,
    })
}

fn service_mark(directory: &Directory) -> Option<&SrcMd5> {
    directory.items.iter().find_map(|item| match item {
        DirectoryItem::ServiceInfo(info) => info.xsrcmd5.as_ref(),
        _ => None,
    })
}

fn listed_files(directory: &Directory) -> Files {
    let mut files = Files::new();
    for item in &directory.items {
        if let DirectoryItem::Entry(entry) = item {
            let name = entry.name.as_deref().expect("upstream filename");
            if !name.starts_with('/') {
                let old = files.insert(
                    name.parse().expect("valid source filename"),
                    (
                        entry.md5.clone().expect("upstream file checksum"),
                        entry.size.expect("upstream file size"),
                    ),
                );
                assert!(old.is_none(), "duplicate upstream entry {name}");
            }
        }
    }
    files
}

fn stored_files(entries: &[TreeEntry]) -> Files {
    entries
        .iter()
        .filter_map(|entry| match entry {
            TreeEntry::File {
                name, md5, size, ..
            } => Some((name.clone(), (md5.clone(), *size))),
            _ => None,
        })
        .collect()
}

fn source_coordinates(source: &str) -> (&str, &str) {
    let url = source.split_once('?').map_or(source, |(url, _)| url);
    let (project, package) = url.rsplit_once('/').expect("source URL names a package");
    if let Some((_, obs_project)) = project.rsplit_once("/source/") {
        (obs_project, package)
    } else {
        (
            "openEuler:Corpus",
            package.strip_suffix(".git").expect("Git repository URL"),
        )
    }
}

fn configure(state: SrcstoreState) -> SrcstoreState {
    #[cfg(feature = "testing")]
    let state = state.with_ungated_spec_recipes();
    state
}

fn expected_revision(path: &Path) -> ExpectedRevision {
    let [expected]: [ExpectedRevision; 1] = serde_json::from_slice(&read(path))
        .unwrap_or_else(|error| panic!("{}: commitinfo oracle: {error}", path.display()));
    expected
}

fn check_commitinfo(actual: &SourceRevision, expected: &ExpectedRevision, path: &Path) {
    assert_eq!(
        (actual.version.as_deref(), actual.vrev.as_ref()),
        (Some(expected.version.as_str()), Some(&expected.vrev)),
        "{}: upstream commitinfo",
        path.display(),
    );
}

async fn tree(fixture: &Fixture, package: &Package, srcmd5: &SrcMd5) -> Vec<TreeEntry> {
    let mut conn = fixture
        .db()
        .pool()
        .acquire()
        .await
        .expect("checkout PostgreSQL connection");
    PgSources
        .get_tree(&mut conn, package.id, srcmd5)
        .await
        .expect("read source tree")
        .unwrap_or_else(|| panic!("{}: tree {srcmd5} not registered", package.name))
}

async fn expand(
    fixture: &Fixture,
    project: &Project,
    package: &Package,
    srcmd5: &SrcMd5,
    linkrev: Option<&str>,
) -> ExpandResponse {
    let uri = format!("/v1/package/{}/{}/expand", project.name, package.name);
    let request = ExpandRequest {
        srcmd5: srcmd5.clone(),
        linkrev: linkrev.map(str::to_owned),
    };
    fixture
        .request(
            Method::POST,
            &uri,
            Body::from(serde_json::to_vec(&request).expect("encode expansion request")),
            &[StatusCode::OK],
        )
        .await
}

#[tokio::test]
async fn commits_and_expands_byte_complete_upstream_trees() {
    let fixture = Fixture::start_with(configure).await;
    for distro in ["opensuse", "openeuler"] {
        let root = Path::new(CORPUS).join(distro);
        let samples: Vec<Sample> = serde_json::from_slice(&read(&root.join("index.json")))
            .unwrap_or_else(|error| panic!("{distro} corpus index: {error}"));
        let mut projects = BTreeMap::new();
        let mut packages = BTreeMap::new();
        let mut committed = Vec::new();
        let mut commitinfo_goldens = 0;
        for sample in samples {
            let path = root.join(&sample.id);
            let files = path.join("files");
            if !files.is_dir() {
                // metadata/ contains handpicked parser inputs, not a commit tree.
                continue;
            }
            let raw = directory(&path.join("upstream.xml"));
            let listed = listed_files(&raw);
            let (project_name, package_name) = source_coordinates(&sample.source);
            let project = match projects.entry(project_name.to_owned()) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => entry.insert(fixture.project(project_name, None).await),
            };
            let (package, revision_count) =
                match packages.entry((project_name.to_owned(), package_name.to_owned())) {
                    Entry::Occupied(entry) => entry.into_mut(),
                    Entry::Vacant(entry) => entry.insert((
                        fixture
                            .package(project, &package_name.parse().expect("valid package name"))
                            .await,
                        0,
                    )),
                };
            *revision_count += 1;
            let mut entries = Vec::with_capacity(listed.len());
            let paths = fs::read_dir(&files).expect("read fixture files");
            assert_eq!(paths.count(), listed.len(), "{}: raw file set", sample.id);
            for (name, (expected_md5, expected_size)) in &listed {
                let content = read(&files.join(name.as_str()));
                assert_eq!(
                    content.len() as u64,
                    *expected_size,
                    "{}: {name}",
                    sample.id
                );
                let entry = fixture
                    .upload(project, package, name.clone(), Body::from(content))
                    .await;
                assert_eq!(&entry.md5, expected_md5, "{}: {name}", sample.id);
                entries.push(entry);
            }
            let (rev, srcmd5) = fixture
                .commit(project, package, CommitTarget::Revision, entries)
                .await;
            assert_eq!(
                rev,
                Some(Rev::new(*revision_count)),
                "{}: recorded revision order",
                sample.id
            );
            let mut persisted = tree(&fixture, package, &srcmd5).await;
            assert_eq!(
                stored_files(&persisted),
                listed,
                "{}: persisted source tree",
                sample.id,
            );
            let mark = service_mark(&raw);
            if let Some(mark) = mark {
                // Live commits do not import the upstream service run history.
                // Its hidden marker still needs to give the recorded identity.
                assert_eq!(
                    verify_digest(&persisted),
                    srcmd5,
                    "{}: committed visible tree",
                    sample.id
                );
                persisted.push(TreeEntry::Pseudo {
                    kind: PseudoEntry::Service,
                    md5: mark.as_str().parse().expect("OBS service mark is MD5"),
                });
                assert_eq!(
                    &tree_digest(&persisted),
                    identity(&raw),
                    "{}: historical service identity",
                    sample.id
                );
            } else {
                assert_eq!(&srcmd5, identity(&raw), "{}: unexpanded srcmd5", sample.id);
            }
            let history = fixture.history(package).await;
            assert_eq!(
                history.len() as u64,
                *revision_count,
                "{}: persisted history length",
                sample.id
            );
            let actual = history
                .iter()
                .find(|row| Some(row.rev) == rev)
                .expect("committed revision in history");
            assert_eq!(actual.srcmd5, srcmd5, "{}: revision history", sample.id);
            if path.join("expect.json").is_file() {
                let expected = expected_revision(&path.join("expect.json"));
                assert_eq!(
                    expected.version, sample.version,
                    "{}: oracle version",
                    sample.id
                );
                // The default build lacks the test-only opt-in to spec recipes.
                if cfg!(feature = "testing") {
                    check_commitinfo(actual, &expected, &path);
                }
                commitinfo_goldens += 1;
            }
            let historical_service = mark.is_some();
            committed.push(CommittedSample {
                path,
                project: project.clone(),
                package: package.clone(),
                raw,
                srcmd5,
                base_expansion: sample.covers.iter().any(|cover| cover == "linkrev=base"),
                historical_service,
            });
        }
        assert!(
            !committed.is_empty(),
            "{distro}: no byte-complete source trees replayed"
        );
        assert_ne!(
            commitinfo_goldens, 0,
            "{distro}: no complete commitinfo oracle replayed"
        );
        let mut link_replays = 0;
        for sample in &committed {
            link_replays += usize::from(check_expansion(&fixture, sample, &committed).await);
        }
        if distro == "opensuse" {
            assert!(
                link_replays >= 2,
                "expected at least two complete upstream link/target pairs"
            );
        }
    }
    fixture.close().await;
}

#[cfg(feature = "testing")]
#[tokio::test]
#[ignore = "weekly openEuler recipe sweep; prepare with the corpus recorder"]
async fn full_dataset() {
    let root = std::env::var_os("UBS_SOURCE_CORPUS_DIR").expect("set UBS_SOURCE_CORPUS_DIR");
    let fixture = Fixture::start_with(configure).await;
    let project = fixture.project("openEuler:WeeklyCorpus", None).await;
    let mut compared = 0;
    for record in fs::read_dir(root).expect("read the recorded openEuler corpus") {
        let path = record.expect("read package corpus entry").path();
        let oracle = path.join("expect.json");
        if !oracle.is_file() {
            continue;
        }
        let package = directory(&path.join("upstream.xml"))
            .name
            .expect("upstream directory names the package")
            .parse()
            .expect("valid package name");
        let package = fixture.package(&project, &package).await;
        let expected = expected_revision(&oracle);
        let mut entries = Vec::new();
        // The weekly recorder retains only recipe inputs. This commit tests recipe
        // detection and version/release extraction, not the upstream tree identity.
        for record in fs::read_dir(path.join("metadata"))
            .unwrap_or_else(|error| panic!("{}: missing recipe inputs: {error}", path.display()))
        {
            let record = record.expect("read recipe input path");
            let name = record
                .file_name()
                .into_string()
                .expect("UTF-8 recipe filename")
                .parse()
                .expect("valid recipe filename");
            entries.push(
                fixture
                    .upload(&project, &package, name, Body::from(read(&record.path())))
                    .await,
            );
        }
        assert!(!entries.is_empty(), "{}: no recipe inputs", path.display());
        fixture
            .commit(&project, &package, CommitTarget::Revision, entries)
            .await;
        let history = fixture.history(&package).await;
        let [actual] = history.as_slice() else {
            panic!("{}: expected one revision, got {history:?}", path.display());
        };
        check_commitinfo(actual, &expected, &path);
        compared += 1;
    }
    assert_ne!(compared, 0, "weekly corpus has no commitinfo oracles");
    fixture.close().await;
}

async fn check_expansion(
    fixture: &Fixture,
    sample: &CommittedSample,
    committed: &[CommittedSample],
) -> bool {
    let id = sample.path.display();
    let expanded_path = sample.path.join("expanded.xml");
    if !expanded_path.is_file() {
        if link_info(&sample.raw).is_none() && !sample.path.join("files/_link").exists() {
            let actual = expand(
                fixture,
                &sample.project,
                &sample.package,
                &sample.srcmd5,
                None,
            )
            .await;
            assert_eq!(actual.error, None, "{id}: unlinked expansion");
            assert!(actual.hops.is_empty(), "{id}: unexpected link hops");
            assert_eq!(actual.xsrcmd5, sample.srcmd5, "{id}: unlinked expansion");
            assert_eq!(
                actual.verifymd5.as_ref(),
                Some(&sample.srcmd5),
                "{id}: file digest"
            );
        }
        return false;
    }
    let expected = directory(&expanded_path);
    let link = link_info(&sample.raw)
        .or_else(|| link_info(&expected))
        .expect("linkinfo");
    let Some(DirectorySource::Digest(target_md5)) = &link.srcmd5 else {
        panic!("{id}: missing upstream target checksum");
    };
    let target = committed.iter().find(|target| {
        &target.srcmd5 == target_md5
            && link.project.as_ref().unwrap_or(&sample.project.name) == &target.project.name
            && link
                .package
                .as_ref()
                .map_or(sample.package.name.as_str(), |package| package.as_str())
                == target.package.name.as_str()
    });
    let Some(target) = target else {
        // The offline gate still checks the identities of these expansions. A
        // PostgreSQL replay also needs the byte-complete upstream target.
        return false;
    };
    let upstream_local = link
        .lsrcmd5
        .as_ref()
        .expect("upstream unexpanded link checksum");
    assert_eq!(
        identity(&sample.raw),
        upstream_local,
        "{id}: upstream lsrcmd5"
    );
    let expected_digest = if sample.historical_service {
        // The apply/delete cassette comes from an OBS revision with a prior
        // service run. Compare its actual expanded file set, but use the
        // locally committed source identity for the projected link markers.
        link_digest(target_md5, &sample.srcmd5)
    } else {
        identity(&expected).clone()
    };
    let actual = expand(
        fixture,
        &sample.project,
        &sample.package,
        &sample.srcmd5,
        sample.base_expansion.then_some("base"),
    )
    .await;
    assert_eq!(actual.error, None, "{id}: {actual:?}");
    assert_eq!(actual.xsrcmd5, expected_digest, "{id}: expanded srcmd5");
    if !sample.historical_service
        && let Some(xsrcmd5) = &link.xsrcmd5
    {
        assert_eq!(&actual.xsrcmd5, xsrcmd5, "{id}: linkinfo xsrcmd5");
    }
    let hop = actual.hops.first().expect("expansion resolved a target");
    assert_eq!(
        (&hop.project, &hop.package),
        (&target.project.name, &target.package.name),
        "{id}: link target"
    );
    assert_eq!(&hop.srcmd5, target_md5, "{id}: link target checksum");
    let entries = tree(fixture, &sample.package, &actual.xsrcmd5).await;
    assert_eq!(
        stored_files(&entries),
        listed_files(&expected),
        "{id}: expanded file MD5s and sizes"
    );
    for (marker, expected) in [
        (PseudoEntry::Local, &sample.srcmd5),
        (PseudoEntry::Link, target_md5),
    ] {
        assert!(entries.iter().any(|entry| matches!(entry,
            TreeEntry::Pseudo { kind, md5 } if *kind == marker && md5.as_str() == expected.as_str()
        )), "{id}: stored {}", marker.as_str());
    }
    true
}

#[tokio::test]
async fn obscpio_blobs_are_opaque_to_storage_and_branch_expansion() {
    let fixture = Fixture::start_with(configure).await;
    let project = fixture.project("Corpus-Obscpio", None).await;
    let target = fixture
        .package(&project, &"target".parse().expect("target name"))
        .await;
    let branch = fixture
        .package(&project, &"branch".parse().expect("branch name"))
        .await;
    let name: FileName = "snapshot.obscpio".parse().expect("file name");
    // Deliberately mergeable as text, so this catches treating .obscpio as a text file.
    let base = b"first\nkeep one\nkeep two\nkeep three\nlast\n";
    let mine = b"local first\nkeep one\nkeep two\nkeep three\nlast\n";
    let theirs = b"first\nkeep one\nkeep two\nkeep three\ntarget last\n";
    let entry = fixture
        .upload(&project, &target, name.clone(), Body::from(&base[..]))
        .await;
    let (_, base_md5) = fixture
        .commit(&project, &target, CommitTarget::Revision, vec![entry])
        .await;
    let xml = format!(
        r#"<link package="target" baserev="{base_md5}"><patches><branch/></patches></link>"#
    );
    let link = fixture
        .upload(
            &project,
            &branch,
            "_link".parse().expect("link file name"),
            Body::from(xml),
        )
        .await;
    let archive = fixture
        .upload(&project, &branch, name.clone(), Body::from(&mine[..]))
        .await;
    let archive_md5 = archive.md5.clone();
    let (_, local) = fixture
        .commit(
            &project,
            &branch,
            CommitTarget::Revision,
            vec![link, archive],
        )
        .await;
    let clean = expand(&fixture, &project, &branch, &local, None).await;
    assert_eq!(clean.error, None);
    assert_eq!(
        stored_files(&tree(&fixture, &branch, &clean.xsrcmd5).await),
        Files::from([(name.clone(), (archive_md5.clone(), mine.len() as u64))]),
    );
    let uri = format!(
        "/v1/src/{}/{}/{archive_md5}/{}",
        project.name,
        branch.name,
        encode_binary_name(&name)
    );
    let downloaded = fixture
        .send(Method::GET, &uri, Body::empty(), &[StatusCode::OK], 1024)
        .await;
    assert_eq!(downloaded.as_ref(), mine);

    let entry = fixture
        .upload(&project, &target, name, Body::from(&theirs[..]))
        .await;
    fixture
        .commit(&project, &target, CommitTarget::Revision, vec![entry])
        .await;
    let conflict = expand(&fixture, &project, &branch, &local, None).await;
    assert_eq!(
        conflict.error.as_deref(),
        Some("conflict in file snapshot.obscpio")
    );
    assert!(conflict.verifymd5.is_none());
    let entries = tree(&fixture, &branch, &conflict.xsrcmd5).await;
    assert_eq!(
        entries.iter().map(TreeEntry::name).collect::<Vec<_>>(),
        ["_linkerror"]
    );
    fixture.close().await;
}
