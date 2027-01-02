use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read as _, Seek as _, Write as _};
use std::path::{self, Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use reqwest::{Method, RequestBuilder, StatusCode};
use sha2::{Digest, Sha256};
use tokio::process::Command;

use super::exec::{Commands, read_admin_token};
use super::{BaseArchiveArgs, Run, SeedBaseArgs, obs};
use crate::checksum::lowercase_hex;
use crate::{cpio, http};

const REPOSITORY: &str = "https://downloadcontentcdn.opensuse.org/distribution/leap/16.0/repo/oss/";
const OPENEULER_REPOSITORY: &str =
    "https://repo.openeuler.org/openEuler-24.03-LTS-SP5/everything/x86_64/";
const FIXTURE: &str = "e2e/fixtures/base";
const BUILD_PATH: &str = "/build/ubs-e2e:base/standard/x86_64/_repository";
pub(super) const CORPUS_BUILD_PATH: &str = "/build/ubs-e2e:corpusbase/standard/x86_64/_repository";
const BOOT_PACKAGE: &str = "kernel-ubs";

struct Package {
    path: String,
    sha256: String,
    local: Option<PathBuf>,
}

impl Package {
    fn filename(&self) -> &str {
        self.path
            .rsplit('/')
            .next()
            .expect("validated package path")
    }
}

pub(super) fn read_seed_lock(base: &Path, additive: Option<&Path>) -> Result<String> {
    let read = |path: &Path| {
        fs::read_to_string(path).with_context(|| format!("reading seed lock {}", path.display()))
    };
    let mut text = read(base)?;
    if let Some(additive) = additive {
        if !text.ends_with('\n') {
            text.push('\n');
        }
        fs::File::open(additive)
            .and_then(|mut file| file.read_to_string(&mut text))
            .with_context(|| format!("reading seed lock {}", additive.display()))?;
    }
    Ok(text)
}

fn read_lock(root: &Path) -> Result<Vec<Package>> {
    let text = read_seed_lock(&root.join(FIXTURE).join("rpms.lock"), None)?;
    parse_lock(&text, false)
}

fn parse_lock(text: &str, allow_packages_dir: bool) -> Result<Vec<Package>> {
    let mut packages = Vec::new();
    let mut names = HashSet::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<_> = line.split('\t').collect();
        ensure!(fields.len() == 3, "invalid lock line {}", index + 1);
        let (nevra, path, sha256) = (fields[0], fields[1], fields[2]);
        let Some((directory, file)) = path.split_once('/') else {
            bail!("invalid package path {path}");
        };
        let (_, arch) = nevra
            .rsplit_once('.')
            .with_context(|| format!("invalid NEVRA: {nevra}"))?;
        ensure!(
            matches!(arch, "x86_64" | "noarch")
                && (directory == arch || (allow_packages_dir && directory == "Packages"))
                && file.ends_with(".rpm")
                && !file.contains('/')
                && file == format!("{nevra}.rpm")
                && file
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._+-~".contains(&b)),
            "invalid package path or NEVRA: {path}"
        );
        ensure!(
            sha256.len() == 64
                && sha256
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "invalid sha256 for {path}"
        );
        // Only one version per package can be selected for the build root.
        let name = nevra
            .strip_suffix(&format!(".{arch}"))
            .and_then(|value| value.rsplit_once('-'))
            .and_then(|(value, release)| (!release.is_empty()).then_some(value))
            .and_then(|value| value.rsplit_once('-'))
            .filter(|(name, version)| !name.is_empty() && !version.is_empty())
            .map(|(name, _)| name)
            .with_context(|| format!("invalid NEVRA: {nevra}"))?;
        // Neither the historical Leap RPM nor a repository-provided UBS RPM
        // may seed the build root. KVM runs supply their own pinned input.
        if matches!(name, "kernel-obs-build" | BOOT_PACKAGE) {
            continue;
        }
        ensure!(names.insert(name), "duplicate package {name}");
        packages.push(Package {
            path: path.into(),
            sha256: sha256.into(),
            local: None,
        });
    }
    ensure!(!packages.is_empty(), "base package lock is empty");
    Ok(packages)
}

fn build_packages(root: &Path) -> Result<Vec<Package>> {
    let mut packages = read_lock(root)?;
    let boot = std::env::var_os("UBS_E2E_KVM_BOOT_RPM");
    let sha = std::env::var("UBS_E2E_KVM_BOOT_SHA256").ok();
    match (boot, sha) {
        (Some(boot), Some(sha256)) => {
            let path = Path::new(&boot);
            let filename = path
                .file_name()
                .and_then(|name| name.to_str())
                .context("invalid QA boot RPM basename")?;
            ensure!(
                path.is_absolute()
                    && filename
                        .strip_prefix(BOOT_PACKAGE)
                        .is_some_and(|suffix| suffix.starts_with('-'))
                    && filename.ends_with(".x86_64.rpm")
                    && filename
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._+-~".contains(&b)),
                "UBS_E2E_KVM_BOOT_RPM must be an absolute x86_64 {BOOT_PACKAGE} RPM path"
            );
            ensure!(
                sha256.len() == 64
                    && sha256
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                "UBS_E2E_KVM_BOOT_SHA256 must be a lowercase SHA-256 digest"
            );
            packages.push(Package {
                path: format!("x86_64/{filename}"),
                sha256,
                local: Some(
                    path.canonicalize()
                        .context("locating the locked QA boot RPM")?,
                ),
            });
        }
        (None, None) => {}
        _ => bail!("set both UBS_E2E_KVM_BOOT_RPM and UBS_E2E_KVM_BOOT_SHA256"),
    }
    Ok(packages)
}

async fn verify_rpm(
    commands: &Commands<'_>,
    package: &Package,
    path: &Path,
    rpmdb: &Path,
) -> Result<()> {
    let digest = commands.exec(Command::new("sha256sum").arg(path)).await?;
    ensure!(
        digest.split_whitespace().next() == Some(package.sha256.as_str()),
        "sha256 mismatch for {}",
        package.filename()
    );
    if package.local.is_some() {
        let header = commands
            .exec(
                Command::new("rpm")
                    .args([
                        "-qp",
                        "--queryformat",
                        "%{NAME}\t%{NAME}-%{VERSION}-%{RELEASE}.%{ARCH}.rpm",
                    ])
                    .arg(path),
            )
            .await?;
        ensure!(
            header.trim().split_once('\t') == Some((BOOT_PACKAGE, package.filename())),
            "QA boot RPM header does not match {}",
            package.filename()
        );
        return Ok(());
    }
    let signature = commands
        .exec(
            Command::new("rpmkeys")
                .arg("--dbpath")
                .arg(rpmdb)
                .arg("--checksig")
                .arg(path),
        )
        .await?;
    ensure!(
        signature.to_ascii_lowercase().contains("signature"),
        "RPM is not signed: {}",
        package.filename()
    );
    Ok(())
}

async fn fetch_base_rpm(client: &reqwest::Client, url: &str, path: &Path) -> Result<()> {
    let mut response = client.get(url).send().await?;
    let mut file = fs::File::create(path)?;
    response.error_for_status_ref()?;
    while let Some(bytes) = response.chunk().await? {
        file.write_all(&bytes)?;
    }
    Ok(())
}

async fn build_archive(
    keys: &Path,
    repository: &str,
    cache: &Path,
    out: &Path,
    packages: &[Package],
    commands: Commands<'_>,
) -> Result<()> {
    let parent = out
        .parent()
        .context("base archive must name an output file")?;
    fs::create_dir_all(parent)?;
    let archive = tempfile::NamedTempFile::new_in(parent)?;
    fs::create_dir_all(cache)?;
    let rpmdb = tempfile::tempdir_in(commands.private())?;
    let rpmdb_path = rpmdb.path();
    let mut key_count = 0;
    for entry in fs::read_dir(keys)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "asc") {
            commands
                .exec(
                    Command::new("rpmkeys")
                        .arg("--dbpath")
                        .arg(rpmdb_path)
                        .arg("--import")
                        .arg(path),
                )
                .await?;
            key_count += 1;
        }
    }
    ensure!(key_count != 0, "no base repository signing keys");
    // Repository overrides can redirect, unlike authenticated OBS requests.
    let client = reqwest::Client::builder()
        .read_timeout(Duration::from_secs(45))
        .timeout(Duration::from_secs(180))
        .build()?;
    for package in packages {
        let cached = cache.join(package.filename());
        if cached.exists() {
            if verify_rpm(&commands, package, &cached, rpmdb_path)
                .await
                .is_ok()
            {
                continue;
            }
            fs::remove_file(&cached)?;
        }
        let tmp = tempfile::NamedTempFile::new_in(cache)?;
        if let Some(source) = &package.local {
            fs::copy(source, tmp.path()).context("reading the locked QA boot RPM")?;
        } else {
            let url = format!("{repository}{}", package.path);
            let mut download = fetch_base_rpm(&client, &url, tmp.path()).await;
            if let Err(error) = &download
                && error
                    .downcast_ref::<reqwest::Error>()
                    .is_some_and(reqwest::Error::is_timeout)
            {
                let retry = if repository == OPENEULER_REPOSITORY {
                    // The project CDN can stall on larger RPMs from hosted
                    // runners. This distribution mirror is checked against
                    // the same release lock and signing keys.
                    Cow::Owned(format!(
                        "https://mirrors.huaweicloud.com/openeuler/openEuler-24.03-LTS-SP5/everything/x86_64/{}",
                        package.path
                    ))
                } else {
                    Cow::Borrowed(url.as_str())
                };
                eprintln!("RPM download timed out; retrying once: {retry}");
                download = fetch_base_rpm(&client, &retry, tmp.path()).await;
            }
            if let Err(error) = &download
                && let Some(http_error) = error.downcast_ref::<reqwest::Error>()
                && http_error.status() == Some(StatusCode::NOT_FOUND)
            {
                let missing = http_error.url().map_or(url.as_str(), reqwest::Url::as_str);
                if repository == OPENEULER_REPOSITORY {
                    bail!("locked base RPM not found at {missing} (HTTP 404)");
                }
                bail!(
                    "locked base RPM not found at {missing} (HTTP 404); check the openSUSE CDN at {REPOSITORY} and run e2e/scripts/refresh-base-lock.sh only if the RPM has been removed there"
                );
            }
            download.with_context(|| format!("downloading base RPM {url}"))?;
        }
        verify_rpm(&commands, package, tmp.path(), rpmdb_path).await?;
        tmp.persist(&cached)?;
    }
    let names = commands.private().join("base-files");
    let mut list = io::BufWriter::new(fs::File::create(&names)?);
    for package in packages {
        writeln!(list, "{}", package.filename())?;
    }
    list.flush()?;
    commands
        .exec(
            Command::new("sh")
                .arg("-c")
                .arg("cpio -o -H newc < \"$1\" > \"$2\"")
                .arg("sh")
                .arg(&names)
                .arg(archive.path())
                .current_dir(cache),
        )
        .await?;
    archive.persist(out)?;
    Ok(())
}

async fn upload_archive(
    mut archive: fs::File,
    path: &str,
    packages: &[Package],
    prebuilt: bool,
    put: impl Fn(&str) -> RequestBuilder,
) -> Result<()> {
    let mut bytes = Vec::new();
    archive.read_to_end(&mut bytes)?;
    if prebuilt {
        verify_archive(&bytes, packages)?;
    }
    let response = put(&format!("{path}/base.cpio")).body(bytes).send().await?;
    if !matches!(
        response.status(),
        StatusCode::METHOD_NOT_ALLOWED
            | StatusCode::UNSUPPORTED_MEDIA_TYPE
            | StatusCode::NOT_IMPLEMENTED
    ) {
        response.error_for_status()?;
        return Ok(());
    }

    // Older servers may need individual uploads. Read the archive again only on this path.
    let mut bytes = Vec::new();
    archive.rewind()?;
    archive.read_to_end(&mut bytes)?;
    let mut members = HashMap::new();
    cpio::for_each_member(&bytes, |name, data| {
        ensure!(
            members.insert(name, data).is_none(),
            "duplicate archive member {name}"
        );
        Ok(())
    })
    .context("reading base archive for individual RPM uploads")?;
    let files = packages
        .iter()
        .map(|package| {
            let name = package.filename();
            let data = members
                .get(name)
                .with_context(|| format!("base archive missing {name}"))?;
            Ok((name, *data))
        })
        .collect::<Result<Vec<_>>>()?;
    for (name, data) in files {
        put(&format!("{path}/{name}"))
            .body(data.to_vec())
            .send()
            .await?
            .error_for_status()?;
    }
    Ok(())
}

fn verify_archive(bytes: &[u8], packages: &[Package]) -> Result<()> {
    let mut expected: HashMap<_, _> = packages
        .iter()
        .map(|package| (package.filename(), package.sha256.as_str()))
        .collect();
    cpio::for_each_member(bytes, |name, data| {
        let sha256 = expected
            .remove(name)
            .with_context(|| format!("unexpected or duplicate base archive member {name}"))?;
        ensure!(
            lowercase_hex(&Sha256::digest(data)) == sha256,
            "base archive sha256 mismatch for {name}"
        );
        Ok(())
    })?;
    ensure!(
        expected.is_empty(),
        "base archive missing {} locked RPMs",
        expected.len()
    );
    Ok(())
}

async fn wait_until_ready(
    packages: &[Package],
    path: &str,
    poll: Duration,
    mut get: impl AsyncFnMut(&str) -> Result<String>,
) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        let xml = get(path).await?;
        let document = roxmltree::Document::parse(&xml).context("parsing base binary list")?;
        let present: HashSet<_> = document
            .descendants()
            .filter(|n| n.has_tag_name("binary"))
            .filter_map(|n| n.attribute("filename"))
            .collect();
        let missing = packages
            .iter()
            .map(Package::filename)
            .filter(|name| !present.contains(name));
        if missing.clone().next().is_none() {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "base repository missing packages: {}",
            missing.collect::<Vec<_>>().join(", ")
        );
        tokio::time::sleep(poll).await;
    }
}

pub(super) async fn base_archive(args: BaseArchiveArgs, root: &Path) -> Result<()> {
    let root = root.canonicalize()?;
    let cache = path::absolute(args.cache)?;
    let out = path::absolute(args.out)?;
    let packages = build_packages(&root)?;
    let work = tempfile::tempdir()?;
    let private = work.path().canonicalize()?;
    build_archive(
        &root.join(FIXTURE).join("keys"),
        &opensuse_repository(),
        &cache,
        &out,
        &packages,
        Commands::Standalone(&private),
    )
    .await
}

fn opensuse_repository() -> Cow<'static, str> {
    std::env::var("UBS_E2E_BASE_REPOSITORY").map_or(Cow::Borrowed(REPOSITORY), Cow::Owned)
}

fn project_meta(root: &Path, project: &str) -> Result<String> {
    let mut xml = fs::read_to_string(root.join("e2e/fixtures/meta/base.xml"))?;
    let document = roxmltree::Document::parse(&xml).context("parsing base project meta")?;
    let template = document.root_element();
    ensure!(
        template.has_tag_name("project"),
        "base meta must describe a project"
    );
    let name = template
        .attribute_node("name")
        .context("base meta is missing the project name")?
        .range_value();
    let maintainer = template
        .children()
        .find(|node| node.has_tag_name("person") && node.attribute("role") == Some("maintainer"))
        .and_then(|node| node.attribute_node("userid"))
        .context("base meta is missing a maintainer")?
        .range_value();
    // Replace the later attribute first to preserve the earlier byte offsets.
    xml.replace_range(maintainer, "admin");
    xml.replace_range(name, project);
    Ok(xml)
}

pub(super) async fn seed_base(args: SeedBaseArgs, root: &Path) -> Result<()> {
    let token = read_admin_token()?;
    let project = &args.project;
    ensure!(
        !project.is_empty()
            && !matches!(project.as_str(), "." | "..")
            && project
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._+-:".contains(&b)),
        "invalid base project name"
    );
    let api = http::credential_url(&args.api)?;
    let api = api.as_str().trim_end_matches('/');
    let download_url = http::credential_url(&args.download_url)?;
    let client = obs::client(args.ca.as_deref())?;
    let packages = build_packages(root)?;
    let meta = project_meta(root, project)?;
    let config = fs::read(root.join("e2e/fixtures/base/prjconf"))?;
    let archive = fs::File::open(&args.archive)
        .with_context(|| format!("opening base archive {}", args.archive.display()))?;
    if let Some((package, source)) = packages
        .iter()
        .find_map(|package| Some((package, package.local.as_deref()?)))
    {
        let work = tempfile::tempdir()?;
        verify_rpm(
            &Commands::Standalone(work.path()),
            package,
            source,
            work.path(),
        )
        .await?;
    }
    let request = |method, path: &str| {
        client
            .request(method, format!("{api}{path}"))
            .bearer_auth(&token)
    };
    obs::set_download_url(request(Method::PUT, "/configuration"), &download_url).await?;
    request(Method::PUT, &format!("/source/{project}/_meta"))
        .header("Content-Type", "application/xml")
        .body(meta)
        .send()
        .await?
        .error_for_status()?;
    request(Method::PUT, &format!("/source/{project}/_config"))
        .header("Content-Type", "text/plain")
        .body(config)
        .send()
        .await?
        .error_for_status()?;
    let path = format!("/build/{project}/standard/x86_64/_repository");
    upload_archive(archive, &path, &packages, true, |path| {
        request(Method::PUT, path)
    })
    .await?;
    wait_until_ready(
        &packages,
        &path,
        Duration::from_millis(args.poll_ms),
        async |path| obs::get(request(Method::GET, path), path).await,
    )
    .await
}

impl Run {
    pub(super) async fn base_upload(&mut self) -> Result<()> {
        let packages = build_packages(&self.root)?;
        let archive = self.private.join("base.cpio");
        build_archive(
            &self.root.join(FIXTURE).join("keys"),
            &opensuse_repository(),
            &self.cache,
            &archive,
            &packages,
            Commands::Nightly(self),
        )
        .await?;
        self.upload_rpm_base(&archive, BUILD_PATH, &packages).await
    }

    pub(in crate::e2e) async fn corpus_rpm_seed(
        &mut self,
        corpus: &Path,
        openeuler: bool,
    ) -> Result<()> {
        let archive = self.private.join("corpus-base.cpio");
        let fixture = self.root.join(FIXTURE);
        let (lock, keys, repository) = if openeuler {
            (
                read_seed_lock(&corpus.join("base.lock"), None)?,
                corpus.join("keys"),
                Cow::Borrowed(OPENEULER_REPOSITORY),
            )
        } else {
            (
                read_seed_lock(&fixture.join("rpms.lock"), Some(&corpus.join("rpms.lock")))?,
                fixture.join("keys"),
                opensuse_repository(),
            )
        };
        let openeuler_cache = openeuler.then(|| self.cache.join("openeuler-24.03-LTS-SP5"));
        // Corpus builds use pods; the optional KVM boot RPM is not part of either lock.
        let packages = parse_lock(&lock, openeuler)?;
        build_archive(
            &keys,
            &repository,
            openeuler_cache.as_deref().unwrap_or(&self.cache),
            &archive,
            &packages,
            Commands::Nightly(self),
        )
        .await?;
        self.upload_rpm_base(&archive, CORPUS_BUILD_PATH, &packages)
            .await?;
        self.wait_rpm_base(CORPUS_BUILD_PATH, &packages).await
    }

    async fn upload_rpm_base(
        &mut self,
        archive: &Path,
        path: &str,
        packages: &[Package],
    ) -> Result<()> {
        // A cold cache can take longer than the initial login's lifetime.
        self.login_admin().await?;
        upload_archive(fs::File::open(archive)?, path, packages, false, |path| {
            self.admin_request(Method::PUT, path)
        })
        .await
    }

    pub(super) async fn base_ready(&mut self) -> Result<()> {
        let packages = build_packages(&self.root)?;
        self.wait_rpm_base(BUILD_PATH, &packages).await
    }

    async fn wait_rpm_base(&mut self, path: &str, packages: &[Package]) -> Result<()> {
        wait_until_ready(packages, path, self.poll, async |path| {
            self.refresh().await?;
            self.get(path).await
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_rejects_invalid_entries() -> Result<()> {
        read_lock(Path::new(env!("CARGO_MANIFEST_DIR")))?;
        let root = tempfile::tempdir()?;
        let dir = root.path().join("e2e/fixtures/base");
        fs::create_dir_all(&dir)?;
        let hash = "a".repeat(64);
        let valid = format!("pkg-1-1.x86_64\tx86_64/pkg-1-1.x86_64.rpm\t{hash}\n");
        for invalid in [
            format!("{valid}{valid}"),
            format!("{valid}pkg-2-1.noarch\tnoarch/pkg-2-1.noarch.rpm\t{hash}\n"),
            format!("pkg-1-1.aarch64\taarch64/pkg-1-1.aarch64.rpm\t{hash}\n"),
            "pkg-1-1.x86_64\tx86_64/pkg-1-1.x86_64.rpm\tbad\n".to_owned(),
        ] {
            fs::write(dir.join("rpms.lock"), invalid)?;
            assert!(read_lock(root.path()).is_err());
        }
        fs::write(dir.join("rpms.lock"), valid)?;
        assert_eq!(read_lock(root.path())?[0].filename(), "pkg-1-1.x86_64.rpm");
        Ok(())
    }

    #[test]
    fn boot_rpms_in_the_repository_lock_do_not_enter_the_base() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path().join("e2e/fixtures/base");
        fs::create_dir_all(&dir)?;
        let hash = "a".repeat(64);
        fs::write(
            dir.join("rpms.lock"),
            format!(
                "kernel-obs-build-1-1.x86_64\tx86_64/kernel-obs-build-1-1.x86_64.rpm\t{hash}\n\
                 kernel-ubs-1-1.x86_64\tx86_64/kernel-ubs-1-1.x86_64.rpm\t{hash}\n\
                 kernel-ubs-tools-1-1.noarch\tnoarch/kernel-ubs-tools-1-1.noarch.rpm\t{hash}\n"
            ),
        )?;
        let packages = read_lock(root.path())?;
        assert_eq!(
            packages.iter().map(Package::filename).collect::<Vec<_>>(),
            ["kernel-ubs-tools-1-1.noarch.rpm"]
        );
        Ok(())
    }

    #[test]
    fn openeuler_packages_directory_does_not_relax_arch_validation() -> Result<()> {
        let hash = "a".repeat(64);
        let valid = format!("pkg-1-1.noarch\tPackages/pkg-1-1.noarch.rpm\t{hash}");
        assert_eq!(
            parse_lock(&valid, true)?[0].filename(),
            "pkg-1-1.noarch.rpm"
        );
        assert!(parse_lock(&valid, false).is_err());
        assert!(parse_lock(&valid.replace(".noarch", ".aarch64"), true).is_err());
        assert!(parse_lock(&valid.replace("Packages/", "Packages/../"), true).is_err());
        Ok(())
    }

    #[test]
    fn additive_seed_lock_checks_duplicates_across_files_without_trailing_newline() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let base = dir.path().join("base.lock");
        let extra = dir.path().join("extra.lock");
        let hash = "a".repeat(64);
        fs::write(
            &base,
            format!("pkg-1-1.x86_64\tx86_64/pkg-1-1.x86_64.rpm\t{hash}"),
        )?;
        fs::write(
            &extra,
            format!("extra-1-1.noarch\tnoarch/extra-1-1.noarch.rpm\t{hash}"),
        )?;
        let lock = read_seed_lock(&base, Some(&extra))?;
        let packages = parse_lock(&lock, false)?;
        assert_eq!(
            packages.iter().map(Package::filename).collect::<Vec<_>>(),
            ["pkg-1-1.x86_64.rpm", "extra-1-1.noarch.rpm"]
        );
        fs::write(
            &extra,
            format!("pkg-2-1.noarch\tnoarch/pkg-2-1.noarch.rpm\t{hash}"),
        )?;
        let error = parse_lock(&read_seed_lock(&base, Some(&extra))?, false).err();
        assert_eq!(
            error.as_ref().map(ToString::to_string).as_deref(),
            Some("duplicate package pkg")
        );
        Ok(())
    }
}
