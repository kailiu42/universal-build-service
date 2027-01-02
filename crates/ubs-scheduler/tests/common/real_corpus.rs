use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use ubs_buildrecipe::{
    prjconf::{BuildConfig, effective_format, read_ubs_config},
    recipe::{RecipeContext, RecipeInfo, parse_typed},
};
use ubs_model::types::{FileName, RecipeType, RepositoryFormat};

pub(super) const ARCH: &str = "x86_64";
const CURATED: &[&str] = &["opensuse", "openeuler", "debian", "arch"];
const ALPINE: &str = "alpine";

pub(super) struct Corpus {
    root: PathBuf,
    pub full: bool,
}

impl Corpus {
    pub fn current() -> Self {
        let full = env::var_os("UBS_SCHED_FULL_GRAPH");
        Self {
            full: full.is_some(),
            root: full.map_or_else(
                || Path::new(env!("CARGO_MANIFEST_DIR")).join("../ubs-solv/difftest/real"),
                PathBuf::from,
            ),
        }
    }

    pub fn distros(&self) -> impl Iterator<Item = &'static str> {
        CURATED.iter().copied().chain(self.full.then_some(ALPINE))
    }

    pub fn read_graph(&self, distro: &str) -> Result<Graph> {
        let mut graph: Graph = self.read_json(&format!("{distro}.graph.json"))?;
        ensure!(
            !graph.packages.is_empty() && !graph.repositories.is_empty(),
            "incomplete graph for {distro}"
        );
        graph.distro = distro.to_owned();
        Ok(graph)
    }

    pub fn read_golden(&self, distro: &str) -> Result<Golden> {
        self.read_json(&format!("{distro}.graph-golden.json"))
    }

    pub fn config(&self, graph: &Graph) -> Result<(String, BuildConfig, RepositoryFormat)> {
        let path = self.root.join(&graph.prjconf);
        let text = fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
        let config = read_ubs_config(ARCH.as_bytes(), text.as_bytes());
        ensure!(
            config.parse_error.is_none(),
            "{}: {:?}",
            path.display(),
            config.parse_error
        );
        let format = effective_format(&config).map_err(anyhow::Error::msg)?;
        ensure!(
            format.binary() == graph.dist,
            "{}: graph {} does not match config {}",
            graph.distro,
            graph.dist,
            format.binary(),
        );
        Ok((text, config, format))
    }

    pub fn snapshot(&self, repo: &Repository) -> PathBuf {
        let path = self.root.join(&repo.solv);
        if self.full {
            path
        } else {
            let mut name = path.into_os_string();
            name.push(".b64");
            name.into()
        }
    }

    pub fn report(&self, name: &str, entries: &[serde_json::Value]) -> Result<()> {
        if self.full {
            let path = self.root.join(name);
            fs::write(&path, serde_json::to_vec_pretty(entries)?)
                .with_context(|| format!("write {}", path.display()))?;
        }
        Ok(())
    }

    fn read_json<T: serde::de::DeserializeOwned>(&self, file: &str) -> Result<T> {
        let path = self.root.join(file);
        let bytes = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
        serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))
    }
}

#[derive(Deserialize)]
pub(super) struct Graph {
    #[serde(skip)]
    pub distro: String,
    pub dist: String,
    pub repositories: Vec<Repository>,
    pub prjconf: PathBuf,
    pub packages: Vec<Source>,
}

#[derive(Deserialize)]
pub(super) struct Repository {
    pub name: String,
    pub solv: PathBuf,
}

#[derive(Deserialize)]
pub(super) struct Source {
    pub name: String,
    version: String,
    deps: Vec<String>,
    pub subpacks: Vec<String>,
    multibuild: Option<String>,
    dsc: Option<String>,
    apkbuild: Option<String>,
}

impl Source {
    pub fn base(&self) -> Result<&str> {
        match (&self.multibuild, self.name.split_once(':')) {
            (None, None) => Ok(&self.name),
            (Some(flavor), Some((base, suffix))) if flavor == suffix => Ok(base),
            _ => anyhow::bail!("inconsistent multibuild for {}", self.name),
        }
    }

    pub fn recipe(
        &self,
        config: &BuildConfig,
        format: RepositoryFormat,
    ) -> Result<(RecipeType, FileName, RecipeInfo)> {
        let base = self.base()?;
        let (kind, file): (_, FileName) = match format {
            RepositoryFormat::Rpm => (RecipeType::Spec, format!("{base}.spec").parse()?),
            RepositoryFormat::Debian => (RecipeType::Dsc, format!("{base}.dsc").parse()?),
            RepositoryFormat::Arch => (RecipeType::Arch, "PKGBUILD".parse()?),
            RepositoryFormat::Apk => (RecipeType::Apk, "APKBUILD".parse()?),
        };
        let mut info = match format {
            RepositoryFormat::Debian => {
                let dsc = self
                    .dsc
                    .as_deref()
                    .context("missing Debian source stanza")?;
                // Sources uses Package, whereas the production .dsc parser uses Source.
                if dsc.lines().any(|line| {
                    line.split_once(':')
                        .is_some_and(|(field, _)| field.eq_ignore_ascii_case("Source"))
                }) {
                    ubs_buildrecipe::recipe::deb::parse(config, dsc.as_bytes())?
                } else {
                    let input = format!("Source: {base}\n{dsc}");
                    ubs_buildrecipe::recipe::deb::parse(config, input.as_bytes())?
                }
            }
            RepositoryFormat::Apk => {
                let input = self
                    .apkbuild
                    .as_deref()
                    .context("missing upstream APKBUILD")?;
                parse_typed(
                    kind,
                    config,
                    input.as_bytes(),
                    &RecipeContext::for_package(base.as_bytes()),
                )?
            }
            _ => {
                let mut info = RecipeInfo::default();
                info.name = Some(base.into());
                info.version = Some(self.version.as_str().into());
                info.deps = self.deps.iter().map(|dep| dep.as_str().into()).collect();
                info
            }
        };
        info.subpacks = self
            .subpacks
            .iter()
            .map(|name| name.as_str().into())
            .collect();
        Ok((kind, file, info))
    }
}

#[derive(Deserialize)]
pub(super) struct Golden {
    pub packages: BTreeMap<String, PackageResult>,
    pub order: Vec<String>,
    pub cycles: Vec<Vec<String>>,
    pub sccs: Vec<Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(super) enum PackageResult {
    Deps { deps: Vec<String> },
    Errors { errors: Vec<String> },
}
