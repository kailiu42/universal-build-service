//! Builds locked, unmodified distribution source packages on disposable kind.

mod manifest;
mod source;

use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use reqwest::Method;
use roxmltree::Document;
use tokio::{
    process::Command,
    time::{sleep, timeout},
};

use super::{Run, publish};
use manifest::{Manifest, Package, filename};
use source::Fetch;

const PROJECT: &str = "ubs-e2e:corpus";
const BASE: &str = "ubs-e2e:corpusbase";
const TARGET: &str = "/build/ubs-e2e:corpus/standard/x86_64";
const RESULT: &str = "/build/ubs-e2e:corpus/_result?repository=standard&arch=x86_64";
const INPUT: &str = "corpus-client";
pub(super) const DIAGNOSE_LIMIT: Duration = Duration::from_secs(90);

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub(super) enum Lane {
    Opensuse,
    Openeuler,
    Debian,
    Arch,
    Alpine,
}

impl Lane {
    fn name(self) -> &'static str {
        match self {
            Self::Opensuse => "opensuse",
            Self::Openeuler => "openeuler",
            Self::Debian => "debian",
            Self::Arch => "arch",
            Self::Alpine => "alpine",
        }
    }

    fn client(self) -> &'static str {
        match self {
            Self::Opensuse => "zypper",
            Self::Openeuler => "dnf",
            Self::Debian => "apt",
            Self::Arch => "pacman",
            Self::Alpine => "apk",
        }
    }

    fn fixture(self) -> &'static str {
        match self {
            Self::Opensuse => "base",
            Self::Openeuler => "openeuler",
            _ => self.name(),
        }
    }

    fn matches_binary(self, file: &str, package: &str) -> bool {
        let (delimiter, extension) = match self {
            Self::Opensuse | Self::Openeuler => ('-', ".rpm"),
            Self::Debian => ('_', ".deb"),
            Self::Arch => ('-', ".pkg.tar.zst"),
            Self::Alpine => ('-', ".apk"),
        };
        file.strip_prefix(package)
            .and_then(|suffix| suffix.strip_prefix(delimiter))
            .and_then(|suffix| suffix.strip_suffix(extension))
            .is_some_and(|suffix| suffix.as_bytes().first().is_some_and(u8::is_ascii_digit))
            && !file.ends_with(".src.rpm")
            && !file.ends_with(".nosrc.rpm")
    }
}

impl Run {
    pub(super) async fn corpus(&mut self, lane: Lane) -> Result<()> {
        let corpus = self.root.join("e2e/corpus").join(lane.name());
        let manifest = Manifest::load(&corpus, lane)?;
        let deadline = self.corpus_deadline;
        let mut phase = String::from("authenticating as corpus administrator");
        let result = timeout(
            deadline,
            self.corpus_lifecycle(lane, &corpus, &manifest, &mut phase),
        )
        .await
        .with_context(|| {
            format!(
                "corpus lifecycle deadline of {}s expired while {phase}",
                deadline.as_secs()
            )
        })
        .and_then(|result| result);
        if result.is_err() {
            let packages: Vec<_> = manifest
                .package
                .iter()
                .map(|pkg| pkg.name.as_str())
                .collect();
            if let Err(diagnostics) = timeout(DIAGNOSE_LIMIT, self.diagnose(PROJECT, &packages))
                .await
                .context("diagnostics deadline")
                .and_then(|value| value)
            {
                return result.with_context(|| {
                    format!("collecting diagnostics also failed: {diagnostics:#}")
                });
            }
        }
        result
    }

    async fn corpus_lifecycle(
        &mut self,
        lane: Lane,
        corpus: &Path,
        manifest: &Manifest,
        phase: &mut String,
    ) -> Result<()> {
        self.refresh().await?;
        self.login_admin().await?;
        "creating corpus projects".clone_into(phase);
        let fixture = self.root.join("e2e/fixtures").join(lane.fixture());
        self.corpus_projects(lane, corpus, &fixture)
            .await
            .context("creating corpus projects")?;
        "seeding verified build root".clone_into(phase);
        match lane {
            Lane::Opensuse | Lane::Openeuler => {
                self.corpus_rpm_seed(corpus, matches!(lane, Lane::Openeuler))
                    .await
            }
            Lane::Debian => self.corpus_debian_seed(corpus).await,
            Lane::Arch => self.corpus_arch_seed(corpus).await,
            Lane::Alpine => self.corpus_alpine_seed(corpus).await,
        }
        .context("seeding verified build root")?;
        self.refresh().await?;
        let input = self.private.join(INPUT);
        if matches!(lane, Lane::Alpine) {
            fs::create_dir(&input)?;
            self.apk_project_key(PROJECT, &input).await?;
        } else {
            self.pin_project_key(PROJECT, INPUT).await?;
        }
        fs::rename(input.join("project.asc"), input.join("pubkey.asc"))?;
        fs::copy(
            self.ca.as_ref().context("missing CA")?,
            input.join("ca.crt"),
        )?;

        let keys = match lane {
            Lane::Opensuse => Some(fixture.join("keys")),
            Lane::Openeuler => Some(corpus.join("keys")),
            _ => None,
        };
        let fetch = Fetch::new(self, keys.as_deref()).await?;
        for package in &manifest.package {
            let name = &package.name;
            "building ".clone_into(phase);
            phase.push_str(name);
            println!("{}: building {name}", lane.name());
            self.corpus_build(lane, &fetch, package)
                .await
                .with_context(|| format!("building {name}"))?;
        }
        // A package submitted later can cause an earlier package to rebuild.
        // Capture the native releases of the final published generation.
        "waiting for publication".clone_into(phase);
        let repo_url = self.wait_corpus_publication(lane).await?;
        "recording versions".clone_into(phase);
        let mut versions = String::new();
        let mut probes = String::new();
        for package in &manifest.package {
            self.refresh().await?;
            let name = &package.name;
            let output = self.get(&format!("{TARGET}/{name}")).await?;
            let list = Document::parse(&output)?;
            ensure!(
                list.root_element().has_tag_name("binarylist"),
                "{name}: expected binarylist"
            );
            for binary in &package.install {
                let file = select_binary(
                    lane,
                    list.root_element()
                        .children()
                        .filter(|n| n.has_tag_name("binary"))
                        .filter_map(|n| n.attribute("filename")),
                    &binary.name,
                )?;
                let version = self.corpus_version(lane, name, file, &binary.name).await?;
                writeln!(versions, "{}\t{version}", binary.name)?;
                if let (Some(cmd), Some(expected)) = (&binary.probe, &binary.contains) {
                    writeln!(probes, "{}\t{cmd}\t{expected}", binary.name)?;
                }
            }
        }
        fs::write(input.join("packages.list"), &versions)?;
        fs::write(input.join("probes.tsv"), probes)?;
        fs::write(self.artifacts.join("corpus-versions.tsv"), versions)?;
        "native install".clone_into(phase);
        self.corpus_install(lane, &input, &repo_url).await
    }

    async fn corpus_projects(&mut self, lane: Lane, corpus: &Path, fixture: &Path) -> Result<()> {
        self.reset_projects(&[PROJECT, BASE]).await?;
        for (project, extra) in [
            (
                BASE,
                "<build><disable/></build><publish><disable/></publish>",
            ),
            (PROJECT, r#"<person userid="ubs-e2e" role="maintainer"/>"#),
        ] {
            let (rebuild, path) = if project == BASE {
                ("", String::new())
            } else {
                // The corpus submits producer revisions before their consumers.
                // Rebuilding earlier recipes on every output change can cycle
                // when those outputs also provide tools in the build root.
                (
                    r#" rebuild="local""#,
                    format!(r#"<path project="{BASE}" repository="standard"/>"#),
                )
            };
            let meta = format!(
                r#"<project name="{project}"><title>Nightly native install corpus</title>
                <description>Disposable black-box QA fixture</description>
                <person userid="admin" role="maintainer"/>{extra}
                <repository name="standard"{rebuild}>{path}<arch>x86_64</arch></repository></project>"#
            );
            self.admin_request(Method::PUT, &format!("/source/{project}/_meta"))
                .header("Content-Type", "application/xml")
                .body(meta)
                .send()
                .await?
                .error_for_status()?;
        }
        let overlay = corpus.join("prjconf");
        let config = if matches!(lane, Lane::Openeuler) {
            fs::read_to_string(overlay)?
        } else {
            let mut config = fs::read_to_string(fixture.join("prjconf"))?;
            match fs::read_to_string(overlay) {
                Ok(extra) => {
                    config.push('\n');
                    config.push_str(&extra);
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            config
        };
        self.admin_request(Method::PUT, &format!("/source/{BASE}/_config"))
            .header("Content-Type", "text/plain")
            .body(config)
            .send()
            .await?
            .error_for_status()?;
        self.require_worker_policy(&[PROJECT]).await
    }

    async fn corpus_build(&mut self, lane: Lane, fetch: &Fetch, package: &Package) -> Result<()> {
        let name = &package.name;
        self.refresh().await?;
        let source = format!("/source/{PROJECT}/{name}");
        self.request(Method::PUT, &format!("{source}/_meta")).header("Content-Type", "application/xml")
            .body(format!(r#"<package project="{PROJECT}" name="{name}"><title>{name}</title><description/></package>"#))
            .send().await?.error_for_status()?;
        self.osc_args(&["co", PROJECT, name], None).await?;
        let wc = self.private.join(PROJECT).join(name);
        let staged = fetch.stage(self, package, &wc).await?;
        let mut add = vec!["add"];
        add.extend(staged.iter().map(String::as_str));
        self.refresh().await?;
        self.osc_args(&add, Some(&wc)).await?;
        self.osc_args(
            &["ci", "-m", "Build locked distribution sources"],
            Some(&wc),
        )
        .await?;
        let xml = self.get(&source).await?;
        let doc = Document::parse(&xml)?;
        let digest = doc
            .root_element()
            .attribute("srcmd5")
            .context("missing committed srcmd5")?;
        fs::write(
            self.artifacts.join(format!("{name}-source.xml")),
            self.scrub(&xml),
        )?;
        timeout(self.build_timeout, self.wait_corpus_build(name, digest))
            .await
            .context("waiting for committed corpus build")??;

        let info = self
            .get(&format!("{TARGET}/{name}/_buildinfo?internal=1"))
            .await?;
        fs::write(
            self.artifacts.join(format!("{name}-buildinfo.xml")),
            self.scrub(&info),
        )?;
        let info = Document::parse(&info)?;
        let root = info.root_element();
        ensure!(
            root.has_tag_name("buildinfo")
                && root.attribute("package") == Some(name)
                && root
                    .children()
                    .any(|node| node.has_tag_name("srcmd5") && node.text() == Some(digest)),
            "{name}: buildinfo does not refer to committed revision"
        );
        for wanted in &package.after {
            let listing = self.get(&format!("{TARGET}/{wanted}")).await?;
            let provider = Document::parse(&listing)?;
            ensure!(
                provider.root_element().has_tag_name("binarylist"),
                "{wanted}: expected binarylist"
            );
            ensure!(
                selected_provider(lane, root, wanted, provider.root_element()),
                "{name}: did not select a dependency built by {wanted} in {PROJECT}"
            );
        }
        Ok(())
    }

    async fn wait_corpus_build(&mut self, package: &str, digest: &str) -> Result<()> {
        let mut previous = String::new();
        loop {
            self.refresh().await?;
            let status = self.get(RESULT).await?;
            let status_doc = Document::parse(&status)?;
            let state = status_doc
                .descendants()
                .find(|n| n.has_tag_name("status") && n.attribute("package") == Some(package))
                .and_then(|n| n.attribute("code"));
            // The package's empty revision can still report "no recipe file"
            // after commit. Only a job fenced to this revision is terminal.
            if matches!(state, Some("succeeded" | "failed")) {
                let history = self
                    .get(&format!("{TARGET}/_jobhistory?package={package}&limit=1"))
                    .await?;
                let history_doc = Document::parse(&history)?;
                if history_doc.root_element().children().any(|n| {
                    n.has_tag_name("jobhist")
                        && n.attribute("package") == Some(package)
                        && n.attribute("srcmd5") == Some(digest)
                        && n.attribute("code") == state
                }) {
                    fs::write(
                        self.artifacts.join(format!("{package}-jobs.xml")),
                        self.scrub(&history),
                    )?;
                    ensure!(
                        state == Some("succeeded"),
                        "{package} build failed at {digest}"
                    );
                    return Ok(());
                }
            }
            if status != previous {
                fs::write(
                    self.artifacts.join(format!("{package}-result.xml")),
                    self.scrub(&status),
                )?;
                previous = status;
            }
            sleep(self.poll).await;
        }
    }

    async fn corpus_version(
        &self,
        lane: Lane,
        source: &str,
        file: &str,
        binary: &str,
    ) -> Result<String> {
        ensure!(filename(file), "unsafe binary filename: {file:?}");
        let blob = self
            .request(Method::GET, &format!("{TARGET}/{source}/{file}"))
            .send()
            .await?
            .error_for_status()?;
        let mut output = tempfile::NamedTempFile::new_in(&self.private)?;
        let mut blob = blob;
        while let Some(bytes) = blob.chunk().await? {
            std::io::Write::write_all(&mut output, &bytes)?;
        }
        let (name, version) = match lane {
            Lane::Opensuse | Lane::Openeuler => {
                let fields = self
                    .exec(
                        Command::new("rpm")
                            .args([
                                "-qp",
                                "--qf",
                                "%{NAME}\\t%{EPOCHNUM}\\t%{VERSION}-%{RELEASE}\\n",
                            ])
                            .arg(output.path()),
                    )
                    .await?;
                let (name, evr) = fields
                    .trim_end()
                    .split_once('\t')
                    .context("missing RPM name")?;
                let (epoch, vr) = evr.split_once('\t').context("missing RPM epoch")?;
                (
                    name.to_owned(),
                    if epoch == "0" {
                        vr.to_owned()
                    } else {
                        format!("{epoch}:{vr}")
                    },
                )
            }
            Lane::Debian => {
                let fields = self
                    .exec(
                        Command::new("dpkg-deb")
                            .arg("-f")
                            .arg(output.path())
                            .args(["Package", "Version"]),
                    )
                    .await?;
                (
                    field(&fields, "Package: ")?.into(),
                    field(&fields, "Version: ")?.into(),
                )
            }
            Lane::Arch => {
                let fields = self
                    .exec(
                        Command::new("bsdtar")
                            .arg("-xOf")
                            .arg(output.path())
                            .arg(".PKGINFO"),
                    )
                    .await?;
                (
                    field(&fields, "pkgname = ")?.into(),
                    field(&fields, "pkgver = ")?.into(),
                )
            }
            Lane::Alpine => {
                // The v2 APK artifact's native name includes its package release.
                let version = file
                    .strip_prefix(binary)
                    .and_then(|s| s.strip_prefix('-'))
                    .and_then(|s| s.strip_suffix(".apk"))
                    .context("invalid APK artifact filename")?;
                (binary.into(), version.into())
            }
        };
        ensure!(
            name == binary && !version.is_empty() && version.bytes().all(|b| b.is_ascii_graphic()),
            "invalid binary identity for {file}"
        );
        Ok(version)
    }

    async fn wait_corpus_publication(&mut self, lane: Lane) -> Result<String> {
        let url = publish::repository_url(&self.get("/configuration").await?, PROJECT)?;
        let repo_url = if matches!(lane, Lane::Arch) {
            format!("{url}/x86_64")
        } else {
            url
        };
        let first = match lane {
            Lane::Opensuse | Lane::Openeuler => "repodata/repomd.xml",
            Lane::Debian => "InRelease",
            Lane::Arch => "ubs-e2e_corpus.db",
            Lane::Alpine => "x86_64/APKINDEX.tar.gz",
        };
        timeout(Duration::from_secs(600), async {
            loop {
                self.refresh().await?;
                if publish::is_published(&self.get(RESULT).await?, PROJECT)?
                    && self
                        .client
                        .get(format!("{repo_url}/{first}"))
                        .send()
                        .await?
                        .status()
                        .is_success()
                {
                    return Ok::<_, anyhow::Error>(());
                }
                sleep(self.poll).await;
            }
        })
        .await
        .context("waiting for signed repository publication")??;
        Ok(repo_url)
    }

    async fn corpus_install(&self, lane: Lane, input: &Path, repo_url: &str) -> Result<()> {
        fs::write(input.join("repository.url"), format!("{repo_url}\n"))?;
        fs::copy(
            self.root.join("e2e/container/verify-corpus.sh"),
            input.join("verify-corpus.sh"),
        )?;
        let image = self.pinned_image(if matches!(lane, Lane::Opensuse) {
            "leap"
        } else {
            lane.name()
        })?;
        let mut cmd = Command::new(&self.engine);
        cmd.args([
            "run",
            "--rm",
            "--platform",
            "linux/amd64",
            "--network",
            "host",
        ]);
        if let Some(host) = publish::loopback_host(&self.download_url) {
            cmd.arg("--add-host").arg(host);
        }
        cmd.arg("--mount")
            .arg(format!(
                "type=bind,source={},target=/input,readonly",
                input.display()
            ))
            .args([&image, "/bin/sh", "/input/verify-corpus.sh", lane.client()]);
        fs::write(
            self.artifacts.join("corpus-client.txt"),
            format!("{} {image} {repo_url}\n", lane.client()),
        )?;
        self.exec(&mut cmd).await?;
        Ok(())
    }
}

fn field<'a>(fields: &'a str, prefix: &str) -> Result<&'a str> {
    fields
        .lines()
        .find_map(|line| line.strip_prefix(prefix))
        .with_context(|| format!("missing binary field {prefix:?}"))
}

fn select_binary<'a>(
    lane: Lane,
    files: impl Iterator<Item = &'a str>,
    name: &str,
) -> Result<&'a str> {
    let mut candidates = files.filter(|file| lane.matches_binary(file, name));
    let found = candidates
        .next()
        .with_context(|| format!("{name} missing from build outputs"))?;
    ensure!(
        candidates.next().is_none(),
        "{name} ambiguous in build outputs"
    );
    Ok(found)
}

fn selected_provider(
    lane: Lane,
    consumer: roxmltree::Node<'_, '_>,
    source: &str,
    provider: roxmltree::Node<'_, '_>,
) -> bool {
    consumer.children().any(|node| {
        if !node.has_tag_name("bdep")
            || node.attribute("project") != Some(PROJECT)
            || node.attribute("repository") != Some("standard")
            || node.attribute("noinstall") == Some("1")
        {
            return false;
        }
        // Catalogued dependencies can omit the source package in internal
        // buildinfo. Independently match them against the producer's outputs.
        if let Some(owner) = node.attribute("package") {
            return owner == source;
        }
        let Some(name) = node.attribute("name") else {
            return false;
        };
        select_binary(
            lane,
            provider
                .children()
                .filter(|entry| entry.has_tag_name("binary"))
                .filter_map(|entry| entry.attribute("filename")),
            name,
        )
        .is_ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corpus_holds_only_pins_and_metadata() -> Result<()> {
        fn inspect(
            lane: &Path,
            dir: &Path,
            violations: &mut Vec<std::path::PathBuf>,
        ) -> Result<()> {
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                let path = entry.path();
                let kind = entry.file_type()?;
                if kind.is_dir() {
                    inspect(lane, &path, violations)?;
                    continue;
                }

                let name = entry.file_name();
                let allowed = kind.is_file()
                    && if dir == lane {
                        matches!(
                            name.to_str(),
                            Some("corpus.toml" | "PROVENANCE.md" | "prjconf" | "lock.tsv")
                        ) || path.extension().is_some_and(|ext| ext == "lock")
                    } else {
                        dir.strip_prefix(lane)? == Path::new("keys")
                            && path.extension().is_some_and(|ext| ext == "asc")
                    };
                if !allowed {
                    violations.push(path);
                }
            }
            Ok(())
        }

        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("e2e/corpus");
        let mut violations = Vec::new();
        for entry in fs::read_dir(&root)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                inspect(&path, &path, &mut violations)?;
            } else {
                violations.push(path);
            }
        }
        violations.sort_unstable();
        ensure!(
            violations.is_empty(),
            "unexpected files under e2e/corpus: {violations:#?}"
        );
        Ok(())
    }

    #[test]
    fn catalogued_provider_must_match_the_built_inventory_and_project() -> Result<()> {
        let outputs = Document::parse(
            r#"<binarylist><binary filename="zlib1g-dev_1.2.13.dfsg-1_amd64.deb"/></binarylist>"#,
        )?;
        let check = |edge: &str| -> Result<bool> {
            let info = Document::parse(edge)?;
            Ok(selected_provider(
                Lane::Debian,
                info.root_element(),
                "zlib",
                outputs.root_element(),
            ))
        };
        assert!(check(
            r#"<buildinfo><bdep name="zlib1g-dev" project="ubs-e2e:corpus" repository="standard"/></buildinfo>"#
        )?);
        assert!(!check(
            r#"<buildinfo><bdep name="zlib1g-dev" project="ubs-e2e:corpusbase" repository="standard"/></buildinfo>"#
        )?);
        assert!(!check(
            r#"<buildinfo><bdep name="zlib1g" project="ubs-e2e:corpus" repository="standard"/></buildinfo>"#
        )?);
        Ok(())
    }

    #[test]
    fn every_lane_has_provenance_and_pinned_build_inputs() -> Result<()> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("e2e/corpus");
        for lane in [
            Lane::Opensuse,
            Lane::Openeuler,
            Lane::Debian,
            Lane::Arch,
            Lane::Alpine,
        ] {
            let dir = root.join(lane.name());
            let manifest = Manifest::load(&dir, lane)?;
            let provenance = fs::read_to_string(dir.join("PROVENANCE.md"))?;
            ensure!(
                provenance.contains("corpus.toml"),
                "{lane:?}: no reference to source pins"
            );
            for pkg in manifest.package {
                ensure!(
                    provenance.contains(&pkg.name),
                    "{lane:?}: provenance omits {}",
                    pkg.name
                );
            }
        }
        Ok(())
    }

    #[test]
    fn artifact_match_does_not_choose_sibling_or_source() -> Result<()> {
        let arch = "zlib-1:1.4-1-x86_64.pkg.tar.zst";
        assert!(filename(arch));
        assert_eq!(select_binary(Lane::Arch, [arch].into_iter(), "zlib")?, arch);
        assert!(!filename("../zlib-1:1.4-1-x86_64.pkg.tar.zst"));
        assert_eq!(
            select_binary(
                Lane::Opensuse,
                [
                    "zlib-1.3-1.src.rpm",
                    "zlib-devel-1.3-1.x86_64.rpm",
                    "zlib-1.3-1.x86_64.rpm"
                ]
                .into_iter(),
                "zlib"
            )?,
            "zlib-1.3-1.x86_64.rpm"
        );
        assert!(
            select_binary(
                Lane::Arch,
                ["zlib-1-1-x86_64.pkg.tar.zst", "zlib-2-1-x86_64.pkg.tar.zst"].into_iter(),
                "zlib"
            )
            .is_err()
        );
        Ok(())
    }
}
