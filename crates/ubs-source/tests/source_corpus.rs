use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use md5::{Digest, Md5};
use serde::Deserialize;
use sha2::Sha256;
use ubs_db::source::revisions::{PseudoEntry, TreeEntry};
use ubs_model::types::{Sha256 as BlobDigest, SrcMd5};
use ubs_model::xml::Directory;
use ubs_model::xml::directory::{DirectoryItem, DirectorySource, ServiceInfo};
use ubs_source::manifest::{link_digest, tree_digest};

const CORPUS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/source-corpus");
const MAX_FILE: u64 = 1024 * 1024;
const MAX_BYTE_CORPUS: u64 = 8 * MAX_FILE;
const PERMISSIVE: &[&str] = &[
    "MIT",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "Apache-2.0",
    "ISC",
    "Zlib",
    "0BSD",
    "Unlicense",
    "MulanPSL-2.0",
];

#[derive(Deserialize)]
struct Sample {
    id: String,
    source: String,
    rev: String,
    license: Option<String>,
    version: String,
    covers: Vec<String>,
    sha256: BTreeMap<PathBuf, String>,
}

fn read(path: &Path) -> Vec<u8> {
    fs::read(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn lower_hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        write!(&mut text, "{b:02x}").expect("write to String");
    }
    text
}

fn directory(path: &Path) -> Directory {
    let bytes = read(path);
    let text = str::from_utf8(&bytes)
        .unwrap_or_else(|error| panic!("{}: upstream XML is not UTF-8: {error}", path.display()));
    quick_xml::de::from_str(text).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn identity(source: Option<&DirectorySource>) -> Option<&SrcMd5> {
    match source {
        Some(DirectorySource::Digest(digest)) => Some(digest),
        _ => None,
    }
}

fn entries(directory: &Directory) -> Vec<TreeEntry> {
    // Directories expose an OBS MD5 per file, not the content store's SHA-256.
    let unused: BlobDigest = "0000000000000000000000000000000000000000000000000000000000000000"
        .parse()
        .expect("fixed SHA-256 for a checksum-only manifest");
    directory
        .items
        .iter()
        .filter_map(|item| {
            let DirectoryItem::Entry(entry) = item else {
                return None;
            };
            let name = entry.name.as_deref().expect("file name");
            let md5 = entry
                .md5
                .clone()
                .unwrap_or_else(|| panic!("{name}: missing MD5"));
            Some(match name {
                "/LINK" | "/LOCAL" | "/SERVICE" | "/LSERVICE" | "/LXSERVICE" => TreeEntry::Pseudo {
                    kind: match name {
                        "/LINK" => PseudoEntry::Link,
                        "/LOCAL" => PseudoEntry::Local,
                        "/SERVICE" => PseudoEntry::Service,
                        "/LSERVICE" => PseudoEntry::LService,
                        _ => PseudoEntry::LxService,
                    },
                    md5,
                },
                _ => TreeEntry::File {
                    name: name
                        .try_into()
                        .unwrap_or_else(|error| panic!("{name}: {error}")),
                    md5,
                    sha256: unused.clone(),
                    size: entry.size.unwrap_or_else(|| panic!("{name}: missing size")),
                },
            })
        })
        .collect()
}

fn check_manifests(path: &Path) -> (Vec<TreeEntry>, Vec<TreeEntry>) {
    let original = directory(&path.join("upstream.xml"));
    let mut raw = entries(&original);
    let id = path.display();
    let srcmd5 =
        identity(original.srcmd5.as_ref()).unwrap_or_else(|| panic!("{id}: missing srcmd5"));
    if let Some(mark) = service_info(&original).and_then(|info| info.xsrcmd5.as_ref()) {
        // OBS exposes /SERVICE in serviceinfo rather than as a visible file.
        raw.push(TreeEntry::Pseudo {
            kind: PseudoEntry::Service,
            md5: mark.as_str().parse().expect("OBS service mark is MD5"),
        });
    }
    assert_eq!(&tree_digest(&raw), srcmd5, "{id}: unexpanded file list");

    let expanded_path = path.join("expanded.xml");
    if !expanded_path.exists() {
        return (raw, Vec::new());
    }
    let expanded = directory(&expanded_path);
    let expanded_entries = entries(&expanded);
    let link = original.items.iter().find_map(|item| match item {
        DirectoryItem::LinkInfo(info) => Some(info),
        _ => None,
    });
    let expanded_input = if let Some(link) = link {
        let target =
            identity(link.srcmd5.as_ref()).unwrap_or_else(|| panic!("{id}: missing target"));
        let local = link
            .lsrcmd5
            .as_ref()
            .unwrap_or_else(|| panic!("{id}: missing lsrcmd5"));
        let expected = link
            .xsrcmd5
            .as_ref()
            .unwrap_or_else(|| panic!("{id}: missing xsrcmd5"));
        assert_eq!(local, srcmd5, "{id}: lsrcmd5");
        assert_eq!(&link_digest(target, local), expected, "{id}: xsrcmd5");
        expected
    } else {
        srcmd5
    };
    let expected = if let Some(service) = service_info(&expanded) {
        let original_service =
            service_info(&original).unwrap_or_else(|| panic!("{id}: missing original serviceinfo"));
        assert_eq!(original_service.code.as_deref(), Some("succeeded"), "{id}");
        assert_eq!(
            service.lsrcmd5.as_ref(),
            Some(srcmd5),
            "{id}: service input"
        );
        if link.is_some() {
            assert_eq!(
                service.lxsrcmd5.as_ref(),
                Some(expanded_input),
                "{id}: linked service input"
            );
        } else {
            let files = manifests_files(&expanded_entries);
            assert!(
                files.keys().any(|name| name.starts_with("_service:")),
                "{id}: no generated service file"
            );
            for (name, attributes) in manifests_files(&raw) {
                assert_eq!(
                    files.get(name),
                    Some(&attributes),
                    "{id}: service changed {name}"
                );
            }
        }
        original_service
            .xsrcmd5
            .as_ref()
            .unwrap_or_else(|| panic!("{id}: missing service xsrcmd5"))
    } else {
        assert!(link.is_some(), "{id}: expansion has no link or service");
        expanded_input
    };
    assert_eq!(
        identity(expanded.srcmd5.as_ref()),
        Some(expected),
        "{id}: expanded identity"
    );
    (raw, expanded_entries)
}

fn service_info(directory: &Directory) -> Option<&ServiceInfo> {
    directory.items.iter().find_map(|item| match item {
        DirectoryItem::ServiceInfo(info) => Some(info),
        _ => None,
    })
}

fn manifests_files(entries: &[TreeEntry]) -> BTreeMap<&str, (&str, u64)> {
    entries
        .iter()
        .filter_map(|entry| match entry {
            TreeEntry::File {
                name, md5, size, ..
            } => Some((name.as_str(), (md5.as_str(), *size))),
            _ => None,
        })
        .collect()
}

fn check_sample(root: &Path, sample: &Sample) -> u64 {
    assert!(!sample.source.is_empty() && !sample.rev.is_empty() && !sample.version.is_empty());
    assert!(
        !sample.covers.is_empty(),
        "{}: no coverage categories",
        sample.id
    );
    assert!(
        sample.sha256.contains_key(Path::new("upstream.xml")),
        "{}: unpinned manifest",
        sample.id
    );
    let path = root.join(&sample.id);
    let (raw, expanded) = check_manifests(&path);
    if path.join("expanded.xml").exists() {
        assert!(
            sample.sha256.contains_key(Path::new("expanded.xml")),
            "{}: unpinned expansion",
            sample.id
        );
    }
    let raw = manifests_files(&raw);
    let expanded = manifests_files(&expanded);
    let mut complete = BTreeSet::new();
    let mut size = 0;
    for (relative, expected) in &sample.sha256 {
        let bytes = read(&path.join(relative));
        assert_eq!(
            lower_hex(&Sha256::digest(&bytes)),
            *expected,
            "{}",
            path.join(relative).display()
        );
        if let Some(name) = relative
            .strip_prefix("files")
            .ok()
            .or_else(|| relative.strip_prefix("metadata/expanded").ok())
            .or_else(|| relative.strip_prefix("metadata").ok())
        {
            let name = name.to_str().expect("indexed artifact name is UTF-8");
            let actual = lower_hex(&Md5::digest(&bytes));
            let length = u64::try_from(bytes.len()).expect("artifact length fits in u64");
            let manifest = if relative.starts_with("metadata/expanded") {
                &expanded
            } else {
                &raw
            };
            assert_eq!(
                manifest.get(name),
                Some(&(actual.as_str(), length)),
                "{}: {name} does not match its recorded manifest",
                sample.id
            );
            if relative.starts_with("files") {
                assert!(length <= MAX_FILE, "{}: {name} exceeds 1 MiB", sample.id);
                assert!(complete.insert(name));
                size += length;
            }
        }
    }
    if path.join("files").exists() {
        assert!(
            sample
                .license
                .as_deref()
                .is_some_and(|id| PERMISSIVE.contains(&id)),
            "{}: byte-complete sample needs a verified permissive license",
            sample.id
        );
        assert_eq!(
            complete,
            raw.keys().copied().collect(),
            "{}: incomplete raw tree",
            sample.id
        );
        assert_eq!(
            fs::read_dir(path.join("files"))
                .expect("read byte-complete tree")
                .count(),
            complete.len(),
            "{}: unpinned file",
            sample.id
        );
    }
    size
}

#[test]
fn recorded_distributions_match_obs() {
    let mut size = 0;
    for (distro, minimum) in [("opensuse", 20), ("openeuler", 10)] {
        let root = Path::new(CORPUS).join(distro);
        let samples: Vec<Sample> = serde_json::from_slice(&read(&root.join("index.json"))).unwrap();
        let ids: BTreeSet<_> = samples.iter().map(|sample| sample.id.as_str()).collect();
        assert_eq!(ids.len(), samples.len(), "{distro}: duplicate sample ID");
        assert!(
            ids.len() >= minimum,
            "{distro}: expected at least {minimum} samples, found {}",
            ids.len()
        );
        let coverage: &[(&str, usize)] = if distro == "opensuse" {
            &[
                ("release-manifest", 6),
                ("multibuild", 4),
                ("branch", 4),
                ("generated", 4),
                ("obscpio", 3),
                ("patchinfo", 2),
                ("latin1", 2),
            ]
        } else {
            &[("byte-complete", 4)]
        };
        for &(tag, count) in coverage {
            let found = samples
                .iter()
                .filter(|sample| sample.covers.iter().any(|cover| cover == tag))
                .count();
            assert!(
                found >= count,
                "{distro}: expected at least {count} {tag} samples, found {found}"
            );
        }
        size += samples
            .iter()
            .map(|sample| check_sample(&root, sample))
            .sum::<u64>();
    }
    assert!(
        size <= MAX_BYTE_CORPUS,
        "byte-complete corpus exceeds 8 MiB"
    );
}

#[test]
#[ignore = "weekly live manifest corpus; prepare with record.sh --full"]
fn full_dataset() {
    let root = std::env::var_os("UBS_SOURCE_CORPUS_DIR").expect("set UBS_SOURCE_CORPUS_DIR");
    let paths: Vec<_> = fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.join("upstream.xml").is_file())
        .collect();
    assert!(!paths.is_empty(), "manifest sweep downloaded no packages");
    for path in paths {
        check_manifests(&path);
    }
}
