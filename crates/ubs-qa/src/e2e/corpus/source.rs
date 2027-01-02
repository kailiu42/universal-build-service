use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use reqwest::{Client, redirect};
use sha2::{Digest as _, Sha256};
use tokio::process::Command;

use super::manifest::{Package, Source, SourceKind, filename};
use crate::checksum::lowercase_hex;
use crate::{cpio, e2e::Run};

const LIMIT: u64 = 128 * 1024 * 1024;

pub(super) struct Fetch {
    client: Client,
    cache: PathBuf,
    rpmdb: Option<PathBuf>,
}

impl Fetch {
    pub(super) async fn new(run: &Run, rpm_keys: Option<&Path>) -> Result<Self> {
        let cache = run.cache.join("corpus-source");
        fs::create_dir_all(&cache)?;
        let rpmdb = if let Some(keys) = rpm_keys {
            let dir = run.private.join("srpm-rpmdb");
            fs::create_dir(&dir)?;
            let mut count = 0;
            for key in fs::read_dir(keys)? {
                let key = key?.path();
                if key.extension().is_some_and(|ext| ext == "asc") {
                    run.exec(
                        Command::new("rpmkeys")
                            .arg("--dbpath")
                            .arg(&dir)
                            .arg("--import")
                            .arg(key),
                    )
                    .await?;
                    count += 1;
                }
            }
            ensure!(count > 0, "no source RPM signing keys");
            Some(dir)
        } else {
            None
        };
        Ok(Self {
            client: Client::builder()
                .https_only(true)
                .user_agent(concat!(
                    "ubs-qa/",
                    env!("CARGO_PKG_VERSION"),
                    " (+https://github.com/kailiu42/universal-build-service)"
                ))
                .redirect(redirect::Policy::limited(5))
                .timeout(Duration::from_secs(180))
                .build()?,
            cache,
            rpmdb,
        })
    }

    async fn fetch(&self, source: &Source) -> Result<PathBuf> {
        let path = self.cache.join(&source.sha256);
        if path.exists() {
            let mut file = File::open(&path)?.take(LIMIT + 1);
            let mut digest = Sha256::new();
            let mut buf = [0; 8192];
            loop {
                let size = file.read(&mut buf)?;
                if size == 0 {
                    break;
                }
                digest.update(&buf[..size]);
            }
            if file.limit() > 0 && lowercase_hex(&digest.finalize()) == source.sha256 {
                return Ok(path);
            }
        }
        let mut response = self
            .client
            .get(&source.url)
            .send()
            .await?
            .error_for_status()?;
        let mut tmp = tempfile::NamedTempFile::new_in(&self.cache)?;
        let mut digest = Sha256::new();
        let mut remaining = LIMIT;
        while let Some(bytes) = response.chunk().await? {
            remaining = remaining
                .checked_sub(bytes.len() as u64)
                .context("source download exceeds 128 MiB")?;
            digest.update(&bytes);
            tmp.write_all(&bytes)?;
        }
        let actual = lowercase_hex(&digest.finalize());
        ensure!(
            actual == source.sha256,
            "source SHA-256 mismatch: got {actual} ({} bytes), expected {}",
            LIMIT - remaining,
            source.sha256
        );
        tmp.persist(&path)?;
        Ok(path)
    }

    pub(super) async fn stage(
        &self,
        run: &Run,
        package: &Package,
        dir: &Path,
    ) -> Result<Vec<String>> {
        let mut files = BTreeSet::new();
        for source in &package.source {
            let path = self
                .fetch(source)
                .await
                .with_context(|| format!("fetching {}", source.url))?;
            match source.kind {
                SourceKind::Srpm => {
                    let rpmdb = self
                        .rpmdb
                        .as_ref()
                        .context("missing SRPM signing keyring")?;
                    let sig = run
                        .exec(
                            Command::new("rpmkeys")
                                .arg("--dbpath")
                                .arg(rpmdb)
                                .arg("--checksig")
                                .arg(&path),
                        )
                        .await?;
                    ensure!(
                        sig.to_ascii_lowercase().contains("signature"),
                        "unsigned source RPM {}",
                        source.url
                    );
                    let archive = tempfile::NamedTempFile::new_in(&run.private)?;
                    run.exec(
                        Command::new("sh")
                            .args(["-ec", "rpm2cpio \"$1\" > \"$2\"", "sh"])
                            .arg(path)
                            .arg(archive.path()),
                    )
                    .await?;
                    let bytes = fs::read(archive.path())?;
                    cpio::for_each_member(&bytes, |name, data| {
                        let name = name.strip_prefix("./").unwrap_or(name);
                        add(&mut files, name)?;
                        fs::write(dir.join(name), data)?;
                        Ok(())
                    })?;
                    ensure!(
                        files.iter().filter(|name| name.ends_with(".spec")).count() == 1,
                        "expected one RPM spec"
                    );
                }
                SourceKind::RecipeArchive => {
                    let archive = tempfile::tempdir_in(&run.private)?;
                    run.exec(
                        Command::new("bsdtar")
                            .args(["-xf"])
                            .arg(path)
                            .arg("-C")
                            .arg(archive.path()),
                    )
                    .await?;
                    let mut entries = fs::read_dir(archive.path())?;
                    let project = entries.next().context("empty Arch package archive")??;
                    ensure!(
                        project.file_type()?.is_dir() && entries.next().is_none(),
                        "expected one Arch packaging directory"
                    );
                    for file in fs::read_dir(project.path())? {
                        let file = file?;
                        let name = file
                            .file_name()
                            .into_string()
                            .map_err(|_| anyhow::anyhow!("non-UTF-8 Arch package member"))?;
                        if name.starts_with('.') || matches!(name.as_str(), "keys" | "LICENSES") {
                            // Public keys that makepkg needs are individually locked inputs.
                            continue;
                        }
                        ensure!(
                            file.file_type()?.is_file(),
                            "expected regular Arch package file: {name}"
                        );
                        add(&mut files, &name)?;
                        fs::rename(file.path(), dir.join(&name))?;
                    }
                    ensure!(
                        files.contains("PKGBUILD"),
                        "no PKGBUILD in Arch packaging archive"
                    );
                }
                SourceKind::File | SourceKind::RecipeFile => {
                    let name = source.name.as_deref().context("missing source filename")?;
                    add(&mut files, name)?;
                    fs::copy(path, dir.join(name))?;
                }
            }
        }
        Ok(files.into_iter().collect())
    }
}

fn add(files: &mut BTreeSet<String>, name: &str) -> Result<()> {
    ensure!(
        filename(name) && files.insert(name.into()),
        "unsafe or repeated source filename {name:?}"
    );
    Ok(())
}
