use std::{collections::HashSet, fs, path::Path};

use anyhow::{Context, Result, ensure};
use reqwest::Url;
use serde::Deserialize;

use super::Lane;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Manifest {
    pub package: Vec<Package>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Package {
    pub name: String,
    #[serde(default)]
    pub after: Vec<String>,
    pub source: Vec<Source>,
    pub install: Vec<Install>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Source {
    pub url: String,
    pub sha256: String,
    pub kind: SourceKind,
    pub name: Option<String>,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub(super) enum SourceKind {
    Srpm,
    RecipeArchive,
    RecipeFile,
    File,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Install {
    pub name: String,
    pub probe: Option<String>,
    pub contains: Option<String>,
}

pub(super) fn filename(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !matches!(name, "." | "..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-~:@".contains(&b))
}

fn package_name(name: &str) -> bool {
    filename(name) && name.as_bytes()[0].is_ascii_alphanumeric() && !name.contains([':', '@'])
}

fn field(value: &str) -> bool {
    !value.is_empty() && !value.chars().any(char::is_control)
}

impl Manifest {
    pub(super) fn load(dir: &Path, lane: Lane) -> Result<Self> {
        let path = dir.join("corpus.toml");
        let manifest: Self = toml::from_str(&fs::read_to_string(&path)?)
            .with_context(|| format!("parsing {}", path.display()))?;
        manifest
            .validate(lane)
            .with_context(|| format!("{lane:?} manifest"))?;
        Ok(manifest)
    }

    fn validate(&self, lane: Lane) -> Result<()> {
        ensure!(
            self.package.len() >= 8,
            "expected at least eight upstream source packages"
        );
        let mut sources = HashSet::new();
        let mut binaries = HashSet::new();
        let mut chain = false;
        let mut split = false;
        let mut probe = false;
        for package in &self.package {
            let name = package.name.as_str();
            ensure!(
                package_name(name) && !sources.contains(name),
                "invalid or duplicate package: {name}"
            );
            let mut dependencies = HashSet::new();
            for dep in &package.after {
                ensure!(
                    sources.contains(dep.as_str()) && dependencies.insert(dep),
                    "{name}: dependency {dep} must precede consumer and not repeat"
                );
                chain = true;
            }
            sources.insert(name);
            let mut files = HashSet::new();
            for source in &package.source {
                let url = Url::parse(&source.url)?;
                ensure!(
                    url.scheme() == "https"
                        && url.host_str().is_some()
                        && url.username().is_empty()
                        && url.password().is_none()
                        && url.fragment().is_none(),
                    "{name}: expected HTTPS URL without credentials or fragment"
                );
                ensure!(
                    source.sha256.len() == 64
                        && source
                            .sha256
                            .bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                    "{name}: invalid source SHA-256"
                );
                match source.kind {
                    SourceKind::File | SourceKind::RecipeFile => {
                        ensure!(
                            source
                                .name
                                .as_deref()
                                .is_some_and(|s| filename(s) && files.insert(s)),
                            "{name}: invalid or duplicate input filename"
                        );
                    }
                    SourceKind::Srpm | SourceKind::RecipeArchive => {
                        ensure!(
                            source.name.is_none(),
                            "{name}: archive input cannot have an upload filename"
                        );
                    }
                }
            }
            let count = |kind| package.source.iter().filter(|s| s.kind == kind).count();
            let right_recipe = match lane {
                Lane::Opensuse | Lane::Openeuler => {
                    package.source.len() == 1 && count(SourceKind::Srpm) == 1
                }
                Lane::Debian => {
                    count(SourceKind::RecipeFile) == 1
                        && count(SourceKind::File) + 1 == package.source.len()
                        && package.source.iter().all(|s| {
                            (s.kind == SourceKind::RecipeFile)
                                == s.name.as_deref().is_some_and(|name| name.ends_with(".dsc"))
                        })
                }
                Lane::Arch => {
                    count(SourceKind::RecipeArchive) == 1
                        && count(SourceKind::File) + 1 == package.source.len()
                }
                Lane::Alpine => {
                    count(SourceKind::RecipeFile) == 1
                        && count(SourceKind::File) + 1 == package.source.len()
                        && package.source.iter().any(|s| {
                            s.kind == SourceKind::RecipeFile
                                && s.name.as_deref() == Some("APKBUILD")
                        })
                }
            };
            ensure!(right_recipe, "{name}: recipe inputs don't match format");
            ensure!(
                !package.install.is_empty(),
                "{name}: no binary package selected"
            );
            split |= package.install.len() > 1;
            for install in &package.install {
                ensure!(
                    package_name(&install.name) && binaries.insert(install.name.as_str()),
                    "{name}: invalid or repeated binary {}",
                    install.name
                );
                match (&install.probe, &install.contains) {
                    (None, None) => {}
                    (Some(cmd), Some(expected)) if field(cmd) && field(expected) => probe = true,
                    _ => anyhow::bail!(
                        "{name}: probe and expectation must both be nonempty TSV fields"
                    ),
                }
            }
        }
        ensure!(
            chain && split && probe,
            "expected a build chain, split binaries, and an executable probe"
        );
        Ok(())
    }
}
