#[path = "../../tests/common/real_corpus.rs"]
mod corpus;
#[path = "../../tests/common/corpus_solv.rs"]
mod corpus_solv;

use std::{collections::BTreeMap, time::Instant};

use anyhow::{Context, Result, ensure};
use serde_json::json;
use ubs_buildrecipe::prjconf::RepositoryFormat;
use ubs_model::types::{MultibuildName, Prpa};

use super::{Expanded, Prepared, PreparedPackage, RepoOrder, expand, expand_loaded, solv_list};
use crate::solv::RepositorySolv;
use corpus::{ARCH, Corpus, Graph, PackageResult};
use corpus_solv::{new_pool, snapshot_bytes};

fn prepared(corpus: &Corpus, graph: &Graph) -> Result<(Prepared, RepositoryFormat)> {
    let (_, config, format) = corpus.config(graph)?;
    let mut solv = Vec::with_capacity(graph.repositories.len());
    for (index, repo) in graph.repositories.iter().enumerate() {
        let target = Prpa::new(
            format!("Corpus:{index}").parse()?,
            "standard".parse()?,
            ARCH.parse()?,
        );
        let bytes = snapshot_bytes(&corpus.snapshot(repo))
            .with_context(|| format!("{}/{}: repository snapshot", graph.distro, repo.name))?;
        solv.push(RepositorySolv {
            target,
            generation: 0,
            bytes: bytes.into(),
        });
    }
    let target = solv[0].target.clone();
    let mut packages = BTreeMap::<MultibuildName, _>::new();
    for source in &graph.packages {
        let (kind, file, info) = source
            .recipe(&config, format)
            .with_context(|| format!("recipe {}/{}", graph.distro, source.name))?;
        let package = PreparedPackage::from_corpus(target.project().clone(), kind, file, info)?;
        ensure!(
            packages.insert(source.name.parse()?, package).is_none(),
            "{}: duplicate package {}",
            graph.distro,
            source.name
        );
    }
    Ok((
        Prepared {
            target,
            config,
            other_configs: BTreeMap::new(),
            configs: BTreeMap::new(),
            project_flags: Vec::new(),
            linked_build: None,
            links: Vec::new(),
            link_projects: Vec::new(),
            packages,
            solv,
        },
        format,
    ))
}

fn expand_corpus(input: &Prepared, graph: &Graph, format: RepositoryFormat) -> Result<Expanded> {
    if !matches!(format, RepositoryFormat::Arch | RepositoryFormat::Apk) {
        return expand(input);
    }

    // BSSolv resolves owners from the same catalog without rewriting the
    // snapshot. Serializing again can change libsolv's dependency order.
    let mut owners = BTreeMap::new();
    for source in &graph.packages {
        for binary in &source.subpacks {
            owners
                .entry(binary.as_str())
                .and_modify(|owner| {
                    if *owner != Some(source.name.as_str()) {
                        *owner = None;
                    }
                })
                .or_insert(Some(source.name.as_str()));
        }
    }
    let mut pool = new_pool(format);
    for repository in &input.solv {
        let name = repository.target.prp().to_string();
        // APKINDEX does not supply artifact locations required by :full.
        let repo = if format == RepositoryFormat::Apk {
            pool.repo_from_solv(&name, &repository.bytes)?
        } else {
            pool.repo_from_full_solv(&name, &repository.bytes)?
        };
        let producers = pool
            .packages(repo)
            .filter_map(|id| {
                let package = pool.pkg(id)?;
                Some((id, owners.get(package.name()).copied().flatten()?))
            })
            .collect::<Vec<_>>();
        pool.set_repo_producers(repo, producers)?;
    }
    pool.create_whatprovides(RepoOrder::Ordered)?;
    expand_loaded(input, None, format, pool)
}

#[test]
#[ignore = "real corpus; run by solver-corpus"]
fn curated_graph() -> Result<()> {
    let corpus = Corpus::current();
    ensure!(
        !corpus.full,
        "curated graph does not use UBS_SCHED_FULL_GRAPH"
    );
    for distro in corpus.distros() {
        compare_graph(&corpus, distro)?;
    }
    Ok(())
}

mod full_graph {
    use super::*;

    // Independent tests keep a discrepancy in one distribution from hiding
    // the results of the others.
    macro_rules! distro {
        ($name:ident) => {
            #[test]
            #[ignore = "complete upstream repository; run by scheduler-full-graph"]
            fn $name() -> Result<()> {
                let corpus = Corpus::current();
                ensure!(
                    corpus.full,
                    "set UBS_SCHED_FULL_GRAPH to the prepared corpus"
                );
                compare_graph(&corpus, stringify!($name))
            }
        };
    }

    distro!(opensuse);
    distro!(openeuler);
    distro!(debian);
    distro!(arch);
    distro!(alpine);
}

fn compare_graph(corpus: &Corpus, distro: &str) -> Result<()> {
    let graph = corpus.read_graph(distro)?;
    let golden = corpus.read_golden(distro)?;
    let (inputs, format) = prepared(corpus, &graph)?;
    let start = Instant::now();
    let expanded =
        expand_corpus(&inputs, &graph, format).with_context(|| format!("expand {distro}"))?;
    corpus.report(
        &format!("scheduler-expand-{distro}.json"),
        &[json!({
            "distro": distro,
            "packages": graph.packages.len(),
            "expanded": expanded.tracked.len(),
            "scc_sizes": expanded.sccs.iter().map(Vec::len).collect::<Vec<_>>(),
            "elapsed_ms": start.elapsed().as_millis(),
        })],
    )?;
    for (name, expected) in &golden.packages {
        let actual = expanded
            .tracked
            .get(name.as_str())
            .with_context(|| format!("{distro}/{name}: no expansion result"))?;
        match (expected, actual) {
            (PackageResult::Deps { deps }, Ok(actual)) => {
                assert_eq!(
                    *deps,
                    solv_list(actual).map_err(anyhow::Error::msg)?,
                    "{distro}/{name}"
                );
            }
            (PackageResult::Errors { errors }, Err(actual)) => {
                assert_eq!(
                    *errors,
                    solv_list(&actual.diagnostics).map_err(anyhow::Error::msg)?,
                    "{distro}/{name}"
                );
            }
            _ => anyhow::bail!("{distro}/{name}: expected {expected:?}, got {actual:?}"),
        }
    }
    assert_eq!(
        expanded.tracked.len(),
        golden.packages.len(),
        "{distro}: expansion coverage"
    );
    assert_eq!(names(&expanded.order), golden.order, "{distro}: order");
    assert_eq!(groups(&expanded.cycles), golden.cycles, "{distro}: cycles");
    assert_eq!(groups(&expanded.sccs), golden.sccs, "{distro}: SCCs");
    println!(
        "{distro}: {} packages; {} SCCs (largest {}); expand/sort {:?}",
        graph.packages.len(),
        expanded.sccs.len(),
        expanded.sccs.iter().map(Vec::len).max().unwrap_or(0),
        start.elapsed()
    );
    Ok(())
}

fn names(packages: &[MultibuildName]) -> Vec<&str> {
    packages.iter().map(MultibuildName::as_str).collect()
}

fn groups(groups: &[Vec<MultibuildName>]) -> Vec<Vec<&str>> {
    groups.iter().map(|group| names(group)).collect()
}
