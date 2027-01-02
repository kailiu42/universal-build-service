// SPDX-License-Identifier: Apache-2.0

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::path::PathBuf;

use anyhow::Result;
use rpm::{Dependency, DependencyFlags as Sense};
use rpm_version::Evr;

pub(super) struct Package {
    pub id: u64,
    pub install: bool,
    pub provides_usrmerge_links: bool,
    pub path: PathBuf,
    pub requirements: Vec<Dependency>,
    pub provides: Vec<Dependency>,
}

pub(super) fn prerequisites(
    packages: &[Package],
    selected: &[bool],
    check_running: &impl Fn() -> Result<()>,
) -> Result<Vec<Vec<usize>>> {
    let mut files = BTreeMap::<_, BTreeMap<_, Vec<usize>>>::new();
    let mut capabilities = BTreeMap::<_, Vec<_>>::new();
    let compare = Sense::LESS | Sense::EQUAL | Sense::GREATER;
    for (package, &included) in packages.iter().zip(selected) {
        check_running()?;
        if included {
            for requirement in &package.requirements {
                check_running()?;
                if let Some((parent, basename)) = requirement.name.rsplit_once('/')
                    && requirement.name.starts_with('/')
                    && !requirement.flags.intersects(compare)
                {
                    files
                        .entry(&requirement.name[..parent.len() + 1])
                        .or_default()
                        .entry(basename)
                        .or_default();
                }
            }
        }
    }
    for (index, (package, &included)) in packages.iter().zip(selected).enumerate() {
        check_running()?;
        if !included {
            continue;
        }
        for provide in &package.provides {
            check_running()?;
            capabilities
                .entry(provide.name.as_str())
                .or_default()
                .push((index, provide));
        }
        if !files.is_empty() {
            let metadata = super::header::read(&mut File::open(&package.path)?)?;
            for (directory, basename) in metadata.get_file_paths_split()? {
                check_running()?;
                if let Some(providers) = files
                    .get_mut(directory)
                    .and_then(|names| names.get_mut(basename))
                {
                    providers.push(index);
                }
            }
        }
    }

    let mut result = vec![Vec::new(); packages.len()];
    for (index, (package, &included)) in packages.iter().zip(selected).enumerate() {
        check_running()?;
        if !included {
            continue;
        }
        let mut prerequisites = BTreeSet::new();
        for requirement in &package.requirements {
            check_running()?;
            // Rich expressions and rpmlib capabilities do not add edges to
            // this graph; it only orders the scheduler's selected packages.
            if requirement.name.starts_with('(') || requirement.flags.contains(Sense::RPMLIB) {
                continue;
            }
            let providers = capabilities
                .get(requirement.name.as_str())
                .into_iter()
                .flatten()
                .map(|&(index, provide)| (index, Some(provide)));
            let file_providers = requirement
                .name
                .rsplit_once('/')
                .and_then(|(parent, name)| {
                    files
                        .get(&requirement.name[..parent.len() + 1])
                        .and_then(|names| names.get(name))
                })
                .filter(|_| !requirement.flags.intersects(compare))
                .into_iter()
                .flatten()
                .map(|&index| (index, None));
            let mut chosen = None;
            for (candidate, provide) in providers.chain(file_providers) {
                check_running()?;
                if provide.is_some_and(|provide| !matches(requirement, provide)) {
                    continue;
                }
                if index == candidate {
                    chosen = None;
                    break;
                }
                chosen = Some(chosen.map_or(candidate, |old: usize| old.min(candidate)));
            }
            prerequisites.extend(chosen);
        }
        result[index].extend(prerequisites);
    }
    Ok(result)
}

fn matches(require: &Dependency, provide: &Dependency) -> bool {
    let sense = Sense::LESS | Sense::EQUAL | Sense::GREATER;
    let r = require.flags & sense;
    if r.is_empty() || require.version.is_empty() {
        return true;
    }
    let p = provide.flags & sense;
    if p.is_empty() || provide.version.is_empty() {
        return false;
    }
    let (re, rv, rr) = evr(&require.version);
    let (pe, pv, pr) = evr(&provide.version);
    let shared_release = !rr.is_empty() && !pr.is_empty();
    let revr = Evr::new(re, rv, if shared_release { rr } else { "" });
    let pevr = Evr::new(pe, pv, if shared_release { pr } else { "" });
    match revr.cmp(&pevr) {
        Ordering::Less => r.contains(Sense::GREATER) || p.contains(Sense::LESS),
        Ordering::Greater => r.contains(Sense::LESS) || p.contains(Sense::GREATER),
        Ordering::Equal => r.intersects(p),
    }
}

fn evr(input: &str) -> (&str, &str, &str) {
    let (epoch, rest) = input.split_once(':').unwrap_or(("0", input));
    let (version, release) = rest.rsplit_once('-').unwrap_or((rest, ""));
    (epoch, version, release)
}

#[cfg(test)]
mod tests {
    use super::{Dependency, Package, matches, prerequisites};

    #[test]
    fn ordering_keeps_selected_providers_and_skips_omitted_requirements() -> anyhow::Result<()> {
        let consumer = Package {
            id: 1,
            install: true,
            provides_usrmerge_links: false,
            path: Default::default(),
            requirements: vec![
                Dependency::any("libxml2"),
                Dependency::any("readline-devel"),
                Dependency::any("this-is-only-for-build-envs"),
            ],
            provides: Vec::new(),
        };
        let provider = Package {
            id: 2,
            install: true,
            provides_usrmerge_links: false,
            path: Default::default(),
            requirements: Vec::new(),
            provides: vec![Dependency::any("libxml2")],
        };
        let omitted = Package {
            id: 3,
            install: false,
            provides_usrmerge_links: false,
            path: Default::default(),
            requirements: Vec::new(),
            provides: vec![Dependency::any("readline-devel")],
        };
        let packages = [consumer, provider, omitted];
        let graph = prerequisites(&packages, &[true, true, false], &|| Ok(()))?;
        assert_eq!(graph, [vec![1], Vec::new(), Vec::new()]);
        Ok(())
    }

    #[test]
    fn versioned_requires_respect_epoch_and_missing_release() {
        let required = Dependency::eq("lib", "2:1.5");
        assert!(matches(&required, &Dependency::eq("lib", "2:1.5-3")));
        assert!(!matches(&required, &Dependency::eq("lib", "1:99-3")));
        assert!(!matches(&required, &Dependency::any("lib")));
    }
}
