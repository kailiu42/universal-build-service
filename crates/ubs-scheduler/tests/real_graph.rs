#[expect(
    dead_code,
    reason = "the shared scheduler fixture supports several scenario suites"
)]
mod common;
#[path = "common/real_corpus.rs"]
mod corpus;

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use anyhow::{Context, Result, ensure};
use common::{Fixture, Package, Project, REPO, corpus_repo};
use corpus::{ARCH, Corpus, Golden, Graph, PackageResult};
use serde_json::json;
use ubs_buildrecipe::prjconf::{BuildConfig, RepositoryFormat};
use ubs_db::build::{
    jobs::{BuildJobRepository as _, BuildJobState, ImportKey, PgBuildJobs, PrivateImport},
    lock_repository_writer,
    meta::{BuildMeta, BuildMetaContents, BuildMetaRepository as _, PgBuildMeta, meta_md5},
    scc::{
        ledger::{self, CompletionStatus, Guard, Run},
        policy::write_policy,
        roots,
        views::{self, ViewKind},
    },
    scheduling::list_target_jobs,
};
use ubs_model::{
    scc::{
        ArtifactRef, OnLimit, PolicyMode, PolicyOptions, PolicyRevision, RunState, ViewRevision,
        WaveLimit,
    },
    types::{BuildOutcome, MultibuildName, PackageCode},
};
use ubs_scheduler::expand::Expanded;
use ubs_solv::BinaryInfo;
use ubs_storage_client::{
    ShardId, routes,
    scc::{
        PrepareResponse, SCC_SCHEDULER_VERSION, SCC_SCHEDULER_VERSION_HEADER, Snapshot,
        SnapshotMeta, SnapshotSuccess,
    },
};
use wiremock::{
    Mock, Request, ResponseTemplate,
    matchers::{body_json, method, path},
};

const DISTROS: &[&str] = &["openeuler", "debian", "opensuse"];
const LOCAL: &str = "Corpus";
const MAX_WAVES: u8 = 4;
const LARGE: usize = 3000;

fn dependencies<'a>(golden: &'a Golden, name: &str) -> &'a [String] {
    match &golden.packages[name] {
        PackageResult::Deps { deps } => deps,
        PackageResult::Errors { errors } => panic!("{name}: cannot schedule unresolved {errors:?}"),
    }
}

fn closure<'a, 's>(
    golden: &'a Golden,
    sources: impl IntoIterator<Item = &'s str>,
) -> BTreeSet<&'a str> {
    sources
        .into_iter()
        .flat_map(|name| dependencies(golden, name))
        .map(String::as_str)
        .collect()
}

struct Foundation {
    config: String,
    format: RepositoryFormat,
    repositories: Vec<(String, BTreeMap<String, BinaryInfo>)>,
}

impl Foundation {
    async fn load(
        corpus: &Corpus,
        graph: &Graph,
        config: String,
        format: RepositoryFormat,
        packages: BTreeMap<String, Package>,
        tracked: &BTreeSet<&str>,
    ) -> Result<(Self, Expanded)> {
        let mut snapshots = Vec::new();
        let mut foundation = Self {
            config,
            format,
            repositories: Vec::new(),
        };
        for repo in &graph.repositories {
            let name = format!("Foundation:{}", repo.name);
            let repo = corpus_repo(&corpus.snapshot(repo), format)?;
            foundation.repositories.push((name.clone(), repo.headers));
            snapshots.push((name, repo.bytes));
        }
        // OBS's get_deps oracle omits install-only inputs, such as glibc in
        // openEuler. Resolve worker inputs against the original snapshots
        // before narrowing the foundation to the rows each case must pin.
        let fixture =
            Fixture::start_corpus(foundation.projects(&BTreeSet::new(), packages, Vec::new()))
                .await?;
        let expanded = fixture.corpus_build_inputs(LOCAL, &snapshots).await;
        fixture.close().await;
        let expanded =
            expanded.with_context(|| format!("{}: resolve worker build roots", graph.distro))?;
        let required = tracked
            .iter()
            .copied()
            .chain(build_inputs(
                &expanded,
                expanded.packages.keys().map(MultibuildName::as_str),
            )?)
            .collect::<BTreeSet<_>>();
        let mut missing = required.clone();
        for (_, headers) in &mut foundation.repositories {
            headers.retain(|name, _| {
                missing.remove(name.as_str());
                required.contains(name.as_str())
            });
        }
        ensure!(
            missing.is_empty(),
            "{}: {} oracle binaries absent from snapshots: {:?}",
            graph.distro,
            missing.len(),
            missing.iter().take(20).collect::<Vec<_>>()
        );
        Ok((foundation, expanded))
    }

    fn binary(&self, name: &str) -> &BinaryInfo {
        self.repositories
            .iter()
            .find_map(|(_, binaries)| binaries.get(name))
            .expect("oracle build root loaded from upstream")
    }

    fn projects(
        &self,
        required: &BTreeSet<&str>,
        packages: BTreeMap<String, Package>,
        seeds: Vec<BinaryInfo>,
    ) -> BTreeMap<String, Project> {
        let mut projects = BTreeMap::new();
        let mut paths = Vec::new();
        // A downstream project inherits this config from its base repository;
        // it does not set OBS's `_is_this_project` macro on upstream directives.
        let mut inherited_config = Some(self.config.clone());
        for (name, binaries) in &self.repositories {
            let headers = required
                .iter()
                .filter_map(|&bin| binaries.get(bin).map(|info| (bin.to_owned(), info.clone())))
                .collect();
            projects.insert(
                name.clone(),
                Project::upstream(headers, self.format, inherited_config.take()),
            );
            paths.push(name.clone());
        }
        projects.insert(
            LOCAL.into(),
            Project::corpus(paths, packages, seeds, self.format),
        );
        projects
    }
}

fn build_inputs<'a>(
    expanded: &'a Expanded,
    sources: impl IntoIterator<Item = &'a str>,
) -> Result<BTreeSet<&'a str>> {
    let mut binaries = BTreeSet::new();
    for name in sources {
        let package: MultibuildName = name.parse()?;
        ensure!(
            !expanded.build_errors.contains_key(&package),
            "{name}: {}",
            expanded.build_errors[&package]
        );
        let build = expanded.packages[&package]
            .as_ref()
            .map_err(|error| anyhow::anyhow!("{name}: {error}"))?;
        binaries.extend(
            build
                .build_dependencies
                .iter()
                .filter_map(|dependency| dependency.name.as_deref()),
        );
    }
    Ok(binaries)
}

fn corpus_packages(
    graph: &Graph,
    config: &BuildConfig,
    format: RepositoryFormat,
    names: &BTreeSet<&str>,
) -> Result<BTreeMap<String, Package>> {
    let packages = graph
        .packages
        .iter()
        .filter(|source| names.contains(source.name.as_str()))
        .map(|source| {
            let (_, file, info) = source.recipe(config, format)?;
            Ok((source.name.clone(), Package::corpus(file, info)))
        })
        .collect::<Result<BTreeMap<_, _>>>()?;
    ensure!(
        packages.len() == names.len(),
        "{}: source graph omitted a selected package",
        graph.distro
    );
    Ok(packages)
}

#[tokio::test]
#[ignore = "real corpus and PostgreSQL; run by solver-corpus or scheduler-full-graph"]
async fn real_graph() -> Result<()> {
    let corpus = Corpus::current();
    let mut report = Vec::new();
    for &distro in DISTROS {
        let graph = corpus.read_graph(distro)?;
        let golden = corpus.read_golden(distro)?;
        let mut components = golden
            .sccs
            .iter()
            .filter(|members| {
                members.len() > 1
                    && members.iter().all(|name| {
                        !name.contains(':')
                            && matches!(golden.packages.get(name), Some(PackageResult::Deps { .. }))
                    })
            })
            .collect::<Vec<_>>();
        components
            .sort_unstable_by(|left, right| right.len().cmp(&left.len()).then(left.cmp(right)));
        ensure!(
            !components.is_empty(),
            "{distro}: no fully resolved source SCC"
        );
        ensure!(
            !golden.cycles.is_empty(),
            "{distro}: SCC without a recorded cycle"
        );
        components.truncate(if corpus.full { 3 } else { 1 });
        let (text, config, format) = corpus.config(&graph)?;
        let sources = components
            .iter()
            .flat_map(|members| members.iter().map(String::as_str))
            .collect::<BTreeSet<_>>();
        let required = closure(&golden, sources.iter().copied());
        let packages = corpus_packages(&graph, &config, format, &sources)?;
        let (foundation, expanded) =
            Foundation::load(&corpus, &graph, text, format, packages, &required).await?;
        for members in components {
            let worker = build_inputs(&expanded, members.iter().map(String::as_str))?;
            report.push(
                convergence(&foundation, &config, &graph, &golden, members, worker)
                    .await
                    .with_context(|| format!("{distro}: convergence of {members:?}"))?,
            );
            corpus.report("scheduler-db.json", &report)?;
        }
    }
    if corpus.full {
        report.push(large_check(&corpus).await?);
        corpus.report("scheduler-db.json", &report)?;
    }
    Ok(())
}

async fn convergence(
    foundation: &Foundation,
    config: &BuildConfig,
    graph: &Graph,
    golden: &Golden,
    members: &[String],
    worker: BTreeSet<&str>,
) -> Result<serde_json::Value> {
    let start = Instant::now();
    let mut required = closure(golden, members.iter().map(String::as_str));
    let names: BTreeSet<_> = members
        .iter()
        .map(|name| name.parse())
        .collect::<Result<_, _>>()?;
    // Prefer the first member in the oracle order that produces a dependency
    // of another member. Seed those unchanged outputs locally as well as in
    // the foundation, so some members wait for a real local producer.
    let producer = golden
        .order
        .iter()
        .find(|name| {
            members.contains(name)
                && members.iter().any(|member| {
                    member != *name
                        && dependencies(golden, member).iter().any(|dep| {
                            foundation.binary(dep).source.as_deref() == Some(name.as_str())
                        })
                })
        })
        .context("no SCC member owns another member's binary input")?;
    let seeds = required
        .iter()
        .map(|name| foundation.binary(name))
        .filter(|binary| binary.source.as_ref() == Some(producer))
        .cloned()
        .collect::<Vec<_>>();
    let local: BTreeSet<&str> = seeds.iter().map(|binary| binary.name.as_str()).collect();
    let expected_first: BTreeSet<MultibuildName> = members
        .iter()
        .filter(|name| {
            *name == producer
                || dependencies(golden, name)
                    .iter()
                    .all(|dep| !local.contains(dep.as_str()))
        })
        .map(|name| name.parse())
        .collect::<Result<_, _>>()?;
    ensure!(
        !expected_first.is_empty() && expected_first.len() < members.len(),
        "fixture needs ready and blocked members"
    );
    let packages = corpus_packages(
        graph,
        config,
        foundation.format,
        &members.iter().map(String::as_str).collect(),
    )?;
    required.extend(worker);
    let mut fixture =
        Fixture::start_corpus(foundation.projects(&required, packages, seeds)).await?;
    let waves = if foundation.format == RepositoryFormat::Rpm {
        bounded(&mut fixture, &names, &expected_first).await?
    } else {
        // Private bounded candidate publication is RPM-only. The Debian
        // graph still goes through the PostgreSQL scheduler and import loop.
        legacy(&mut fixture, &names, &expected_first).await?
    };
    println!(
        "{}: SCC {} members; {} waves; check/import {:?}",
        graph.distro,
        members.len(),
        waves,
        start.elapsed()
    );
    fixture.close().await;
    Ok(json!({
        "distro": graph.distro,
        "members": members,
        "waves": waves,
        "elapsed_ms": start.elapsed().as_millis(),
    }))
}

async fn scheduled(fixture: &Fixture) -> Result<BTreeSet<MultibuildName>> {
    let mut conn = fixture.pool().acquire().await?;
    Ok(list_target_jobs(&mut conn, &fixture.target(LOCAL).target)
        .await?
        .into_iter()
        .filter(|job| job.state == BuildJobState::Scheduled)
        .map(|job| job.package_name)
        .collect())
}

fn first_dispatch(
    checked: &ubs_scheduler::checker::Checked,
    members: &BTreeSet<MultibuildName>,
    expected: &BTreeSet<MultibuildName>,
    jobs: &BTreeSet<MultibuildName>,
) {
    assert_eq!(
        jobs, expected,
        "first dispatch must use only available inputs: {:?}",
        checked.state.packstatus.packages
    );
    for name in members.difference(expected) {
        assert_eq!(
            checked.state.packstatus.packages[name].code,
            PackageCode::Blocked,
            "{name}"
        );
    }
}

async fn legacy(
    fixture: &mut Fixture,
    members: &BTreeSet<MultibuildName>,
    first: &BTreeSet<MultibuildName>,
) -> Result<i16> {
    let mut built = BTreeSet::new();
    for wave in 1..=i16::from(MAX_WAVES) {
        let checked = fixture.check(LOCAL).await?;
        let jobs = scheduled(fixture).await?;
        if wave == 1 {
            first_dispatch(&checked, members, first, &jobs);
        }
        if jobs.is_empty() {
            break;
        }
        for name in jobs {
            let lease = fixture.claim(LOCAL, name.as_str()).await?;
            fixture.import(lease, BuildOutcome::Unchanged).await?;
            built.insert(name);
        }
        if &built == members {
            let checked = fixture.check(LOCAL).await?;
            assert_stable(fixture, members, &checked).await?;
            return Ok(wave);
        }
    }
    anyhow::bail!("legacy graph did not converge: completed {built:?}")
}

fn artifact(kind: &str) -> ArtifactRef {
    let sha256 = "ab".repeat(32);
    ArtifactRef {
        key: format!("scc/{kind}/{sha256}"),
        sha256,
        size_bytes: 2,
    }
}

async fn active(fixture: &Fixture) -> Result<Run> {
    let mut conn = fixture.pool().acquire().await?;
    let target = &fixture.target(LOCAL).target;
    let runs = ledger::active_runs(&mut conn, target).await?;
    let [run]: [Run; 1] = runs.try_into().map_err(|runs: Vec<Run>| {
        anyhow::anyhow!(
            "expected a single active real SCC, found {}; package status: {:?}",
            runs.len(),
            fixture
                .states
                .get(&target.repository_id)
                .map(|state| &state.packstatus.packages)
        )
    })?;
    Ok(run)
}

async fn bounded(
    fixture: &mut Fixture,
    members: &BTreeSet<MultibuildName>,
    first: &BTreeSet<MultibuildName>,
) -> Result<i16> {
    let target = fixture.target(LOCAL).target.clone();
    let mut tx = fixture.pool().begin().await?;
    write_policy(
        &mut tx,
        fixture.target(LOCAL).project_id,
        PolicyRevision(0),
        PolicyOptions {
            mode: Some(PolicyMode::Bounded),
            max_waves: Some(WaveLimit::try_from(MAX_WAVES)?),
            on_limit: Some(OnLimit::Held),
            ..PolicyOptions::default()
        },
        &"scheduler-test".parse()?,
    )
    .await?;
    tx.commit().await?;
    Mock::given(method("GET"))
        .and(path(routes::SCC_READINESS_PATH))
        .respond_with(
            ResponseTemplate::new(204)
                .insert_header(SCC_SCHEDULER_VERSION_HEADER, SCC_SCHEDULER_VERSION),
        )
        .mount(&fixture.server)
        .await;
    Mock::given(method("POST"))
        .and(path(routes::SCC_RELEASE_PREPARE_PATH))
        .respond_with(ResponseTemplate::new(204))
        .mount(&fixture.server)
        .await;

    let initial = check_candidate(fixture, None, &BTreeMap::new(), None, 0).await?;
    assert_eq!(
        initial.created, 0,
        "a Bounded SCC must acquire a run before dispatch"
    );
    let initial = active(fixture).await?;
    let candidate = {
        let mut conn = fixture.pool().acquire().await?;
        views::create_view(
            &mut conn,
            &target,
            ViewKind::Candidate,
            None,
            &artifact("views/candidate"),
        )
        .await?
    };

    let mut last = BTreeMap::new();
    let mut did_dispatch = false;
    for _ in 0..=(usize::from(MAX_WAVES) * (members.len() + 1)) {
        let run = active(fixture).await?;
        ensure!(
            run.wave <= i16::from(MAX_WAVES),
            "wave {} exceeds policy",
            run.wave
        );
        let promoted = Arc::new(AtomicBool::new(false));
        let promotion = {
            let promoted = Arc::clone(&promoted);
            let guard = json!({"run": {
                "id": run.version.id, "generation": run.version.generation, "revision": run.version.revision
            }, "stable": null});
            let matcher = move |request: &Request| {
                serde_json::from_slice::<serde_json::Value>(&request.body)
                    .is_ok_and(|body| body["operation"]["guard"] == guard)
            };
            Mock::given(method("POST"))
                .and(path(routes::SCC_PROMOTE_PATH))
                .and(matcher)
                .respond_with(move |_: &Request| {
                    promoted.store(true, Ordering::Relaxed);
                    ResponseTemplate::new(200).set_body_json(candidate)
                })
                .mount_as_scoped(&fixture.server)
                .await
        };
        let checked = check_candidate(fixture, Some(&run), &last, None, members.len())
            .await
            .with_context(|| {
                format!(
                    "check candidate wave {} after importing {} of {} members",
                    run.wave,
                    last.len(),
                    members.len()
                )
            })?;
        drop(promotion);
        let jobs = scheduled(fixture).await?;
        if promoted.load(Ordering::Relaxed) {
            assert_eq!(last.keys().cloned().collect::<BTreeSet<_>>(), *members);
            assert!(jobs.is_empty(), "promotion cannot dispatch more jobs");
            let mut tx = fixture.pool().begin().await?;
            lock_repository_writer(&mut tx, &target).await?;
            for (name, success) in &last {
                let SnapshotMeta::Inline(text) = &success.contents else {
                    unreachable!("fixture uses exact inline completed job metadata");
                };
                PgBuildMeta
                    .put(
                        &mut tx,
                        &target,
                        name,
                        &BuildMeta {
                            srcmd5: success.srcmd5.clone(),
                            meta_md5: success.meta_md5.clone(),
                            contents: BuildMetaContents::Inline(text.clone()),
                            job_id: success.job_id,
                            job_attempt: success.job_attempt,
                            consecutive_failures: 0,
                            is_fake: false,
                        },
                    )
                    .await?;
            }
            ledger::promote(
                &mut tx,
                &fixture.epoch,
                &target,
                Guard {
                    run: run.version,
                    stable: None,
                },
                candidate,
                &[],
                None,
            )
            .await?;
            let terminal = ledger::read_run(&mut tx, &target, initial.version.id)
                .await?
                .context("missing completed SCC run")?;
            assert_eq!(terminal.state, RunState::Stable);
            let spent = ledger::spent_slots(&mut tx, &target, initial.version.generation).await?;
            assert!(spent.iter().all(|slot| slot.wave <= i16::from(MAX_WAVES)
                && slot.outcome.as_deref() == Some("succeeded")));
            tx.commit().await?;
            let checked =
                check_candidate(fixture, None, &BTreeMap::new(), Some(candidate), 0).await?;
            assert_stable(fixture, members, &checked).await?;
            return Ok(terminal.wave);
        }
        if !did_dispatch {
            first_dispatch(&checked, members, first, &jobs);
            did_dispatch = true;
        }
        for name in jobs {
            let run = active(fixture).await?;
            let success = finish_candidate(fixture, &run, &name, candidate).await?;
            last.insert(name, success);
        }
        ensure!(
            active(fixture).await?.version != run.version,
            "bounded SCC made no progress"
        );
    }
    anyhow::bail!("bounded SCC did not converge")
}

async fn check_candidate(
    fixture: &mut Fixture,
    run: Option<&Run>,
    last: &BTreeMap<MultibuildName, SnapshotSuccess>,
    stable_view: Option<ViewRevision>,
    capacity: usize,
) -> Result<ubs_scheduler::checker::Checked> {
    let target = fixture.target(LOCAL);
    let shard = ShardId(target.repo_shard_id);
    let prpa = format!("{LOCAL}/{REPO}/{ARCH}");
    let epoch = json!({"arch": fixture.epoch.arch, "epoch": fixture.epoch.epoch});
    let snapshot = |candidate, last| Snapshot {
        shard,
        stable: stable_view,
        candidate,
        changed: BTreeSet::new(),
        packages: BTreeMap::new(),
        last,
    };
    let stable = Mock::given(method("POST"))
        .and(path(routes::SCC_SNAPSHOT_PATH))
        .and(body_json(
            json!({"prpa": prpa, "epoch": epoch, "operation": null}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(snapshot(None, BTreeMap::new())))
        .mount_as_scoped(&fixture.server)
        .await;
    let private = if let Some(run) = run {
        let version = run.version;
        let mut response = serde_json::to_value(snapshot(run.candidate_view, BTreeMap::new()))?;
        response["last"] = serde_json::to_value(last)?;
        Some(Mock::given(method("POST")).and(path(routes::SCC_SNAPSHOT_PATH))
            .and(body_json(json!({"prpa": prpa, "epoch": epoch, "operation": {
                "id": version.id, "generation": version.generation, "revision": version.revision
            }})))
            .respond_with(ResponseTemplate::new(200).set_body_json(response))
            .mount_as_scoped(&fixture.server).await)
    } else {
        None
    };
    let mut pins = Vec::with_capacity(capacity);
    let mut responses = VecDeque::with_capacity(capacity);
    let reference = artifact("inputs");
    for _ in 0..capacity {
        let pin = roots::begin_prepare(fixture.pool(), &reference).await?;
        pins.push(pin);
        let mut response = serde_json::to_string(&PrepareResponse {
            reference: reference.clone(),
            pin_id: pin.0,
        })?;
        response.push('\n');
        responses.push_back(response);
    }
    let responses = Mutex::new(responses);
    let prepare = Mock::given(method("POST"))
        .and(path(routes::SCC_PREPARE_PATH))
        .respond_with(move |_: &Request| {
            responses
                .lock()
                .expect("prepare response queue")
                .pop_front()
                .map_or_else(
                    || ResponseTemplate::new(500),
                    |body| ResponseTemplate::new(200).set_body_string(body),
                )
        })
        .mount_as_scoped(&fixture.server)
        .await;
    let checked = fixture.check(LOCAL).await?;
    drop((stable, private, prepare));
    if !pins.is_empty() {
        let mut tx = fixture.pool().begin().await?;
        for pin in pins {
            roots::release_prepare(&mut tx, pin).await?;
        }
        tx.commit().await?;
    }
    assert!(checked.stale.is_empty());
    Ok(checked)
}

async fn finish_candidate(
    fixture: &Fixture,
    run: &Run,
    member: &MultibuildName,
    candidate: ViewRevision,
) -> Result<SnapshotSuccess> {
    let lease = fixture.claim(LOCAL, member.as_str()).await?;
    let target = fixture.target(LOCAL);
    let key = ImportKey {
        job: lease.job,
        target: target.target.clone(),
        shard: target.repo_shard_id,
    };
    let mut tx = fixture.pool().begin().await?;
    let inputs = ledger::inputs_for_lease(&mut tx, &key.target, lease)
        .await?
        .context("bounded job lost its input pin")?;
    assert_eq!(inputs.actual, artifact("inputs"));
    if let Some((revision, pin)) = inputs.input_view {
        assert_eq!(Some(revision), run.candidate_view);
        assert!(views::release_pin(&mut tx, pin).await?);
    }
    let (source, text): (String, String) =
        sqlx::query_as("SELECT coalesce(verifymd5, srcmd5), meta FROM build_jobs WHERE id = $1")
            .bind(lease.job.id.get())
            .fetch_one(&mut *tx)
            .await?;
    PgBuildJobs
        .commit_result(&mut tx, lease, &BuildOutcome::Unchanged, &[])
        .await?;
    let result = PrivateImport::Result {
        expected: Guard {
            run: run.version,
            stable: None,
        },
        candidate: run.candidate_view.is_none().then_some(candidate),
        files: &[],
    };
    assert!(matches!(
        PgBuildJobs
            .settle_private_import(&mut tx, &key, lease, result)
            .await?,
        CompletionStatus::Accepted(_)
    ));
    tx.commit().await?;
    Ok(SnapshotSuccess {
        srcmd5: source.parse()?,
        meta_md5: meta_md5(&text),
        job_id: lease.job.id,
        job_attempt: lease.job.attempt,
        is_fake: false,
        contents: SnapshotMeta::Inline(text),
    })
}

async fn assert_stable(
    fixture: &Fixture,
    members: &BTreeSet<MultibuildName>,
    checked: &ubs_scheduler::checker::Checked,
) -> Result<()> {
    assert_eq!(
        checked.created, 0,
        "a converged graph cannot enqueue another build"
    );
    assert!(scheduled(fixture).await?.is_empty());
    for member in members {
        assert_eq!(
            checked.state.packstatus.packages[member].code,
            PackageCode::Succeeded,
            "{member}"
        );
    }
    Ok(())
}

async fn large_check(corpus: &Corpus) -> Result<serde_json::Value> {
    let mut largest: Option<Graph> = None;
    for distro in corpus.distros() {
        let graph = corpus.read_graph(distro)?;
        if largest
            .as_ref()
            .is_none_or(|largest| largest.packages.len() < graph.packages.len())
        {
            largest = Some(graph);
        }
    }
    let graph = largest.context("missing full graph")?;
    let golden = corpus.read_golden(&graph.distro)?;
    let (text, config, format) = corpus.config(&graph)?;
    let sources = graph
        .packages
        .iter()
        .filter(|source| {
            !source.name.contains(':')
                && matches!(
                    golden.packages.get(&source.name),
                    Some(PackageResult::Deps { .. })
                )
        })
        .take(LARGE)
        .map(|source| source.name.as_str())
        .collect::<BTreeSet<_>>();
    ensure!(
        sources.len() == LARGE,
        "{}: fewer than {LARGE} resolved source packages",
        graph.distro
    );
    let packages = corpus_packages(&graph, &config, format, &sources)?;
    let mut required = closure(&golden, sources.iter().copied());
    let (foundation, expanded) =
        Foundation::load(corpus, &graph, text, format, packages, &required).await?;
    required.extend(build_inputs(&expanded, sources.iter().copied())?);
    let packages = corpus_packages(&graph, &config, format, &sources)?;
    let mut fixture =
        Fixture::start_corpus(foundation.projects(&required, packages, Vec::new())).await?;
    let start = Instant::now();
    let checked = fixture.check(LOCAL).await?;
    let elapsed = start.elapsed();
    assert_eq!(checked.state.packstatus.packages.len(), LARGE);
    assert!(
        checked.created > 0,
        "{}: check queued no jobs",
        graph.distro
    );
    assert_eq!(checked.created, scheduled(&fixture).await?.len());
    println!(
        "{}: {LARGE} packages; {} queued; check {elapsed:?}",
        graph.distro, checked.created
    );
    fixture.close().await;
    Ok(json!({
        "distro": graph.distro, "packages": LARGE, "queued": checked.created, "elapsed_ms": elapsed.as_millis(),
    }))
}
