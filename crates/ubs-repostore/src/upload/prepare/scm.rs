//! Verify pinned Git revisions and publish only inert, reconstructed mirror data.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, BufReader, Read as _, Write as _},
    os::fd::AsRawFd as _,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use anyhow::{Context as _, Result, ensure};
use flate2::{Compression, bufread::GzDecoder, write::GzEncoder};
use sha2::{Digest as _, Sha256};
use tar::{Archive, Builder, EntryType, Header};
use tempfile::TempDir;
use tokio::{process::Command, time::timeout};
use ubs_model::yocto::YoctoSourceRevision;
use ubs_storage_client::cache::CacheMetadata;

const MAX_ENTRIES: usize = 131_072;
const MAX_PATH_BYTES: usize = 4096;
const MAX_PAX_BYTES: u64 = 16 * 1024;
const MAX_PACKED_REFS_BYTES: u64 = 32 * 1024 * 1024;
const GIT_TIMEOUT: Duration = Duration::from_secs(120);

pub(super) struct Mirror {
    file: File,
    pub(super) metadata: CacheMetadata,
}

impl Mirror {
    // The unnamed file is held open through publication, including a cache retry.
    pub(super) fn path(&self) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", self.file.as_raw_fd()))
    }
}

/// Source bytes were verified against the staging manifest before this call.
/// The archive is not extracted wholesale and is never sent to cachestore as-is.
pub(super) async fn verify(
    root: &Path,
    source: &Path,
    revisions: &[&YoctoSourceRevision],
    max_bytes: u64,
) -> Result<Mirror> {
    let pins = Pins::new(revisions)?;
    let root = root.to_owned();
    let source = source.to_owned();
    let repo = tokio::task::spawn_blocking({
        let head = pins.head();
        move || Repository::read(&source, &head, max_bytes)
    })
    .await
    .context("join Git mirror reader")??;
    timeout(GIT_TIMEOUT, repo.verify_pins(&pins))
        .await
        .context("Git mirror validation timed out")??;
    tokio::task::spawn_blocking(move || repo.pack(&root, max_bytes))
        .await
        .context("join Git mirror writer")?
}

struct Pins<'a> {
    hash_len: usize,
    revisions: BTreeSet<&'a str>,
    branches: BTreeSet<(&'a str, &'a str)>,
}

impl<'a> Pins<'a> {
    fn new(revisions: &[&'a YoctoSourceRevision]) -> Result<Self> {
        let hash_len = revisions
            .first()
            .context("missing Git mirror pins")?
            .revision
            .len();
        ensure!(
            matches!(hash_len, 40 | 64),
            "Git mirror requires complete commit IDs"
        );
        let mut pins = Self {
            hash_len,
            revisions: BTreeSet::new(),
            branches: BTreeSet::new(),
        };
        for pin in revisions {
            ensure!(
                is_hex(&pin.revision, hash_len),
                "invalid pinned Git commit ID"
            );
            pins.revisions.insert(pin.revision.as_str());
            if let Some(branch) = &pin.branch {
                ensure!(valid_ref_suffix(branch), "invalid pinned Git branch");
                pins.branches.insert((pin.revision.as_str(), branch));
            }
        }
        Ok(pins)
    }

    fn head(&self) -> Head {
        let value = if let Some((_, branch)) = self.branches.first() {
            format!("ref: refs/heads/{branch}\n")
        } else {
            format!("{}\n", self.revisions.first().copied().unwrap_or_default())
        };
        Head {
            value,
            hash_len: self.hash_len,
        }
    }
}

struct Head {
    value: String,
    hash_len: usize,
}

struct Repository {
    dir: TempDir,
    // Only files explicitly selected and written by the validator may be packed.
    files: BTreeSet<String>,
}

impl Repository {
    fn read(source: &Path, head: &Head, max_bytes: u64) -> Result<Self> {
        let dir = tempfile::Builder::new()
            .prefix("ubs-yocto-scm-")
            .tempdir()?;
        let mut repo = Self {
            dir,
            files: BTreeSet::new(),
        };
        fs::create_dir(repo.dir.path().join("objects"))?;
        fs::create_dir(repo.dir.path().join("refs"))?;
        let mut scratch = String::new();
        let mut extended_path = None;
        let input = BufReader::new(File::open(source)?);
        let expansion_limit = max_bytes
            .checked_add(1)
            .context("invalid mirror byte limit")?;
        let mut archive = Archive::new(GzDecoder::new(input).take(expansion_limit));
        let mut packed_refs = false;
        for (index, entry) in archive.entries()?.raw(true).enumerate() {
            ensure!(
                index < MAX_ENTRIES,
                "Git mirror archive has too many entries"
            );
            let mut entry = entry?;
            match entry.header().entry_type() {
                EntryType::GNULongName => {
                    ensure!(
                        entry.size() <= MAX_PATH_BYTES as u64 + 1,
                        "oversized Git mirror path"
                    );
                    let mut bytes = Vec::new();
                    entry.read_to_end(&mut bytes)?;
                    let path = bytes
                        .strip_suffix(b"\0")
                        .context("invalid Git mirror path record")?;
                    set_path(&mut extended_path, std::str::from_utf8(path)?)?;
                    continue;
                }
                EntryType::XHeader => {
                    ensure!(
                        entry.size() <= MAX_PAX_BYTES,
                        "oversized Git mirror extensions"
                    );
                    if let Some(extensions) = entry.pax_extensions()? {
                        for ext in extensions {
                            let ext = ext?;
                            match ext.key()? {
                                "path" => set_path(&mut extended_path, ext.value()?)?,
                                "size" | "linkpath" => anyhow::bail!(
                                    "Git mirror archive has unsupported layout extensions"
                                ),
                                key if key.starts_with("GNU.sparse") => {
                                    anyhow::bail!("Git mirror archive has sparse entries")
                                }
                                _ => {}
                            }
                        }
                    }
                    continue;
                }
                EntryType::XGlobalHeader => {
                    anyhow::bail!("Git mirror archive has global layout extensions");
                }
                EntryType::Regular | EntryType::Directory => {}
                _ => anyhow::bail!("Git mirror archive has a nonregular entry"),
            }
            let path = if let Some(path) = extended_path.take() {
                scratch = path;
                scratch.as_str()
            } else {
                scratch.clear();
                scratch.push_str(std::str::from_utf8(&entry.path_bytes())?);
                scratch.as_str()
            };
            let path = path.strip_prefix("./").unwrap_or(path);
            let path = path.strip_suffix('/').unwrap_or(path);
            ensure!(
                path.len() <= MAX_PATH_BYTES
                    && !path.starts_with('/')
                    && !path.contains('\\')
                    && !path.chars().any(char::is_control)
                    && !path.split('/').any(|part| part == ".."),
                "invalid Git mirror archive path"
            );
            if entry.header().entry_type() == EntryType::Directory {
                ensure!(entry.size() == 0, "invalid Git mirror directory");
                continue;
            }
            if path == "packed-refs" {
                ensure!(!packed_refs, "duplicate Git mirror packed references");
                packed_refs = true;
                ensure!(
                    entry.size() <= MAX_PACKED_REFS_BYTES,
                    "oversized Git mirror packed references"
                );
                let mut input = String::new();
                entry.read_to_string(&mut input)?;
                let refs = packed_references(&input, head.hash_len)?;
                if !refs.is_empty() {
                    let mut output = repo.new_file(path)?;
                    for (name, digest) in refs {
                        writeln!(output, "{digest} {name}")?;
                    }
                }
            } else if allowed_ref(path) {
                ensure!(
                    entry.size() <= head.hash_len as u64 + 1,
                    "invalid Git mirror loose reference"
                );
                let mut digest = String::new();
                entry.read_to_string(&mut digest)?;
                let digest = digest.strip_suffix('\n').unwrap_or(&digest);
                ensure!(
                    is_hex(digest, head.hash_len),
                    "invalid Git mirror loose reference"
                );
                writeln!(repo.new_file(path)?, "{digest}")?;
            } else if allowed_object(path, head.hash_len) {
                let size = entry.size();
                let copied = io::copy(&mut entry, &mut repo.new_file(path)?)?;
                ensure!(size == copied, "truncated Git mirror object");
            }
            // Input HEAD, config, hooks, alternates, remotes, replace refs and
            // bookkeeping are deliberately omitted. Rebuild the bare repo.
        }
        ensure!(extended_path.is_none(), "orphan Git mirror path record");
        // Drain the same gzip member to verify its footer, and reject appended
        // members/data. Trailing zeros are conventional tar block padding.
        let mut input = archive.into_inner();
        let mut padding = [0; 8192];
        loop {
            let read = input.read(&mut padding)?;
            if read == 0 {
                break;
            }
            ensure!(
                padding[..read].iter().all(|byte| *byte == 0),
                "trailing Git mirror archive data"
            );
        }
        ensure!(
            input.limit() > 0,
            "Git mirror archive exceeds expanded byte limit"
        );
        let mut trailer = input.into_inner().into_inner();
        ensure!(
            trailer.read(&mut padding[..1])? == 0,
            "trailing Git mirror gzip data"
        );

        repo.new_file("HEAD")?.write_all(head.value.as_bytes())?;
        repo.new_file("config")?.write_all(if head.hash_len == 40 {
            b"[core]\n\trepositoryformatversion = 0\n\tbare = true\n"
        } else {
            b"[core]\n\trepositoryformatversion = 1\n\tbare = true\n[extensions]\n\tobjectFormat = sha256\n"
        })?;
        Ok(repo)
    }

    fn new_file(&mut self, path: &str) -> Result<File> {
        ensure!(
            self.files.insert(path.to_owned()),
            "duplicate Git mirror archive path"
        );
        let path = self.dir.path().join(path);
        fs::create_dir_all(path.parent().context("missing Git mirror file parent")?)?;
        Ok(File::create_new(path)?)
    }

    fn git(&self) -> Command {
        let mut command = Command::new("/usr/bin/git");
        command
            .env_clear()
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_NO_LAZY_FETCH", "1")
            .args([
                "--no-replace-objects",
                "-c",
                "protocol.allow=never",
                "-c",
                "core.commitGraph=false",
                "--git-dir",
            ])
            .arg(self.dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        command
    }

    async fn verify_pins(&self, pins: &Pins<'_>) -> Result<()> {
        // Git verifies packs, index/object hashes, and connectivity within the
        // newly reconstructed repository, without loading the supplied config.
        let valid = self
            .git()
            .args(["fsck", "--full", "--no-reflogs", "--no-dangling"])
            .status()
            .await
            .context("run local Git object verification")?;
        ensure!(valid.success(), "invalid Git mirror objects");
        for revision in &pins.revisions {
            let commit = self
                .git()
                .args(["cat-file", "-t", *revision])
                .stdout(Stdio::piped())
                .output()
                .await
                .context("read pinned Git object type")?;
            ensure!(
                commit.status.success() && commit.stdout == b"commit\n",
                "Git mirror is missing a pinned commit"
            );
        }
        for (revision, branch) in &pins.branches {
            let valid = self
                .git()
                .args([
                    "merge-base",
                    "--is-ancestor",
                    revision,
                    &format!("refs/heads/{branch}"),
                ])
                .status()
                .await
                .context("check pinned Git branch")?;
            ensure!(
                valid.success(),
                "pinned Git commit is outside its declared branch"
            );
        }
        Ok(())
    }

    fn pack(self, root: &Path, max_bytes: u64) -> Result<Mirror> {
        let file = tempfile::tempfile_in(root)?;
        let mut tar = Builder::new(GzEncoder::new(
            DigestFile {
                file,
                hash: Sha256::new(),
                written: 0,
                limit: max_bytes,
            },
            Compression::fast(),
        ));
        for dir in ["objects", "refs"] {
            let mut header = normalized_header(EntryType::Directory, 0, 0o755);
            tar.append_data(&mut header, dir, io::empty())?;
        }
        for path in &self.files {
            let file = File::open(self.dir.path().join(path))?;
            let mut header = normalized_header(EntryType::Regular, file.metadata()?.len(), 0o644);
            tar.append_data(&mut header, path, file)?;
        }
        let WriteResult { file, metadata } = tar.into_inner()?.finish()?.finish()?;
        Ok(Mirror { file, metadata })
    }
}

fn normalized_header(kind: EntryType, size: u64, mode: u32) -> Header {
    let mut header = Header::new_gnu();
    header.set_entry_type(kind);
    header.set_mode(mode);
    header.set_size(size);
    header.set_mtime(0);
    header.set_uid(0);
    header.set_gid(0);
    header
}

fn set_path(extended: &mut Option<String>, path: &str) -> Result<()> {
    ensure!(
        extended.is_none() && path.len() <= MAX_PATH_BYTES,
        "invalid Git mirror path record"
    );
    *extended = Some(path.to_owned());
    Ok(())
}

fn is_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn valid_ref_suffix(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_PATH_BYTES - "refs/heads/".len()
        && !name.ends_with('.')
        && !name.contains("..")
        && !name.contains("@{")
        && !name
            .bytes()
            .any(|byte| byte <= b' ' || byte == 127 || b"~^:?*[\\".contains(&byte))
        && name
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock"))
}

fn allowed_ref(path: &str) -> bool {
    path.strip_prefix("refs/heads/")
        .or_else(|| path.strip_prefix("refs/tags/"))
        .is_some_and(valid_ref_suffix)
}

fn allowed_object(path: &str, hash_len: usize) -> bool {
    let Some((folder, name)) = path
        .strip_prefix("objects/")
        .and_then(|path| path.split_once('/'))
    else {
        return false;
    };
    (is_hex(folder, 2) && is_hex(name, hash_len - 2))
        || (folder == "pack"
            && name
                .strip_prefix("pack-")
                .and_then(|name| name.split_once('.'))
                .is_some_and(|(digest, kind)| {
                    is_hex(digest, hash_len) && matches!(kind, "pack" | "idx")
                }))
}

fn packed_references(input: &str, hash_len: usize) -> Result<BTreeMap<&str, &str>> {
    let mut refs = BTreeMap::new();
    for line in input.lines() {
        if line.starts_with(['#', '^']) {
            continue;
        }
        let (digest, name) = line
            .split_once(' ')
            .context("invalid packed Git reference")?;
        if allowed_ref(name) {
            ensure!(
                refs.len() < MAX_ENTRIES,
                "Git mirror has too many references"
            );
            ensure!(is_hex(digest, hash_len), "invalid packed Git reference ID");
            ensure!(
                refs.insert(name, digest).is_none(),
                "duplicate packed Git reference"
            );
        }
    }
    Ok(refs)
}

struct DigestFile {
    file: File,
    hash: Sha256,
    written: u64,
    limit: u64,
}

struct WriteResult {
    file: File,
    metadata: CacheMetadata,
}

impl DigestFile {
    fn finish(self) -> Result<WriteResult> {
        let sha256 = hex::encode(self.hash.finalize()).parse()?;
        Ok(WriteResult {
            file: self.file,
            metadata: CacheMetadata {
                sha256,
                size: self.written,
            },
        })
    }
}

impl io::Write for DigestFile {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if buffer.len() as u64 > self.limit - self.written {
            return Err(io::Error::other("canonical Git mirror exceeds byte limit"));
        }
        let written = self.file.write(buffer)?;
        self.hash.update(&buffer[..written]);
        self.written += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn repacks_only_git_data_and_rejects_wrong_branch() -> Result<()> {
        let root = tempfile::tempdir()?;
        let work = root.path().join("work");
        fs::create_dir(&work)?;
        let git = |args: &[&str]| -> Result<String> {
            let output = std::process::Command::new("/usr/bin/git")
                .env_clear()
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .arg("-C")
                .arg(&work)
                .args([
                    "-c",
                    "user.name=Contract",
                    "-c",
                    "user.email=contract@invalid",
                ])
                .args(args)
                .output()?;
            ensure!(
                output.status.success(),
                "fixture Git failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            Ok(String::from_utf8(output.stdout)?.trim().to_owned())
        };
        git(&["init", "-q", "-b", "main"])?;
        git(&["commit", "--allow-empty", "-qm", "first"])?;
        git(&["checkout", "-qb", "other"])?;
        git(&["commit", "--allow-empty", "-qm", "second"])?;
        let rev = git(&["rev-parse", "HEAD"])?;
        git(&["repack", "-ad"])?;
        git(&["pack-refs", "--all"])?;
        let gitdir = work.join(".git");
        fs::write(gitdir.join("hooks/post-checkout"), b"untrusted hook\n")?;
        fs::write(gitdir.join("objects/info/alternates"), b"/external/repo\n")?;
        let source = root.path().join("source.tar.gz");
        let mut tar = Builder::new(GzEncoder::new(File::create(&source)?, Compression::fast()));
        tar.append_dir_all(".", &gitdir)?;
        tar.into_inner()?.finish()?;

        let wrong = YoctoSourceRevision {
            revision: rev.clone(),
            branch: Some("main".to_owned()),
        };
        let right = YoctoSourceRevision {
            revision: rev,
            branch: Some("other".to_owned()),
        };
        let limit = 8 * 1024 * 1024;
        assert!(
            verify(root.path(), &source, &[&wrong], limit)
                .await
                .is_err()
        );
        let mirror = verify(root.path(), &source, &[&right], limit).await?;
        let packed = fs::read(mirror.path())?;
        assert_eq!(
            mirror.metadata.sha256.as_str(),
            hex::encode(Sha256::digest(&packed))
        );
        let mut tar = Archive::new(GzDecoder::new(packed.as_slice()));
        let mut paths = BTreeSet::new();
        for entry in tar.entries()? {
            let entry = entry?;
            paths.insert(entry.path()?.into_owned());
        }
        assert!(paths.contains(Path::new("packed-refs")));
        assert!(!paths.contains(Path::new("hooks/post-checkout")));
        assert!(!paths.contains(Path::new("objects/info/alternates")));
        // The result is another valid mirror under the same immutable pins.
        verify(root.path(), &mirror.path(), &[&right], limit).await?;
        Ok(())
    }
}
