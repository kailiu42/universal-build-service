use std::collections::{BTreeMap, HashMap, HashSet, btree_map::Entry};
use std::env;
use std::error::Error;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::read::GzDecoder;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use ubs_solv::depsort::{self, DepSortResult, SccMode};
use ubs_solv::expander::{ExpandProblem, ExpandRequest, Expander, ExpanderConfig};
use ubs_solv::meta::{self, GenMetaAlgo, MetaInput};
use ubs_solv::{BinaryInfo, DistType, PkgRef, Pool, PrpNotReady, RepoId, RepoOrder};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
type Results = BTreeMap<String, Value>;

#[derive(Deserialize)]
struct Case {
    name: String,
    #[serde(flatten)]
    operation: Operation,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Operation {
    Expand {
        pool: PoolInput,
        #[serde(default)]
        config: Config,
        requests: Vec<Vec<String>>,
    },
    Providers {
        pool: PoolInput,
        queries: Vec<String>,
    },
    SchedulingMaps {
        pool: PoolInput,
        local: String,
        #[serde(default)]
        notready: PrpNotReady,
    },
    Sort(SortInput),
    GenMeta {
        subpackages: Vec<String>,
        lines: Vec<String>,
        #[serde(default)]
        algo: MetaAlgorithm,
    },
    AddMeta {
        base: Vec<String>,
        input: MetaData,
        bin: String,
        packid: Option<String>,
    },
    DepthOfDifference {
        left: Vec<String>,
        right: MetaData,
    },
    Record {
        pool: PoolInput,
    },
    BuildGraph(GraphInput),
}

#[derive(Deserialize)]
struct PoolInput {
    #[serde(default)]
    dist: Distribution,
    #[serde(default)]
    unordered: bool,
    repositories: Vec<Repository>,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Distribution {
    #[default]
    Rpm,
    Deb,
    Arch,
    Apk,
}

impl From<Distribution> for DistType {
    fn from(dist: Distribution) -> Self {
        match dist {
            Distribution::Rpm => Self::Rpm,
            Distribution::Deb => Self::Deb,
            Distribution::Arch => Self::Arch,
            Distribution::Apk => Self::Apk,
        }
    }
}

#[derive(Deserialize)]
struct Repository {
    name: String,
    #[serde(flatten)]
    data: RepositoryData,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RepositoryData {
    Solv { solv: PathBuf },
    Packages { packages: Vec<Package> },
}

#[derive(Deserialize)]
struct Package {
    name: String,
    version: String,
    arch: String,
    epoch: Option<String>,
    release: Option<String>,
    source: Option<String>,
    path: Option<String>,
    id: Option<String>,
    hdrmd5: Option<String>,
    multiarch: Option<String>,
    annotation: Option<String>,
    #[serde(default)]
    provides: Vec<String>,
    #[serde(default)]
    requires: Vec<String>,
    #[serde(default)]
    conflicts: Vec<String>,
    #[serde(default)]
    obsoletes: Vec<String>,
    #[serde(default)]
    recommends: Vec<String>,
    #[serde(default)]
    suggests: Vec<String>,
    #[serde(default)]
    supplements: Vec<String>,
    #[serde(default)]
    enhances: Vec<String>,
}

impl From<Package> for BinaryInfo {
    fn from(package: Package) -> Self {
        Self {
            name: package.name,
            version: package.version,
            arch: package.arch,
            epoch: package.epoch,
            release: package.release,
            source: package.source,
            path: package.path,
            id: package.id,
            hdrmd5: package.hdrmd5,
            multiarch: package.multiarch,
            annotation: package.annotation,
            provides: package.provides,
            requires: package.requires,
            conflicts: package.conflicts,
            obsoletes: package.obsoletes,
            recommends: package.recommends,
            suggests: package.suggests,
            supplements: package.supplements,
            enhances: package.enhances,
            ..Self::default()
        }
    }
}

impl PoolInput {
    fn load(self, directory: &Path) -> Result<(Pool, Vec<RepoId>, RepoOrder)> {
        let mut pool = Pool::new();
        pool.set_disttype(self.dist.into());
        let repos = self
            .repositories
            .into_iter()
            .map(|repo| {
                let result = match repo.data {
                    RepositoryData::Solv { solv } => {
                        let path = directory.join(solv);
                        let mut bytes = fs::read(&path)
                            .map_err(|err| format!("reading {}: {err}", path.display()))?;
                        if path.extension().is_some_and(|ext| ext == "b64") {
                            bytes.retain(|byte| !byte.is_ascii_whitespace());
                            let compressed = STANDARD
                                .decode(&bytes)
                                .map_err(|err| format!("decoding {}: {err}", path.display()))?;
                            bytes.clear();
                            GzDecoder::new(compressed.as_slice())
                                .read_to_end(&mut bytes)
                                .map_err(|err| {
                                    format!("decompressing {}: {err}", path.display())
                                })?;
                        }
                        pool.repo_from_solv(&repo.name, &bytes)
                    }
                    RepositoryData::Packages { packages } => {
                        let packages: Vec<_> = packages.into_iter().map(BinaryInfo::from).collect();
                        pool.repo_from_data(&repo.name, &packages)
                    }
                };
                result.map_err(|err| format!("loading repo {}: {err}", repo.name).into())
            })
            .collect::<Result<_>>()?;
        let order = if self.unordered {
            RepoOrder::Unordered
        } else {
            RepoOrder::Ordered
        };
        pool.create_whatprovides(order)?;
        Ok((pool, repos, order))
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Config {
    prefer: Vec<String>,
    ignore: Vec<String>,
    conflict: Vec<String>,
    fileprovides: BTreeMap<String, Vec<String>>,
    ignoreconflicts: bool,
    dorecommends: bool,
    dosupplements: bool,
    keepfilerequires: bool,
}

impl From<Config> for ExpanderConfig {
    fn from(config: Config) -> Self {
        Self {
            prefer: config.prefer,
            ignore: config
                .ignore
                .into_iter()
                .flat_map(|rule| {
                    let Some((consumer, targets)) = rule.split_once(':') else {
                        return vec![rule];
                    };
                    targets
                        .trim_end_matches([':', ','])
                        .split_terminator([':', ','])
                        .map(|target| format!("{consumer}:{target}"))
                        .collect()
                })
                .collect(),
            conflict: config.conflict,
            fileprovides: config.fileprovides,
            ignore_conflicts: config.ignoreconflicts,
            do_recommends: config.dorecommends,
            do_supplements: config.dosupplements,
            keep_file_requires: config.keepfilerequires,
            ..Self::default()
        }
    }
}

#[derive(Deserialize)]
struct SortInput {
    dependencies: HashMap<String, Vec<String>>,
    map: Option<HashMap<String, String>>,
    sources: Option<HashMap<String, String>>,
    packages: Vec<String>,
    #[serde(default)]
    mode: SortMode,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SortMode {
    #[default]
    Cycles,
    Sccs,
    Both,
}

#[derive(Deserialize)]
struct GraphInput {
    pool: PoolInput,
    config: Config,
    packages: Vec<GraphPackage>,
    binary_to_source: HashMap<String, String>,
    known_binaries: HashSet<String>,
}

#[derive(Deserialize)]
struct GraphPackage {
    name: String,
    source: String,
    // The oracle has already used subpacks to prepare these arguments.
    args: Option<Vec<String>>,
    #[serde(default)]
    exclude: HashSet<String>,
    fallback: Option<Vec<String>>,
}

impl From<SortMode> for SccMode {
    fn from(mode: SortMode) -> Self {
        match mode {
            SortMode::Cycles => Self::Cycles,
            SortMode::Sccs => Self::Sccs,
            SortMode::Both => Self::Both,
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum MetaAlgorithm {
    #[default]
    Legacy,
    CycleAware,
}

impl From<MetaAlgorithm> for GenMetaAlgo {
    fn from(algo: MetaAlgorithm) -> Self {
        match algo {
            MetaAlgorithm::Legacy => Self::Legacy,
            MetaAlgorithm::CycleAware => Self::CycleAware,
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum MetaData {
    Lines(Vec<String>),
    Text(String),
}

impl MetaData {
    fn with_input<T>(&self, f: impl FnOnce(MetaInput<'_>) -> T) -> T {
        match self {
            Self::Lines(lines) => f(MetaInput::Lines(&as_bytes(lines))),
            Self::Text(text) => f(MetaInput::Text(text.as_bytes())),
        }
    }
}

fn as_bytes(lines: &[String]) -> Vec<&[u8]> {
    lines.iter().map(|line| line.as_bytes()).collect()
}

fn meta_lines(lines: impl IntoIterator<Item = impl AsRef<[u8]>>) -> Result<Value> {
    lines
        .into_iter()
        .map(|line| Ok(Value::from(str::from_utf8(line.as_ref())?)))
        .collect::<Result<Vec<_>>>()
        .map(Value::Array)
}

fn package_identity(package: PkgRef<'_>) -> Value {
    let data = package.data();
    json!([
        package.repo_name(),
        data.name,
        data.arch,
        data.epoch,
        data.version,
        data.release
    ])
}

fn package_data(data: BinaryInfo) -> Value {
    let mut result = Map::new();
    result.insert("name".into(), data.name.into());
    result.insert("arch".into(), data.arch.into());
    let mut evr = Map::new();
    evr.insert("version".into(), data.version.into());
    if let Some(epoch) = data.epoch {
        evr.insert("epoch".into(), epoch.into());
    }
    if let Some(release) = data.release {
        evr.insert("release".into(), release.into());
    }
    result.insert("evr".into(), Value::Object(evr));
    for (name, value) in [
        ("source", data.source),
        ("location", data.path),
        ("storage_id", data.id),
        ("header_md5", data.hdrmd5),
        ("multiarch", data.multiarch),
        ("annotation", data.annotation),
    ] {
        if let Some(value) = value {
            result.insert(name.into(), value.into());
        }
    }
    let mut dependencies = Map::new();
    for (name, deps) in [
        ("provides", data.provides),
        ("requires", data.requires),
        ("conflicts", data.conflicts),
        ("obsoletes", data.obsoletes),
        ("recommends", data.recommends),
        ("suggests", data.suggests),
        ("supplements", data.supplements),
        ("enhances", data.enhances),
    ] {
        if !deps.is_empty() {
            dependencies.insert(name.into(), json!(deps));
        }
    }
    result.insert("deps".into(), Value::Object(dependencies));
    Value::Object(result)
}

fn problem_kinds(problems: Vec<ExpandProblem>) -> Result<Vec<&'static str>> {
    let mut kinds = Vec::new();
    for problem in problems {
        kinds.push(match problem {
            ExpandProblem::NoProvider { .. } => "no_provider",
            ExpandProblem::ConflictingProviders { .. } => "conflicting_providers",
            ExpandProblem::Choice { .. } => "choice",
            ExpandProblem::BadDependency { .. } => "invalid_dependency",
            ExpandProblem::AlwaysConflicts { .. } => "always_conflicts",
            ExpandProblem::Conflict {
                provider: false, ..
            }
            | ExpandProblem::Blocked {
                provider: false, ..
            } => "conflict",
            // These are supporting details of a NoProvider or ConflictingProviders problem.
            ExpandProblem::ProvidedVersion { .. }
            | ExpandProblem::Conflict { provider: true, .. }
            | ExpandProblem::Blocked { provider: true, .. }
            | ExpandProblem::ProviderBreaksRequirement { .. } => continue,
            other => return Err(other.into()),
        });
    }
    Ok(kinds)
}

fn sort_output(result: DepSortResult<&String>, mode: SccMode) -> Map<String, Value> {
    let DepSortResult { order, mut cycles } = result;
    let mut output = Map::new();
    output.insert("order".into(), json!(order));
    match mode {
        SccMode::Cycles => {
            output.insert("cycles".into(), json!(cycles));
        }
        SccMode::Sccs => {
            output.insert("sccs".into(), json!(cycles));
        }
        SccMode::Both => {
            let broken = if let Some(separator) = cycles.iter().position(Vec::is_empty) {
                let broken = cycles.split_off(separator + 1);
                cycles.pop();
                broken
            } else {
                Vec::new()
            };
            output.insert("cycles".into(), json!(broken));
            output.insert("sccs".into(), json!(cycles));
        }
    }
    output
}

fn build_graph(mut graph: GraphInput, directory: &Path) -> Result<Value> {
    let (mut pool, _, _) = graph.pool.load(directory)?;
    let expander = Expander::new(&mut pool, &graph.config.into());
    graph.packages.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    let mut answers = Map::new();
    let mut dependencies = HashMap::new();
    let mut sources = HashMap::new();
    let mut candidates = Vec::with_capacity(graph.packages.len());
    for package in graph.packages {
        if sources
            .insert(package.name.clone(), package.source)
            .is_some()
        {
            return Err(format!("duplicate graph package {}", package.name).into());
        }
        if let Some(args) = package.args {
            let (answer, mut used) =
                match expander.expand(&mut pool, &ExpandRequest::from_args(args)) {
                    Ok(mut result) => {
                        result.packages.retain(|dep| !package.exclude.contains(dep));
                        (None, result.packages)
                    }
                    Err(_) => (
                        Some(json!({ "ok": false })),
                        package.fallback.ok_or_else(|| {
                            format!("missing fallback for failed graph package {}", package.name)
                        })?,
                    ),
                };
            let answer = answer.unwrap_or_else(|| {
                // Preserve expansion order below because it influences graph traversal.
                let mut packages: Vec<_> = used.iter().collect();
                packages.sort_unstable();
                json!({ "ok": true, "packages": packages })
            });
            used.retain(|dep| {
                graph.binary_to_source.contains_key(dep) || !graph.known_binaries.contains(dep)
            });
            answers.insert(package.name.clone(), answer);
            dependencies.insert(package.name.clone(), used);
        }
        candidates.push(package.name);
    }
    let mode = SccMode::Both;
    let result = depsort::depsort2(
        &dependencies,
        Some(&graph.binary_to_source),
        Some(&sources),
        &candidates,
        mode,
    );
    let mut result = sort_output(result, mode);
    result.insert("packages".into(), Value::Object(answers));
    Ok(Value::Object(result))
}

fn evaluate(operation: Operation, directory: &Path) -> Result<Value> {
    Ok(match operation {
        Operation::Expand {
            pool,
            config,
            requests,
        } => {
            let (mut pool, _, order) = pool.load(directory)?;
            let config = config.into();
            Value::Array(
                requests
                    .into_iter()
                    .map(|args| {
                        pool.create_whatprovides(order)?;
                        let expander = Expander::new(&mut pool, &config);
                        let extract_native = args
                            .iter()
                            .any(|arg| arg.split('\0').next() == Some("--extractnative--"));
                        Ok(match expander.expand(&mut pool, &ExpandRequest::from_args(args)) {
                            Ok(mut result) => {
                                result.packages.sort_unstable();
                                if extract_native {
                                    let mut native = result
                                        .native
                                        .splitn_mut(2, |arg| arg == "--directdepsend--");
                                    let direct = native.next().unwrap_or_default();
                                    let indirect = native.next().unwrap_or_default();
                                    direct.sort_unstable();
                                    indirect.sort_unstable();
                                    json!({
                                        "ok": true,
                                        "packages": result.packages,
                                        "native": { "direct": direct, "indirect": indirect },
                                    })
                                } else {
                                    json!({ "ok": true, "packages": result.packages })
                                }
                            }
                            Err(problems) => {
                                json!({ "ok": false, "problem_kinds": problem_kinds(problems)? })
                            }
                        })
                    })
                    .collect::<Result<_>>()?,
            )
        }
        Operation::Providers { pool, queries } => {
            let (mut pool, _, _) = pool.load(directory)?;
            Value::Array(
                queries
                    .into_iter()
                    .map(|query| {
                        let mut providers: Vec<_> = pool
                            .whatprovides(&query)
                            .into_iter()
                            .filter(|id| id.get() > 1)
                            .map(|id| {
                                pool.pkg(id).map(package_identity).ok_or_else(|| {
                                    format!("missing provider package {id:?}").into()
                                })
                            })
                            .collect::<Result<_>>()?;
                        providers.sort_by_cached_key(Value::to_string);
                        Ok(Value::Array(providers))
                    })
                    .collect::<Result<_>>()?,
            )
        }
        Operation::SchedulingMaps {
            pool,
            local,
            notready,
        } => {
            let (pool, _, _) = pool.load(directory)?;
            let mut result = pool.prepare_hashes(&local, &notready);
            let packages: BTreeMap<_, _> = result
                .dep2pkg
                .into_iter()
                .map(|(name, id)| {
                    let pkg = pool
                        .pkg(id)
                        .ok_or_else(|| format!("missing prepared package {name}"))?;
                    Ok((name, package_identity(pkg)))
                })
                .collect::<Result<_>>()?;
            for subpackages in result.subpacks.values_mut() {
                subpackages.sort_unstable();
            }
            json!({
                "binary_to_package": packages,
                "binary_to_source": result.dep2src,
                "local_binaries": result.depislocal,
                "not_ready_sources": result.notready,
                "subpackages": result.subpacks,
            })
        }
        Operation::Sort(input) => {
            let mode = input.mode.into();
            let result = depsort::depsort2(
                &input.dependencies,
                input.map.as_ref(),
                input.sources.as_ref(),
                &input.packages,
                mode,
            );
            Value::Object(sort_output(result, mode))
        }
        Operation::GenMeta {
            subpackages,
            lines,
            algo,
        } => meta_lines(meta::gen_meta(
            &as_bytes(&subpackages),
            &as_bytes(&lines),
            algo.into(),
        )?)?,
        Operation::AddMeta {
            base,
            input,
            bin,
            packid,
        } => {
            let mut output = base.into_iter().map(String::into_bytes).collect();
            input.with_input(|input| {
                meta::add_meta(
                    &mut output,
                    input,
                    bin.as_bytes(),
                    packid.as_deref().map(str::as_bytes),
                );
            });
            meta_lines(output)?
        }
        Operation::DepthOfDifference { left, right } => {
            json!(right.with_input(|input| meta::diffdepth_meta(&as_bytes(&left), input))?)
        }
        Operation::Record { pool } => {
            let (pool, repos, _) = pool.load(directory)?;
            Value::Array(
                repos
                    .into_iter()
                    .flat_map(|repo| pool.packages(repo))
                    .map(|id| {
                        pool.pkg(id)
                            .map(|pkg| package_data(pkg.data()))
                            .ok_or_else(|| format!("missing repository package {id:?}").into())
                    })
                    .collect::<Result<_>>()?,
            )
        }
        Operation::BuildGraph(graph) => build_graph(graph, directory)?,
    })
}

fn evaluate_all(cases: Vec<Case>, directory: &Path) -> Result<Results> {
    let mut results = Results::new();
    for case in cases {
        match results.entry(case.name) {
            Entry::Vacant(entry) => {
                let result = evaluate(case.operation, directory)
                    .map_err(|err| format!("case {}: {err}", entry.key()))?;
                entry.insert(result);
            }
            Entry::Occupied(entry) => {
                return Err(format!("duplicate case {}", entry.key()).into());
            }
        }
    }
    Ok(results)
}

fn main() -> Result<()> {
    let mut args = env::args_os().skip(1);
    let directory = match (args.next(), args.next(), args.next()) {
        (Some(flag), Some(path), None) if flag == "--workdir" => PathBuf::from(path),
        _ => return Err("usage: case-runner --workdir <dir>".into()),
    };
    let cases = serde_json::from_reader(io::stdin().lock())
        .map_err(|err| format!("reading cases from stdin: {err}"))?;
    let results = evaluate_all(cases, &directory)?;
    let mut stdout = io::stdout().lock();
    serde_json::to_writer(&mut stdout, &results)?;
    writeln!(stdout)?;
    Ok(())
}
