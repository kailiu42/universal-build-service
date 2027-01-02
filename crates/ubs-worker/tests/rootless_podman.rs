// SPDX-License-Identifier: Apache-2.0
//! Submit locked distribution RPM builds to the production rootless Podman daemon.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

#[allow(
    dead_code,
    reason = "only RPM input preparation and log helpers are used"
)]
#[path = "../../ubs-builder/tests/fixtures/leap_patch/support.rs"]
mod fixture;

#[allow(
    dead_code,
    reason = "this target uses only the RPM parts of the shared TLS harness"
)]
mod support {
    include!("support/mod.rs");

    #[path = "leap_rpm.rs"]
    mod leap_rpm;
    #[path = "openeuler_rpm.rs"]
    mod openeuler_rpm;
    #[path = "rpm.rs"]
    mod rpm;
    #[path = "worker.rs"]
    mod worker;

    use std::{env, fs, path::Component};

    use anyhow::{Context as _, Result, ensure};
    use ubs_model::types::{ExecutionProvider, IsolationPolicy};
    use ubs_proto::worker::v1::{
        ExecutionClass, JobOutcome, ResourceGrant, ResourceVector,
        session_response::Message as ToWorker,
    };

    use rpm::replay_srpm;
    use storage::ReplayInputs;
    use worker::{MIB, ProviderSettings, Settings, Worker};

    use crate::fixture::{has_log_line, log_tail};

    const JOB: u64 = 41;
    const LEASE: u64 = 11;
    const PACKAGE: &str = "podman-smoke";
    const SPEC: &str = "podman-smoke.spec";
    const MARKER: &str = "ubs-podman-smoke-ok";
    const PREP_MARKER: &str = "ubs-podman-smoke-prep-ok";
    const LEAP_ARTIFACTS: &[&str] = &["podman-smoke-1-1.noarch.rpm", "podman-smoke-1-1.src.rpm"];
    const SOURCES: &[(&str, &[u8])] = &[
        (SPEC, include_bytes!("fixtures/podman-smoke.spec")),
        (
            "podman-smoke-helper",
            b"#!/bin/sh\necho ubs-podman-smoke-prep-ok\n",
        ),
    ];
    const MEMORY_MIB: u64 = 3072;
    const DISK_MIB: u64 = 4096;

    pub(super) async fn run_leap() -> Result<()> {
        let image = podman_image()?;
        let (binaries, dependencies) = leap_rpm::locked_rpms(None)?;
        let buildinfo = leap_rpm::buildinfo(
            PACKAGE,
            SPEC,
            &source_revision(SOURCES),
            &dependencies,
            false,
        );
        run(
            &image,
            ReplayInputs::from_static(SOURCES, binaries),
            buildinfo,
            LEAP_ARTIFACTS,
            |log| {
                for marker in [MARKER, PREP_MARKER] {
                    assert!(
                        has_log_line(log, marker),
                        "missing RPM build marker {marker}:\n{}",
                        log_tail(log)
                    );
                }
            },
        )
        .await
    }

    pub(super) async fn run_leap_patch() -> Result<()> {
        let image = podman_image()?;
        let (source, digest, version_release) = leap_rpm::patch_srpm()?;
        let (binaries, dependencies) = leap_rpm::locked_rpms(None)?;
        let (inputs, revision) = replay_srpm(&source, digest, binaries)?;
        let buildinfo = leap_rpm::buildinfo("patch", "patch.spec", &revision, &dependencies, false);
        let binary = format!("patch-{version_release}.{}.rpm", crate::fixture::ARCH);
        let srpm = format!("patch-{version_release}.src.rpm");
        run(&image, inputs, buildinfo, &[&binary, &srpm], |log| {
            assert!(
                has_log_line(log, "# TOTAL: 45") && has_log_line(log, "# FAIL:  0"),
                "the pinned GNU patch test suite did not run successfully:\n{}",
                log_tail(log)
            );
        })
        .await
    }

    pub(super) async fn run_openeuler() -> Result<()> {
        // The upstream spec uses Release: 7; the distribution repository adds
        // .oe2403sp5 to its packages, but this build preserves the spec release.
        const ARTIFACTS: &[&str] = &[
            "minizip-1.2.13-7.x86_64.rpm",
            "minizip-devel-1.2.13-7.x86_64.rpm",
            "zlib-1.2.13-7.src.rpm",
            "zlib-1.2.13-7.x86_64.rpm",
            "zlib-devel-1.2.13-7.x86_64.rpm",
            "zlib-help-1.2.13-7.noarch.rpm",
        ];
        let image = podman_image()?;
        let (inputs, buildinfo) = openeuler_rpm::build_inputs()?;
        run(&image, inputs, buildinfo, ARTIFACTS, |log| {
            let log = String::from_utf8_lossy(log);
            assert!(
                log.contains("Executing(%check)") && !log.contains("Failed build dependencies"),
                "zlib must pass its original BuildRequires check and %check:\n{}",
                log_tail(log.as_bytes())
            );
        })
        .await
    }

    fn podman_image() -> Result<String> {
        let image = env::var("UBS_PODMAN_SMOKE_IMAGE").context("set UBS_PODMAN_SMOKE_IMAGE")?;
        ensure!(
            !image.is_empty(),
            "UBS_PODMAN_SMOKE_IMAGE must not be empty"
        );
        ensure!(
            !rustix::process::geteuid().is_root(),
            "run the smoke test as a non-root user"
        );
        let cgroup = fs::read_to_string("/proc/self/cgroup").context("read /proc/self/cgroup")?;
        ensure!(
            cgroup.lines().any(|line| {
                line.strip_prefix("0::/")
                    .and_then(|path| path.strip_suffix("/supervisor"))
                    .is_some_and(|parent| {
                        !parent.is_empty()
                            && Path::new(parent)
                                .components()
                                .all(|part| matches!(part, Component::Normal(_)))
                    })
            }),
            "run in a cgroup v2 supervisor subgroup with Delegate=yes: {cgroup:?}"
        );

        Ok(image)
    }

    async fn run(
        image: &str,
        inputs: ReplayInputs,
        buildinfo: String,
        artifacts: &[&str],
        check_log: impl FnOnce(&[u8]),
    ) -> Result<()> {
        let mut worker = Worker::start(
            inputs,
            ProjectServices::default(),
            &Settings {
                provider: ProviderSettings::Podman {
                    image,
                    memory_mib: MEMORY_MIB,
                    disk_mib: DISK_MIB,
                },
                cache_mib: 512,
            },
        )
        .await?;
        worker.diagnose_job_on_failure(JOB);
        worker.storage.require_lease(LEASE);
        worker.storage.require_input_capability(JOB, LEASE);
        let mut session = worker.connect().await?;
        let selection = session.select_rpm(IsolationPolicy::Any, false)?;
        ensure!(
            selection.provider == ExecutionProvider::Podman
                && session.hello.execution_class() == ExecutionClass::Container,
            "worker did not announce a Podman RPM offer: {:?}",
            session.hello
        );
        session.welcome().await;
        assert_eq!(session.ready().await.free_slots, 1);

        let mut job = assignment(JOB, LEASE, 1320, buildinfo);
        job.selection = Some(selection.to_wire());
        job.grant = Some(ResourceGrant {
            charged: Some(ResourceVector {
                cpu_millis: 1000,
                memory_bytes: MEMORY_MIB * MIB,
                disk_bytes: DISK_MIB * MIB,
            }),
            jobs: 1,
            cpu_limit_millis: 1000,
        });
        session.send(ToWorker::AssignJob(job)).await;
        assert_eq!(session.started(JOB).await.attempt, 1);
        let finished = session
            .finished_within(JOB, Duration::from_secs(1260))
            .await;
        ensure!(
            finished.attempt == 1
                && finished.outcome() == JobOutcome::Succeeded
                && finished.committed,
            "Podman build did not succeed and commit: {finished:?}"
        );
        let active_lease = (JOB, 1, session.access_generation, LEASE);
        assert_eq!(worker.gateway.resolve_requests(), [active_lease]);
        worker.check_package_publication(active_lease, artifacts, |commit, expected| {
            for &name in expected.iter().filter(|&&name| name != "logfile") {
                let (bytes, _) = replay::verified_upload(&worker.storage, commit, name);
                assert!(!bytes.is_empty(), "empty result {name}");
                if name.ends_with(".rpm") {
                    assert!(bytes.starts_with(b"\xed\xab\xee\xdb"), "not an RPM: {name}");
                }
            }
            let (log, _) = replay::verified_upload(&worker.storage, commit, "logfile");
            assert!(!log.is_empty(), "empty result logfile");
            check_log(&log);
        });
        worker.stop(session).await
    }
}

#[tokio::test]
#[ignore = "requires rootless Podman under a systemd delegated supervisor cgroup"]
async fn rootless_podman_rpm_smoke() -> anyhow::Result<()> {
    support::run_leap().await
}

#[tokio::test]
#[ignore = "requires the locked Leap patch fixture and rootless Podman in a delegated supervisor cgroup"]
async fn rootless_podman_leap_patch_rpm_smoke() -> anyhow::Result<()> {
    support::run_leap_patch().await
}

#[tokio::test]
#[ignore = "requires the locked openEuler zlib fixture and rootless Podman in a delegated supervisor cgroup"]
async fn rootless_podman_openeuler_rpm_smoke() -> anyhow::Result<()> {
    support::run_openeuler().await
}
