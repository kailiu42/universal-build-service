// SPDX-License-Identifier: Apache-2.0

#![cfg(target_os = "linux")]

use std::{
    fs::{self, File, OpenOptions},
    io::{Write, pipe},
    os::{fd::OwnedFd, unix::fs::FileExt as _},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use md5::Md5;
use proptest::{
    prelude::*,
    test_runner::{Config, RngSeed},
};
use prost::{
    Message,
    encoding::{WireType, encode_key, encode_varint, encoded_len_varint, key_len},
};
use rustix::{
    fs::{Mode, OFlags, open},
    io::ioctl_fionread,
};
use sha2::{Digest, Sha256};
use tempfile::{NamedTempFile, TempDir, TempPath};
use ubs_builder::{
    container::{ContainerConnection, ContainerLaunch, execute_container},
    core::{Budget, TrustedProfile, ValidationError},
    driver::{Cancellation, ReapError, RunRequest, RunResult, read_frame, write_frame},
};
use ubs_proto::builder::{
    CodecError, MAX_FRAME_BYTES, PROTOCOL_MAJOR, PROTOCOL_MINOR,
    v1::{self, Outcome, Phase, RecipeFormat, StopReason, envelope::Body, window_ack::Stream},
};

const RUN: &str = "run-container-service";
const PROFILE: &str = "test-container";
const BOOTSTRAP: &str = "test-bootstrap";
const BOOTSTRAP_HASH: [u8; 32] = [7; 32];
const OBJECT: &[u8] = b"fixture source object";
const ARTIFACT: &[u8] = b"fixture package";
const LOG: &[u8] = b"building fixture\n";
const LOG_LIMIT: u64 = 4096;

struct Fixture {
    spec: v1::BuildSpec,
    profile: TrustedProfile,
    object_path: TempPath,
    objects: File,
    staging: TempDir,
    cancellation: Arc<Cancellation>,
}

impl Fixture {
    fn new(format: RecipeFormat, recipe: &str) -> Result<Self> {
        let profile = TrustedProfile {
            id: PROFILE.into(),
            bootstrap_id: BOOTSTRAP.into(),
            bootstrap_sha256: BOOTSTRAP_HASH,
            isolation: v1::IsolationClass::Container,
            architecture: "x86_64".into(),
        };
        let mut object_path = NamedTempFile::new()?;
        object_path.write_all(OBJECT)?;
        let object_path = object_path.into_temp_path();
        let objects = File::open(&object_path)?;
        Ok(Self {
            spec: v1::BuildSpec {
                run_id: RUN.into(),
                identity: Some(v1::build_spec::Identity::Server(v1::ServerIdentity {
                    job_id: 7,
                    attempt: 1,
                    lease_generation: 3,
                    lane: v1::BuildLane::Primary.into(),
                })),
                target: Some(v1::BuildTarget {
                    project: "Test".into(),
                    repository: "native".into(),
                    package: "demo".into(),
                    flavor: None,
                }),
                build_arch: profile.architecture.clone(),
                target_arch: profile.architecture.clone(),
                format: format.into(),
                recipe: recipe.into(),
                inputs: Some(v1::BuildInputs {
                    source_origin: Some(v1::InputOrigin {
                        kind: v1::InputOriginKind::InternalObs.into(),
                        ..Default::default()
                    }),
                    sources: Some(v1::SourceList {
                        entries: vec![v1::Source {
                            object_id: 1,
                            name: recipe.into(),
                            ..Default::default()
                        }],
                    }),
                    install: Some(v1::InstallPlan {
                        order_basis: v1::InstallOrderBasis::PackageMetadata.into(),
                        bootstrap_profile: Some(v1::BootstrapProfile {
                            profile_id: BOOTSTRAP.into(),
                            sha256: BOOTSTRAP_HASH.to_vec(),
                        }),
                        ..Default::default()
                    }),
                    objects: vec![v1::Blob {
                        id: 1,
                        disk_offset: 0,
                        size_bytes: OBJECT.len() as u64,
                        sha256: Sha256::digest(OBJECT).to_vec(),
                    }],
                    ..Default::default()
                }),
                profile: Some(v1::ExecutionProfile {
                    profile_id: PROFILE.into(),
                    isolation: v1::IsolationClass::Container.into(),
                }),
                limits: Some(v1::BuildLimits {
                    budget: Some(v1::build_limits::Budget::StaticBudget(v1::StaticBudget {
                        cpu_limit_millis: 1500,
                        memory_bytes: 1 << 30,
                        disk_bytes: 2 << 30,
                        jobs: 3,
                    })),
                    handshake_timeout_ms: 2_000,
                    heartbeat_timeout_ms: 2_000,
                    wall_timeout_ms: 5_000,
                    log_idle_timeout_ms: 2_000,
                    max_log_bytes: LOG_LIMIT,
                    max_output_bytes: 8192,
                    max_output_files: 10,
                }),
                options: Some(v1::BuildOptions {
                    tools: Some(v1::BuildToolConfig {
                        max_jobs: Some(2),
                        debian: None,
                    }),
                    ..Default::default()
                }),
                required_features: vec!["input-v1".into()],
                ..Default::default()
            },
            profile,
            object_path,
            objects,
            staging: tempfile::tempdir()?,
            cancellation: Arc::default(),
        })
    }

    fn rpm() -> Result<Self> {
        Self::new(RecipeFormat::Rpm, "demo.spec")
    }

    fn request(&self) -> RunRequest<'_> {
        RunRequest {
            run_id: RUN,
            start: start(self.spec.encode_to_vec()),
            objects: &self.objects,
            profile: &self.profile,
            staging: self.staging.path(),
            cancellation: &self.cancellation,
        }
    }

    fn assert_no_staging(&self) -> Result<()> {
        assert!(self.staging.path().read_dir()?.next().is_none());
        Ok(())
    }
}

fn start(spec: Vec<u8>) -> v1::Start {
    v1::Start {
        spec_sha256: Sha256::digest(&spec).to_vec(),
        spec,
    }
}

fn envelope(seq: u64, body: Body) -> v1::Envelope {
    v1::Envelope {
        major: PROTOCOL_MAJOR,
        minor: PROTOCOL_MINOR,
        run_id: RUN.into(),
        seq,
        body: Some(body),
    }
}

fn accepted(start: &v1::Start) -> Body {
    Body::Accepted(v1::Accepted {
        spec_sha256: start.spec_sha256.clone(),
    })
}

fn file_pipe() -> Result<(File, File)> {
    let (reader, writer) = pipe()?;
    Ok((OwnedFd::from(reader).into(), OwnedFd::from(writer).into()))
}

struct Runner {
    input: File,
    output: File,
    scratch: Vec<u8>,
    sequence: u64,
}

impl Runner {
    fn connect(
        reap: impl FnOnce(bool) -> Result<()> + 'static,
    ) -> Result<(ContainerConnection, Self)> {
        let (input, host_write) = file_pipe()?;
        let (host_read, output) = file_pipe()?;
        Ok((
            ContainerConnection::new(host_write, host_read, reap),
            Self {
                input,
                output,
                scratch: Vec::new(),
                sequence: 0,
            },
        ))
    }

    fn expect(&mut self, seq: u64, body: Body) -> Result<()> {
        assert_eq!(read_frame(&mut self.input)?, envelope(seq, body));
        Ok(())
    }

    fn control(&mut self, body: Body) -> Result<()> {
        self.sequence += 1;
        write_frame(
            &mut self.output,
            &mut self.scratch,
            &envelope(self.sequence, body),
        )
    }

    fn begin(&mut self, phase: Phase) -> Result<()> {
        self.control(Body::PhaseStarted(v1::PhaseStarted {
            phase: phase.into(),
        }))
    }

    fn end(&mut self, phase: Phase) -> Result<()> {
        self.control(Body::PhaseEnded(v1::PhaseEnded {
            phase: phase.into(),
            tool_status: None,
        }))
    }

    fn collect(&mut self, artifact: &str, role: v1::FileRole) -> Result<v1::Manifest> {
        for phase in [
            Phase::Prepare,
            Phase::Bootstrap,
            Phase::Install,
            Phase::Build,
            Phase::Check,
        ] {
            self.begin(phase)?;
            self.end(phase)?;
        }
        self.begin(Phase::Collect)?;
        let manifest = v1::Manifest {
            files: vec![v1::FileEntry {
                id: 1,
                relative_name: artifact.into(),
                size_bytes: ARTIFACT.len() as u64,
                sha256: Sha256::digest(ARTIFACT).to_vec(),
                md5: Md5::digest(ARTIFACT).to_vec(),
                role: role.into(),
            }],
        };
        self.control(Body::Manifest(manifest.clone()))?;
        Ok(manifest)
    }

    fn file(&mut self, data: &[u8]) -> Result<()> {
        write_frame(
            &mut self.output,
            &mut self.scratch,
            &envelope(
                1,
                Body::File(v1::File {
                    id: 1,
                    offset: 0,
                    data: data.to_vec(),
                }),
            ),
        )
    }

    fn success(&mut self, manifest: v1::Manifest) -> Result<()> {
        self.end(Phase::Collect)?;
        self.begin(Phase::Finish)?;
        self.end(Phase::Finish)?;
        self.control(finished(Outcome::Success, Some(manifest)))
    }
}

fn finished(outcome: Outcome, manifest: Option<v1::Manifest>) -> Body {
    Body::Finished(v1::Finished {
        report: Some(v1::BuildReport {
            outcome: outcome.into(),
            manifest,
            ..Default::default()
        }),
    })
}

fn window(stream: Stream, window_bytes: u64) -> Body {
    Body::WindowAck(v1::WindowAck {
        next_offset: 0,
        window_bytes,
        stream: Some(stream),
    })
}

fn log_window() -> Body {
    window(Stream::Log(v1::window_ack::LogStream {}), LOG_LIMIT)
}

fn cancel(reason: StopReason) -> Body {
    Body::Cancel(v1::Cancel {
        reason: reason.into(),
    })
}

#[derive(Default)]
struct Cleanup(Arc<AtomicUsize>);

impl Cleanup {
    fn record(
        &self,
        action: impl FnOnce(bool) -> Result<()> + 'static,
    ) -> impl FnOnce(bool) -> Result<()> + 'static {
        let calls = Arc::clone(&self.0);
        move |completed| {
            calls.fetch_add(1, Ordering::Relaxed);
            action(completed)
        }
    }

    fn count(&self) -> usize {
        self.0.load(Ordering::Relaxed)
    }
}

fn launch_arguments(request: ContainerLaunch<'_>, format: RecipeFormat) -> Result<()> {
    let digest = hex::encode(BOOTSTRAP_HASH);
    assert_eq!(request.args, [PROFILE, BOOTSTRAP, digest.as_str()]);
    assert_eq!(request.run_id, RUN);
    assert_eq!(request.setfcap, format == RecipeFormat::Arch);
    assert_eq!(
        request.budget,
        Budget {
            cpu_limit_millis: 1500,
            memory_bytes: 1 << 30,
            disk_bytes: 2 << 30,
            jobs: 2,
        },
    );
    let mut object = [0; OBJECT.len()];
    request.objects.read_exact_at(&mut object, 0)?;
    assert_eq!(object, OBJECT);
    assert!(request.deadline > Instant::now());
    Ok(())
}

#[test]
fn serves_all_four_formats_and_verifies_artifacts_over_pipes() -> Result<()> {
    use v1::FileRole::{MainPackage, SourcePackage};
    for (format, recipe, artifact, role) in [
        (
            RecipeFormat::Rpm,
            "demo.spec",
            "demo.src.rpm",
            SourcePackage,
        ),
        (RecipeFormat::Debian, "demo.dsc", "demo.deb", MainPackage),
        (
            RecipeFormat::Arch,
            "PKGBUILD",
            "demo.pkg.tar.zst",
            MainPackage,
        ),
        (RecipeFormat::Alpine, "APKBUILD", "demo.apk", MainPackage),
    ] {
        let fixture = Fixture::new(format, recipe)?;
        let cleanup = Cleanup::default();
        let request = fixture.request();
        let expected = request.start.clone();
        let (connection, mut runner) = Runner::connect(cleanup.record(|completed| {
            assert!(completed);
            Ok(())
        }))?;
        let (result, manifest) = thread::scope(|scope| -> Result<_> {
            let runner = scope.spawn(move || -> Result<_> {
                let acceptance = accepted(&expected);
                runner.expect(1, Body::Start(expected))?;
                runner.control(acceptance)?;
                runner.expect(2, log_window())?;
                write_frame(
                    &mut runner.output,
                    &mut runner.scratch,
                    &envelope(
                        1,
                        Body::Log(v1::Log {
                            offset: 0,
                            data: LOG.to_vec(),
                        }),
                    ),
                )?;
                let manifest = runner.collect(artifact, role)?;
                runner.expect(3, window(Stream::FileId(1), ARTIFACT.len() as u64))?;
                runner.file(ARTIFACT)?;
                runner.expect(
                    4,
                    Body::VerifiedAck(v1::VerifiedAck {
                        manifest_seq: runner.sequence,
                    }),
                )?;
                runner.success(manifest.clone())?;
                Ok(manifest)
            });
            let mut log = Vec::new();
            let result = execute_container(
                request,
                |launch| {
                    launch_arguments(launch, format)?;
                    Ok(connection)
                },
                |event| {
                    if let Body::Log(chunk) = event {
                        log.extend_from_slice(&chunk.data);
                    }
                },
            );
            let manifest = runner.join().map_err(|_| anyhow!("runner panicked"))??;
            assert_eq!(log, LOG);
            Ok((result?, manifest))
        })?;
        assert_eq!(cleanup.count(), 1);
        assert_eq!(result.report.outcome(), Outcome::Success);
        assert_eq!(result.report.manifest, Some(manifest));
        let files = result.artifacts.context("missing verified artifacts")?;
        assert_eq!(fs::read(files.path().join(artifact))?, ARTIFACT);
        drop(files);
        fixture.assert_no_staging()?;
    }
    Ok(())
}

fn never_launch(request: RunRequest<'_>) -> Result<RunResult> {
    execute_container(
        request,
        |_| panic!("rejected or canceled request reached the launcher"),
        |_| panic!("rejected or canceled request emitted an event"),
    )
}

#[test]
fn rejects_untrusted_inputs_before_launching() -> Result<()> {
    let mut fixture = Fixture::rpm()?;
    {
        let objects = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&fixture.object_path)?;
        let mut request = fixture.request();
        request.objects = &objects;
        assert!(never_launch(request).is_err());
    }

    let mut request = fixture.request();
    request.start = start(vec![0xff]);
    assert!(matches!(
        never_launch(request)
            .expect_err("malformed spec")
            .downcast_ref::<ValidationError>(),
        Some(ValidationError::Wire(CodecError::Decode(_)))
    ));

    let mut request = fixture.request();
    request.start.spec_sha256[0] ^= 1;
    assert!(matches!(
        never_launch(request)
            .expect_err("bad Start digest")
            .downcast_ref::<ValidationError>(),
        Some(ValidationError::SpecDigest)
    ));

    let mut request = fixture.request();
    request.run_id = "other-run";
    assert!(matches!(
        never_launch(request)
            .expect_err("mismatched run")
            .downcast_ref::<ValidationError>(),
        Some(ValidationError::Wire(CodecError::InvalidRunId))
    ));

    fixture.spec.format = RecipeFormat::Alpine.into();
    assert!(never_launch(fixture.request()).is_err());
    fixture.spec.format = RecipeFormat::Rpm.into();

    let mut bad_profile = fixture.profile.clone();
    bad_profile.bootstrap_sha256[0] ^= 1;
    let mut request = fixture.request();
    request.profile = &bad_profile;
    assert!(matches!(
        never_launch(request)
            .expect_err("mismatched bootstrap")
            .downcast_ref::<ValidationError>(),
        Some(ValidationError::Profile)
    ));

    let mut kvm = fixture.profile.clone();
    kvm.isolation = v1::IsolationClass::Kvm;
    fixture
        .spec
        .profile
        .as_mut()
        .context("fixture profile")?
        .isolation = kvm.isolation.into();
    let mut request = fixture.request();
    request.profile = &kvm;
    assert!(never_launch(request).is_err());
    fixture
        .spec
        .profile
        .as_mut()
        .context("fixture profile")?
        .isolation = v1::IsolationClass::Container.into();

    fixture.spec.identity = Some(v1::build_spec::Identity::Local(v1::LocalIdentity {
        local_id: "local-fixture".into(),
    }));
    assert!(never_launch(fixture.request()).is_err());
    fixture.assert_no_staging()
}

#[test]
fn rejects_non_fifo_and_invalid_fifo_directions_and_reaps() -> Result<()> {
    let fixture = Fixture::rpm()?;
    let (reader, writer) = file_pipe()?;
    let (other_reader, other_writer) = file_pipe()?;
    let scratch = tempfile::tempdir()?;
    let fifo = scratch.path().join("duplex-fifo");
    rustix::fs::mkfifoat(rustix::fs::CWD, &fifo, Mode::RUSR | Mode::WUSR)?;
    let duplex = File::from(open(&fifo, OFlags::RDWR | OFlags::CLOEXEC, Mode::empty())?);
    let (same_reader, same_writer) = file_pipe()?;
    for (input, output, expected) in [
        (
            fixture.objects.try_clone()?,
            other_reader.try_clone()?,
            "distinct private pipes",
        ),
        (
            writer.try_clone()?,
            fixture.objects.try_clone()?,
            "distinct private pipes",
        ),
        (same_writer, same_reader, "distinct private pipes"),
        (reader, other_writer, "pipe access mode"),
        (duplex, other_reader, "pipe access mode"),
        (writer, file_pipe()?.1, "pipe access mode"),
    ] {
        let cleanup = Cleanup::default();
        let connection = ContainerConnection::new(
            input,
            output,
            cleanup.record(|completed| {
                assert!(!completed);
                Ok(())
            }),
        );
        let error = execute_container(fixture.request(), |_| Ok(connection), |_| {})
            .expect_err("invalid FIFO endpoints");
        assert!(format!("{error:#}").contains(expected), "{error:#}");
        assert!(!error.is::<ReapError>());
        assert_eq!(cleanup.count(), 1);
    }
    fixture.assert_no_staging()
}

#[test]
fn disconnect_and_truncated_frames_fail_without_staging() -> Result<()> {
    let fixture = Fixture::rpm()?;
    for (payload, expected) in [
        (&[][..], "disconnected"),
        (&[0, 0][..], "truncated builder frame prefix"),
        (&[0, 0, 0, 12, 8][..], "truncated builder frame payload"),
    ] {
        let cleanup = Cleanup::default();
        let (connection, mut runner) = Runner::connect(cleanup.record(|_| Ok(())))?;
        runner.output.write_all(payload)?;
        drop(runner.output);
        let request = fixture.request();
        let start = request.start.clone();
        let error = execute_container(request, |_| Ok(connection), |_| {})
            .expect_err("runner never finished");
        assert!(format!("{error:#}").contains(expected), "{error:#}");
        assert_eq!(
            read_frame(&mut runner.input)?,
            envelope(1, Body::Start(start))
        );
        assert_eq!(
            read_frame(&mut runner.input)?,
            envelope(2, cancel(StopReason::Canceled))
        );
        assert_eq!(cleanup.count(), 1);
        fixture.assert_no_staging()?;
    }
    Ok(())
}

#[test]
fn silent_runner_times_out_waiting_for_acceptance_and_reaps() -> Result<()> {
    let mut fixture = Fixture::rpm()?;
    fixture
        .spec
        .limits
        .as_mut()
        .context("fixture limits")?
        .handshake_timeout_ms = 250;
    for fail in [false, true] {
        fixture.cancellation = Arc::default();
        let cleanup = Cleanup::default();
        let (connection, mut runner) = Runner::connect(cleanup.record(move |completed| {
            assert!(!completed);
            ensure!(!fail, "test boundary still present");
            Ok(())
        }))?;
        let request = fixture.request();
        let start = request.start.clone();
        let result = execute_container(request, |_| Ok(connection), |_| {});
        if fail {
            let error = result.expect_err("reap failure must beat handshake timeout");
            assert!(error.is::<ReapError>(), "{error:#}");
        } else {
            let result = result?;
            assert_eq!(result.report.outcome(), Outcome::Timeout);
            assert!(result.artifacts.is_none());
        }
        runner.expect(1, Body::Start(start))?;
        runner.expect(2, cancel(StopReason::Timeout))?;
        assert_eq!(cleanup.count(), 1);
        assert_eq!(fixture.cancellation.reason(), Some(StopReason::Timeout));
        fixture.assert_no_staging()?;
    }
    Ok(())
}

#[test]
fn invalid_output_digest_never_earns_verified_ack_or_returns_artifacts() -> Result<()> {
    let fixture = Fixture::rpm()?;
    let cleanup = Cleanup::default();
    let request = fixture.request();
    let start = request.start.clone();
    let (connection, mut runner) = Runner::connect(cleanup.record(|completed| {
        assert!(!completed);
        Ok(())
    }))?;
    runner.control(accepted(&start))?;
    let manifest = runner.collect("demo.src.rpm", v1::FileRole::SourcePackage)?;
    let mut corrupted = ARTIFACT.to_vec();
    corrupted[0] ^= 1;
    runner.file(&corrupted)?;
    runner.success(manifest)?;
    let error =
        execute_container(request, |_| Ok(connection), |_| {}).expect_err("corrupt package");
    assert!(
        format!("{error:#}").contains("output digest mismatch"),
        "{error:#}"
    );
    runner.expect(1, Body::Start(start))?;
    runner.expect(2, log_window())?;
    runner.expect(3, window(Stream::FileId(1), ARTIFACT.len() as u64))?;
    runner.expect(4, cancel(StopReason::Canceled))?;
    assert_eq!(cleanup.count(), 1);
    fixture.assert_no_staging()
}

fn assert_stopped(fixture: &Fixture, result: RunResult, reason: StopReason) -> Result<()> {
    assert_eq!(fixture.cancellation.reason(), Some(reason));
    assert_eq!(result.report.outcome(), Outcome::Canceled);
    assert!(result.report.manifest.is_none());
    assert!(result.artifacts.is_none());
    fixture.assert_no_staging()
}

#[test]
fn cancellation_and_lease_expiry_close_the_result_gate() -> Result<()> {
    for reason in [StopReason::Canceled, StopReason::LeaseExpired] {
        let fixture = Fixture::rpm()?;
        fixture.cancellation.stop(reason);
        assert_stopped(&fixture, never_launch(fixture.request())?, reason)?;

        let fixture = Fixture::rpm()?;
        let cleanup = Cleanup::default();
        let request = fixture.request();
        let start = request.start.clone();
        let (connection, mut runner) = Runner::connect(cleanup.record(|completed| {
            assert!(!completed);
            Ok(())
        }))?;
        runner.control(accepted(&start))?;
        runner.begin(Phase::Prepare)?;
        runner.control(Body::Stopping(v1::Stopping {
            reason: reason.into(),
        }))?;
        let result = execute_container(
            request,
            |_| Ok(connection),
            |event| {
                if matches!(event, Body::PhaseStarted(_)) {
                    fixture.cancellation.stop(reason);
                }
            },
        )?;
        runner.expect(1, Body::Start(start))?;
        runner.expect(2, log_window())?;
        runner.expect(3, cancel(reason))?;
        assert_stopped(&fixture, result, reason)?;
        assert_eq!(cleanup.count(), 1);
    }
    Ok(())
}

#[test]
fn stop_during_reap_discards_even_verified_success_and_reap_error_wins() -> Result<()> {
    for reason in [StopReason::Canceled, StopReason::LeaseExpired] {
        for fail in [false, true] {
            let fixture = Fixture::rpm()?;
            let cleanup = Cleanup::default();
            let stop = Arc::clone(&fixture.cancellation);
            let (connection, mut runner) = Runner::connect(cleanup.record(move |completed| {
                assert!(completed);
                stop.stop(reason);
                ensure!(!fail, "test boundary still present");
                Ok(())
            }))?;
            let request = fixture.request();
            runner.control(accepted(&request.start))?;
            let manifest = runner.collect("demo.src.rpm", v1::FileRole::SourcePackage)?;
            runner.file(ARTIFACT)?;
            runner.success(manifest)?;
            let result = execute_container(request, |_| Ok(connection), |_| {});
            if fail {
                let error = result.expect_err("reap failure must beat cancellation");
                assert!(error.is::<ReapError>(), "{error:#}");
                assert!(format!("{error:#}").contains("test boundary still present"));
                assert_eq!(fixture.cancellation.reason(), Some(reason));
            } else {
                assert_stopped(&fixture, result?, reason)?;
            }
            assert_eq!(cleanup.count(), 1);
            fixture.assert_no_staging()?;
        }
    }
    Ok(())
}

#[test]
fn reap_error_takes_precedence_over_setup_and_wire_failures() -> Result<()> {
    for setup_failure in [true, false] {
        let fixture = Fixture::rpm()?;
        let cleanup = Cleanup::default();
        let stop = Arc::clone(&fixture.cancellation);
        let reap = cleanup.record(move |completed| {
            assert!(!completed);
            stop.stop(StopReason::LeaseExpired);
            bail!("test boundary still present")
        });
        let error = if setup_failure {
            let (reader, _writer) = file_pipe()?;
            let connection = ContainerConnection::new(fixture.objects.try_clone()?, reader, reap);
            execute_container(fixture.request(), |_| Ok(connection), |_| {})
        } else {
            let (connection, mut runner) = Runner::connect(reap)?;
            runner
                .output
                .write_all(&u32::try_from(MAX_FRAME_BYTES + 1)?.to_be_bytes())?;
            execute_container(fixture.request(), |_| Ok(connection), |_| {})
        }
        .expect_err("cleanup error must not be replaced by the stop");
        assert!(error.is::<ReapError>(), "{error:#}");
        assert!(format!("{error:#}").contains("test boundary still present"));
        if setup_failure {
            assert!(format!("{error:#}").contains("distinct private pipes"));
        } else {
            assert!(matches!(
                error.downcast_ref::<CodecError>(),
                Some(CodecError::FrameTooLarge)
            ));
        }
        assert_eq!(cleanup.count(), 1);
        fixture.assert_no_staging()?;
    }
    Ok(())
}

fn write_fragmented(output: &mut File, fragments: &[&[u8]]) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(2);
    for (index, fragment) in fragments.iter().enumerate() {
        if index > 0 {
            // Force a short read, rather than relying on scheduling or on FIFO
            // write boundaries surviving when several writes are already buffered.
            while ioctl_fionread(&*output)? != 0 {
                ensure!(
                    Instant::now() < deadline,
                    "runner fragment was not consumed"
                );
                thread::sleep(Duration::from_micros(100));
            }
        }
        output.write_all(fragment)?;
    }
    Ok(())
}

fn fragmented_session(
    header_split: usize,
    body_split: usize,
    oversize: u16,
    valid_at_bound: bool,
) -> Result<()> {
    for invalid in [false, true] {
        let fixture = Fixture::rpm()?;
        let cleanup = Cleanup::default();
        let request = fixture.request();
        let start = request.start.clone();
        let (connection, mut runner) = Runner::connect(cleanup.record(|_| Ok(())))?;
        let result = thread::scope(|scope| -> Result<_> {
            let guest = scope.spawn(move || -> Result<()> {
                let acceptance = accepted(&start);
                runner.expect(1, Body::Start(start))?;
                if invalid {
                    let prefix =
                        u32::try_from(MAX_FRAME_BYTES + usize::from(oversize))?.to_be_bytes();
                    let (head, tail) = prefix.split_at(header_split);
                    write_fragmented(&mut runner.output, &[head, tail])?;
                    // Keep the output live until the host cancels: only the
                    // header is needed to reject the oversized declaration.
                    runner.expect(2, cancel(StopReason::Canceled))?;
                } else {
                    let mut frame = Vec::new();
                    ubs_proto::builder::encode_frame(&envelope(1, acceptance), &mut frame)?;
                    if valid_at_bound {
                        // A legal unknown protobuf field fills the frame without
                        // changing the Accepted message the receiver observes.
                        const UNKNOWN_TAG: u32 = 100;
                        let bound = u32::try_from(MAX_FRAME_BYTES)?;
                        let padding = MAX_FRAME_BYTES
                            - (frame.len() - 4)
                            - key_len(UNKNOWN_TAG)
                            - encoded_len_varint(u64::from(bound));
                        frame[..4].copy_from_slice(&bound.to_be_bytes());
                        encode_key(UNKNOWN_TAG, WireType::LengthDelimited, &mut frame);
                        encode_varint(u64::try_from(padding)?, &mut frame);
                        frame.resize(frame.len() + padding, 0);
                    }
                    let (header, body) = frame.split_at(4);
                    let (head, tail) = header.split_at(header_split);
                    let (first, rest) = body.split_at(body_split);
                    write_fragmented(&mut runner.output, &[head, tail, first, rest])?;
                    runner.expect(2, log_window())?;
                    runner.sequence = 1;
                    runner.control(finished(Outcome::InfrastructureFailure, None))?;
                }
                Ok(())
            });
            let result = execute_container(request, |_| Ok(connection), |_| {});
            guest.join().map_err(|_| anyhow!("runner panicked"))??;
            Ok(result)
        })?;
        if invalid {
            let error = result.expect_err("oversized body declaration");
            assert!(matches!(
                error.downcast_ref::<CodecError>(),
                Some(CodecError::FrameTooLarge)
            ));
        } else {
            let result = result?;
            assert_eq!(result.report.outcome(), Outcome::InfrastructureFailure);
            assert!(result.artifacts.is_none());
        }
        assert_eq!(cleanup.count(), 1);
        fixture.assert_no_staging()?;
    }
    Ok(())
}

#[test]
fn fragmented_prefix_distinguishes_the_exact_bound_from_one_byte_over() -> Result<()> {
    fragmented_session(1, 1, 1, true)
}

proptest! {
    #![proptest_config(Config {
        cases: 16,
        failure_persistence: None,
        rng_seed: RngSeed::Fixed(760),
        ..Config::default()
    })]

    #[test]
    fn fifo_frame_outcome_is_independent_of_fragment_boundaries(
        header_split in 1_usize..4,
        body_split in 1_usize..16,
        oversize in 1_u16..=u16::MAX,
    ) {
        fragmented_session(header_split, body_split, oversize, false)
            .map_err(|error| TestCaseError::fail(format!("{error:#}")))?;
    }
}
