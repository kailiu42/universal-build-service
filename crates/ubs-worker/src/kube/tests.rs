use std::{
    collections::VecDeque,
    io::{self, Write as _},
    net::{SocketAddr, UdpSocket},
    os::unix::fs::OpenOptionsExt as _,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use axum::{
    Json, Router,
    body::{self, Body, Bytes},
    extract::{Request, State},
    http::header,
    response::{IntoResponse, Response},
    serve::Listener,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use prost::Message as _;
use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair, KeyUsagePurpose};
use rustls::{ServerConfig, pki_types::PrivatePkcs8KeyDer};
use tempfile::TempDir;
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{mpsc, watch},
    task::JoinHandle,
    time::timeout,
};
use tokio_rustls::{TlsAcceptor, server::TlsStream};
use tokio_stream::{
    StreamExt as _,
    wrappers::{ReceiverStream, TcpListenerStream},
};
use tonic::{
    Request as RpcRequest, Response as RpcResponse, Status, Streaming,
    codec::CompressionEncoding,
    transport::{Identity, Server, ServerTlsConfig},
};
use ubs_proto::{
    capability::{CAPABILITY_METADATA_KEY, CapabilityToken},
    worker::v1::{
        BeginUploadRequest, BeginUploadResponse, CancelMode, CommitResultRequest,
        CommitResultResponse, ExecutionClass, ExecutionDiskClass, ExecutionOffer,
        ExecutionProvider, ExecutionProviderPolicy, ExecutionSelection, ExecutionWorkload,
        JobOutcome, PackageFormat, ResolveInputsRequest, ResolveInputsResponse, ResourceGrant,
        ResourceTelemetry, ResultFile, SessionRequest, SessionResponse, StreamLogRequest,
        StreamLogResponse, YoctoBitbakeSnapshot, YoctoBuildOutput, YoctoExecution, YoctoFailed,
        YoctoMode, YoctoRelease, YoctoTask, YoctoUnitResult,
        worker_gateway_server::{WorkerGateway, WorkerGatewayServer},
        yocto_unit_result,
    },
};

use super::*;
use crate::{
    Runtime,
    cache::BinaryCache,
    config::WorkerConfig,
    gateway::Gateway,
    pod::{YoctoManifest, YoctoPayload},
    resources, slot,
};

const JOBS: &str = "/apis/batch/v1/namespaces/ubs-builds/jobs";
const PODS: &str = "/api/v1/namespaces/ubs-builds/pods";
const MAPS: &str = "/api/v1/namespaces/ubs-builds/configmaps";
const SECRETS: &str = "/api/v1/namespaces/ubs-builds/secrets";
const RUNTIME_CLASS: &str = "kata-builds";
const TOKEN: &str = "fixture-projected-identity";
const ACCESS: &str = "fixture-access";
const CAPABILITY: &str = "ubscap.fixture.lease";
const SECRET: &str = "fixture-secret";
const SLOT: u32 = 2;
const IMAGE: &str = concat!(
    "registry.example.invalid/build@sha256:",
    "1111111111111111111111111111111111111111111111111111111111111111"
);
const YOCTO_IMAGE: &str = concat!(
    "registry.example.invalid/yocto@sha256:",
    "2222222222222222222222222222222222222222222222222222222222222222"
);
const BUILDINFO: &[u8] = br#"<buildinfo project="home:test" repository="standard" package="demo">
    <arch>x86_64</arch><file>demo.spec</file><config>Type: spec</config>
    <srcmd5>0123456789abcdef0123456789abcdef</srcmd5>
</buildinfo>"#;
const LIVE_LOG: &[u8] = b"build running\n";
const FINAL_LOG: &[u8] = b"final build bytes \xff\n";
const MEMORY_PEAK: u64 = 96 * MIB;
const DISK_PEAK: u64 = 224 * MIB;

fn config(runtime_class: Option<&str>) -> Kubernetes {
    Kubernetes {
        namespace: "ubs-builds".into(),
        owner: "controller".into(),
        image: IMAGE.into(),
        apparmor_profile: runtime_class.is_none().then(|| "ubs-pod-build".into()),
        storage_ip: IpAddr::from([192, 0, 2, 10]),
        storage_hostname: "storage.example.invalid".into(),
        node_selector: BTreeMap::from([(
            "ubs.io.node-restriction.kubernetes.io/build".into(),
            "true".into(),
        )]),
        runtime_class: runtime_class.map(str::to_owned),
        disk_overhead: default_disk_overhead(),
        input_budget: 1024,
        output_budget: 1024,
    }
}

fn assignment() -> AssignJob {
    AssignJob {
        job_id: 41,
        attempt: 2,
        lease_id: 10,
        grant: Some(ResourceGrant {
            charged: Some(ResourceVector {
                cpu_millis: 500,
                memory_bytes: 512 * MIB,
                disk_bytes: 1024 * MIB,
            }),
            jobs: 1,
            cpu_limit_millis: 1000,
        }),
        ..Default::default()
    }
}

fn generic_job<'a>(phases: &'a [Phase<'a>], volumes: &'a [TemporaryVolume<'a>]) -> JobSpec<'a> {
    JobSpec {
        name: "assemble-image",
        image: IMAGE,
        phases,
        temporary_volumes: volumes,
        charged_cpu_millis: 500,
        cpu_limit_millis: 1000,
        memory_bytes: 256 * MIB,
        disk_bytes: 512 * MIB,
        deadline_seconds: 120,
    }
}

fn generic_manifest(cfg: &Kubernetes, spec: &JobSpec<'_>) -> Result<Value> {
    Ok(manifest::job(cfg, spec))
}

fn phases() -> [Phase<'static>; 2] {
    ["assemble", "inspect"].map(|name| Phase {
        name,
        args: json!({
            "command": ["/bin/fixture", name],
            "volumeMounts": [{"name":"workspace","mountPath":"/work"}]
        }),
    })
}

#[tokio::test]
async fn yocto_job_exposes_only_fixed_workload_mounts_to_the_executor() -> Result<()> {
    let api = Api::start().await?;
    let cfg = config(None);
    let root = tempfile::tempdir()?;
    let controller = api.controller(&cfg, root.path()).await?;
    let mut spec = generic_job(&[], &[]);
    let work = 512 * MIB;
    let scratch = cfg.input_bytes().max(cfg.output_bytes());
    spec.disk_bytes = work + cfg.disk_overhead_bytes();
    let job = manifest::yocto_job(&cfg, &spec, YOCTO_IMAGE, work, scratch);
    controller.validate_job_template(
        &spec,
        &job,
        JobLayout::Yocto {
            executor: YOCTO_IMAGE,
        },
    )?;
    assert!(
        controller
            .validate_job_template(&spec, &job, JobLayout::Uniform)
            .is_err()
    );
    assert!(
        controller
            .validate_job_template(&spec, &job, JobLayout::Yocto { executor: IMAGE })
            .is_err()
    );
    let pod = &job["spec"]["template"]["spec"];
    let mounts = |entries: &Value| -> Value {
        json!(
            entries
                .as_array()
                .expect("mounts")
                .iter()
                .map(|mount| {
                    assert!(mount.get("subPath").is_none() && mount.get("subPathExpr").is_none());
                    (
                        mount["mountPath"].as_str().expect("path"),
                        mount["readOnly"].as_bool().expect("mode"),
                    )
                })
                .collect::<BTreeMap<_, _>>()
        )
    };
    let fetch = &pod["initContainers"][0];
    let build = &pod["initContainers"][1];
    let transfer = &pod["containers"][0];
    assert_eq!(
        mounts(&fetch["volumeMounts"]),
        json!({"/ubs/bitbake":false,"/ubs/layers":false,"/ubs/downloads":false,
            "/ubs/sstate-mirror":false,"/ubs/work":false,"/output":false,"/job":true,"/ticket":true})
    );
    assert_eq!(
        mounts(&build["volumeMounts"]),
        json!({"/ubs/bitbake":true,"/ubs/layers":true,"/ubs/downloads":true,
            "/ubs/sstate-mirror":true,"/ubs/work":false,"/tmp":false})
    );
    assert_eq!(
        mounts(&transfer["volumeMounts"]),
        json!({"/ubs/work":true,"/output":false,"/job":true,"/ticket":true})
    );
    assert_eq!(build["securityContext"]["runAsUser"], 1000);
    assert_eq!(build["securityContext"]["runAsNonRoot"], true);
    assert_eq!(
        build["securityContext"]["capabilities"],
        json!({"drop":["ALL"]})
    );
    assert_eq!(pod["automountServiceAccountToken"], false);
    assert_eq!(pod["securityContext"]["fsGroup"], 1000);
    assert!(build["args"][0].as_str().is_some_and(|command| {
        command.ends_with("main.py build </ubs/bitbake/request.json >/ubs/work/ubs-result.json")
    }));
    let mut tmp_limit = None;
    for volume in pod["volumes"].as_array().context("Job volumes")? {
        assert!(volume.get("hostPath").is_none() && volume.get("persistentVolumeClaim").is_none());
        if let Some(empty_dir) = volume.get("emptyDir") {
            let limit: u64 = empty_dir["sizeLimit"]
                .as_str()
                .context("finite volume budget")?
                .parse()?;
            assert!((1..=spec.disk_bytes).contains(&limit));
            if volume["name"] == "tmp" {
                tmp_limit = Some(limit);
            }
        }
    }
    assert_eq!(tmp_limit, Some(cfg.disk_overhead * MIB));
    Ok(())
}

const VOLUMES: &[TemporaryVolume<'_>] = &[TemporaryVolume {
    name: "workspace",
    size_limit_bytes: 128 * MIB,
}];

#[test]
fn disk_budget_rejects_tiny_input_and_overflowing_total() -> Result<()> {
    let origins = ["https://storage.example.invalid".to_owned()];
    let mut cfg = config(None);
    cfg.disk_overhead = i64::MAX as u64 / MIB - cfg.input_budget - cfg.output_budget;
    cfg.validate(&origins)?;
    assert!(cfg.disk_overhead_bytes() <= i64::MAX as u64);
    cfg.output_budget += 1;
    assert!(cfg.validate(&origins).is_err());
    cfg.output_budget -= 1;
    cfg.input_budget = 1;
    assert!(cfg.validate(&origins).is_err());
    Ok(())
}

#[tokio::test]
async fn runtime_class_overhead_accepts_kata_and_custom_handlers() -> Result<()> {
    let api = Api::start().await?;
    let root = tempfile::tempdir()?;
    let controller = api
        .controller(&config(Some(RUNTIME_CLASS)), root.path())
        .await?;
    for (handler, cpu, cpu_millis) in [
        ("kata", json!("250m"), 250),
        ("runc-kata", json!("2"), 2000),
        ("custom-sandbox", Value::Null, 0),
    ] {
        api.state().runtime_class = Some(json!({
            "handler": handler,
            "overhead": {"podFixed": {"memory": "128Mi", "cpu": cpu}}
        }));
        assert_eq!(
            controller.overhead().await?,
            ResourceVector {
                cpu_millis,
                memory_bytes: 128 * MIB,
                disk_bytes: 0,
            },
            "handler {handler}"
        );
    }
    drop(controller);
    api.state().runtime_class = None;
    let controller = api.controller(&config(None), root.path()).await?;
    assert_eq!(controller.overhead().await?, ResourceVector::default());
    Ok(())
}

#[tokio::test]
async fn runtime_class_overhead_rejects_invalid_handlers_and_resources() -> Result<()> {
    let api = Api::start().await?;
    let root = tempfile::tempdir()?;
    let controller = api
        .controller(&config(Some(RUNTIME_CLASS)), root.path())
        .await?;
    for (handler, memory, cpu, diagnostic) in [
        (
            "Not_DNS",
            "128Mi",
            "250m",
            "invalid Kata RuntimeClass handler",
        ),
        ("runc", "128Mi", "250m", "non-Kata handler \"runc\""),
        ("crun", "128Mi", "250m", "non-Kata handler \"crun\""),
        ("kata", "0", "250m", "must declare guest memory overhead"),
        (
            "kata",
            "128Mi",
            "invalid",
            "unsupported Kata RuntimeClass CPU overhead",
        ),
    ] {
        api.state().runtime_class = Some(json!({
            "handler": handler,
            "overhead": {"podFixed": {"memory": memory, "cpu": cpu}}
        }));
        let error = controller.overhead().await.expect_err(diagnostic);
        assert!(error.to_string().contains(diagnostic), "{error}");
    }
    Ok(())
}

#[tokio::test]
async fn non_package_job_observes_exit_codes_and_cancels_without_residue() -> Result<()> {
    let api = Api::start().await?;
    let root = tempfile::tempdir()?;
    let controller = api.controller(&config(None), root.path()).await?;
    controller.initialize(SLOT, &assignment())?;
    let slot = controller.slot_root(SLOT);
    let phases = phases();
    let oversized = [TemporaryVolume {
        name: "workspace",
        size_limit_bytes: 1024 * MIB,
    }];
    let oversized = generic_job(&phases, &oversized);
    assert!(
        controller
            .create_job(&slot, &oversized, generic_manifest)
            .await
            .is_err()
    );
    assert_eq!(api.state().creates, 0);
    let spec = generic_job(&phases, VOLUMES);
    let job = controller
        .create_job(&slot, &spec, generic_manifest)
        .await?;
    let volumes = &job["spec"]["template"]["spec"]["volumes"];
    assert_eq!(
        volumes,
        &json!([{"name":"workspace","emptyDir":{"sizeLimit": (128 * MIB).to_string()}}])
    );
    assert!(matches!(
        controller
            .observe_job(&slot, &job, &["assemble", "inspect"])
            .await?,
        Observation::WaitingForPod
    ));
    api.state().pod_patch = json!({"nodeName":null});
    api.state().pod_status = Some(json!({"phase":"Pending"}));
    let Observation::Pod(_, pending) = controller
        .observe_job(&slot, &job, &["assemble", "inspect"])
        .await?
    else {
        anyhow::bail!("expected the unscheduled Pod");
    };
    assert!(!pending.scheduled);
    api.state().pod_status =
        Some(json!({"phase":"Failed", "initContainerStatuses":[terminated("assemble", 73)]}));
    let Observation::Pod(_, state) = controller
        .observe_job(&slot, &job, &["assemble", "inspect"])
        .await?
    else {
        anyhow::bail!("expected the generic Job's Pod");
    };
    assert_eq!(state.outcome, Outcome::Exited { phase: 0, code: 73 });
    api.state().pod_uid = Some("replacement-pod".into());
    assert!(
        controller
            .observe_job(&slot, &job, &["assemble", "inspect"])
            .await
            .is_err()
    );
    controller.cancel_job(&slot, spec.name).await?;
    controller.cancel_job(&slot, spec.name).await?;
    assert!(matches!(
        controller
            .observe_job(&slot, &job, &["assemble", "inspect"])
            .await?,
        Observation::Missing
    ));
    controller.forget(SLOT)?;
    assert!(!slot.exists());
    api.assert_clean();
    assert_eq!(api.state().deleted, [uid(&job)?]);
    Ok(())
}

#[tokio::test]
async fn admitted_mode_and_empty_dir_eviction_are_checked_for_non_package_jobs() -> Result<()> {
    let api = Api::start().await?;
    let phases = phases();
    let spec = generic_job(&phases, VOLUMES);
    for mode in [None, Some("kata-custom")] {
        let root = tempfile::tempdir()?;
        let controller = api.controller(&config(mode), root.path()).await?;
        controller.initialize(SLOT, &assignment())?;
        let slot = controller.slot_root(SLOT);
        let job = controller
            .create_job(&slot, &spec, generic_manifest)
            .await?;
        api.state().pod_status = Some(json!({
            "phase":"Failed","reason":"Evicted",
            "message":"Usage of EmptyDir volume \"workspace\" exceeds the limit \"128Mi\"."
        }));
        let names = ["assemble", "inspect"];
        let Observation::Pod(_, state) = controller.observe_job(&slot, &job, &names).await? else {
            anyhow::bail!("expected the evicted Pod");
        };
        assert_eq!(state.outcome, Outcome::DiskLimit);
        api.state().pod_patch = if mode.is_some() {
            json!({"runtimeClassName":"some-other-handler"})
        } else {
            json!({"hostUsers":true})
        };
        assert!(controller.observe_job(&slot, &job, &names).await.is_err());
        api.state().pod_patch = json!({"automountServiceAccountToken":true});
        assert!(controller.observe_job(&slot, &job, &names).await.is_err());
        api.state().pod_patch = Value::Null;
        controller.cancel_job(&slot, spec.name).await?;
        controller.forget(SLOT)?;
    }
    api.assert_clean();
    Ok(())
}

#[tokio::test]
async fn recovery_reuses_lost_create_response_but_rejects_a_same_name_replacement() -> Result<()> {
    let api = Api::start().await?;
    let root = tempfile::tempdir()?;
    let cfg = config(None);
    let controller = api.controller(&cfg, root.path()).await?;
    controller.bind_identity("worker", "pool")?;
    controller.initialize(SLOT, &assignment())?;
    controller.persist_lease(SLOT, 17)?;
    let slot = controller.slot_root(SLOT);
    let phases = phases();
    let spec = generic_job(&phases, VOLUMES);
    api.state().lose_create_reply = true;
    assert!(
        controller
            .create_job(&slot, &spec, generic_manifest)
            .await
            .is_err()
    );
    assert!(controller.forget(SLOT).is_err());
    let original = api.state().jobs[spec.name].clone();
    drop(controller);
    let restarted = api.controller(&cfg, root.path()).await?;
    assert!(restarted.bind_identity("different-worker", "pool").is_err());
    restarted.bind_identity("worker", "pool")?;
    let mut expected = assignment();
    expected.lease_id = 17;
    assert_eq!(restarted.recover().await?, [(SLOT, expected, false)]);
    let recovered = restarted.create_job(&slot, &spec, generic_manifest).await?;
    assert_eq!(uid(&recovered)?, uid(&original)?);
    assert_eq!(api.state().creates, 1);

    // Simulate replacement even with the original intent annotation intact.
    let mut replacement = original.clone();
    replacement["metadata"]["uid"] = json!("replacement-uid");
    api.state().jobs.insert(spec.name.into(), replacement);
    assert!(restarted.recover().await.is_err());
    assert!(
        restarted
            .create_job(&slot, &spec, generic_manifest)
            .await
            .is_err()
    );
    assert!(
        restarted
            .observe_job(&slot, &recovered, &["assemble", "inspect"])
            .await
            .is_err()
    );
    let orphan = format!("{MAPS}/orphan-companion");
    api.state().companions.insert(
        orphan,
        json!({"metadata":{
            "name":"orphan-companion", "uid":"orphan-uid", "labels":{(OWNER):"controller"},
            "ownerReferences":[{"kind":"Job","uid":uid(&original)?}]
        }}),
    );
    restarted.cancel_job(&slot, spec.name).await?;
    assert_eq!(uid(&api.state().jobs[spec.name])?, "replacement-uid");
    assert!(api.state().companions.is_empty());
    assert!(api.state().deleted.is_empty());
    api.state().jobs.remove(spec.name);
    assert!(
        restarted
            .create_job(&slot, &spec, generic_manifest)
            .await
            .is_err()
    );
    assert_eq!(api.state().creates, 1);
    restarted.cancel_job(&slot, spec.name).await?;
    restarted.forget(SLOT)?;
    api.assert_clean();
    Ok(())
}

#[tokio::test]
async fn restart_and_reconnect_require_the_original_started_job_and_pod() -> Result<()> {
    let api = Api::start().await?;
    let root = tempfile::tempdir()?;
    let cfg = config(None);
    let controller = api.controller(&cfg, root.path()).await?;
    controller.bind_identity("worker", "pool")?;
    let mut assign = AssignJob {
        selection: Some(ExecutionSelection {
            provider: ExecutionProvider::Kubernetes.into(),
            execution_class: ExecutionClass::Container.into(),
            execution_provider: ExecutionProviderPolicy::Auto.into(),
            pool: "pool".into(),
            offer: Some(ExecutionOffer {
                arch: "x86_64".into(),
                workload: ExecutionWorkload::Package.into(),
                format: PackageFormat::Rpm.into(),
                disk_classes: vec![ExecutionDiskClass {
                    fixed_bytes: 1024 * MIB,
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ..Default::default()
        }),
        ..assignment()
    };
    controller.initialize(SLOT, &assign)?;
    let slot = controller.slot_root(SLOT);
    let current = job_name(assign.job_id, assign.attempt);
    let phases = phases();
    let mut spec = generic_job(&phases, VOLUMES);
    spec.name = &current;
    let job = controller
        .create_job(&slot, &spec, generic_manifest)
        .await?;
    api.state().pod_status = Some(json!({"phase":"Running"}));
    assert!(matches!(
        controller
            .observe_job(&slot, &job, &["assemble", "inspect"])
            .await?,
        Observation::Pod(..)
    ));
    let mut progress = state::Progress::load(&slot)?;
    progress.started = true;
    progress.save(&slot)?;
    controller.persist_lease(SLOT, 17)?;
    assign.lease_id = 17;
    drop(controller);

    let mut altered = cfg.clone();
    altered.image = format!("registry.example.invalid/build@sha256:{}", "2".repeat(64));
    let different = api.controller(&altered, root.path()).await?;
    assert!(different.bind_identity("worker", "pool").is_err());
    drop(different);

    let restarted = api.controller(&cfg, root.path()).await?;
    assert!(restarted.bind_identity("worker", "other-pool").is_err());
    restarted.bind_identity("worker", "pool")?;
    let can_resume = || restarted.can_resume(SLOT, assign.job_id, assign.attempt, assign.lease_id);

    assert_eq!(restarted.recover().await?, [(SLOT, assign.clone(), true)]);
    assert!(can_resume().await?);
    assert!(
        !restarted
            .can_resume(SLOT, assign.job_id, assign.attempt, 10)
            .await?
    );

    api.state().pod_uid = Some("replacement-pod".into());
    assert!(!can_resume().await?);
    assert!(restarted.recover().await.is_err());
    api.state().pod_uid = None;
    api.state().pod_job_uid = Some("different-job".into());
    assert!(!can_resume().await?);
    assert!(restarted.recover().await.is_err());
    api.state().pod_job_uid = None;
    api.state().pod_patch = json!({"hostUsers": true});
    assert!(!can_resume().await?);
    assert!(restarted.recover().await.is_err());
    api.state().pod_patch = Value::Null;

    let removed = api.state().jobs.remove(&current).context("original Job")?;
    assert!(!can_resume().await?);
    assert!(restarted.recover().await.is_err());
    api.state().jobs.insert(current.clone(), removed);

    let mut identity = state::JobIdentity::load(&slot)?.context("durable Job identity")?;
    let pod_uid = identity.pod_uid.take().context("durable Pod UID")?;
    identity.save(&slot)?;
    assert!(!can_resume().await?);
    assert!(restarted.recover().await.is_err());
    identity.pod_uid = Some(pod_uid);
    identity.save(&slot)?;

    restarted.cancel_job(&slot, &current).await?;
    assert!(!can_resume().await?, "no completed result to resume");
    state::atomic(
        &slot,
        state::RESULT,
        &Report::failure(JobOutcome::Failed).encode_to_vec(),
    )?;
    assert!(
        can_resume().await?,
        "a durable result survives completed cleanup"
    );
    assert_eq!(restarted.recover().await?, [(SLOT, assign, true)]);
    restarted.forget(SLOT)?;
    api.assert_clean();
    Ok(())
}

#[derive(Clone, Copy)]
enum PackageCase {
    RecipeFailure,
    Fenced,
    FetchExit,
    BuildExit,
    BuildOom,
    TransferOom,
}

#[tokio::test]
async fn package_adapter_preserves_build_peaks_and_honors_storage_fences() -> Result<()> {
    for scenario in [
        PackageCase::RecipeFailure,
        PackageCase::Fenced,
        PackageCase::FetchExit,
        PackageCase::BuildExit,
        PackageCase::BuildOom,
        PackageCase::TransferOom,
    ] {
        let api = Api::start().await?;
        api.state().package = Some(scenario);
        let root = tempfile::tempdir()?;
        let config = api.worker_config(root.path())?;
        let cfg = config.kubernetes().context("Kubernetes settings")?;
        let controller = api.controller(cfg, root.path()).await?;
        let assign = assignment();
        controller.initialize(SLOT, &assign)?;
        let runtime = Arc::new(Runtime {
            yocto: None,
            plane: config.plane()?,
            gateway: Gateway::new(&config).await?,
            cache: BinaryCache::open(&config.cache).await?,
            resources: resources::Resources::fixture(ResourceVector::default()),
            cgroups: None,
            native_kvm: None,
            ready: watch::channel(false).0,
            kube: Some(controller),
            podman: None,
            config,
        });
        let (job, _handle) = slot::Job::kube_fixture(
            runtime,
            SLOT,
            assign,
            CapabilityToken::try_from(CAPABILITY.to_owned())?,
        );
        let controller = job.runtime.kube.as_ref().context("controller")?;
        let (events, _) = mpsc::unbounded_channel();
        let completion = timeout(
            Duration::from_secs(3),
            controller.execute_with_clock(&job, BUILDINFO, &events, state::now, Duration::ZERO),
        )
        .await?;
        match completion {
            Completion::Report(report) if !matches!(scenario, PackageCase::Fenced) => {
                let expected = match scenario {
                    PackageCase::BuildExit | PackageCase::TransferOom => JobOutcome::Badhost,
                    _ => JobOutcome::Failed,
                };
                assert_eq!(JobOutcome::try_from(report.outcome)?, expected);
                assert!(report.files.is_empty());
                if matches!(scenario, PackageCase::FetchExit) {
                    assert!(report.telemetry.is_none());
                } else {
                    let telemetry = report.telemetry.as_ref().context("missing build sample")?;
                    assert_eq!(telemetry.memory_peak_bytes, Some(MEMORY_PEAK));
                    assert_eq!(telemetry.disk_peak_bytes, Some(DISK_PEAK));
                    assert_eq!(
                        telemetry.oom_kills,
                        matches!(scenario, PackageCase::BuildOom).then_some(1)
                    );
                }
                assert_eq!(
                    fs::read(job.root.join(state::RESULT))?,
                    report.encode_to_vec()
                );
            }
            Completion::Discard if matches!(scenario, PackageCase::Fenced) => {
                assert!(!job.root.join(state::RESULT).exists());
            }
            _ => anyhow::bail!("unexpected Package completion"),
        }
        let archived = fs::read(job.root.join(".build.log"))?;
        let archived = String::from_utf8_lossy(&archived);
        let records: Vec<_> = archived
            .lines()
            .filter_map(|line| line.strip_prefix("[ubs-phase] "))
            .collect();
        let fetch_exit = if matches!(scenario, PackageCase::FetchExit) {
            format!(
                "status=failed duration_ms=2000 exit_code={}",
                crate::pod::PHASE_FAILED_EXIT_CODE
            )
        } else {
            "status=ok duration_ms=2000 exit_code=0".to_owned()
        };
        assert!(records[0].starts_with(
            "event=start phase=provider_prepare source=ubs-worker format=rpm provider=kubernetes"
        ));
        assert!(records[1].starts_with("event=end phase=provider_prepare source=ubs-worker format=rpm provider=kubernetes status=ok"));
        assert!(records[2].starts_with(
            "event=start phase=inputs_fetch source=ubs-worker format=rpm provider=kubernetes"
        ));
        assert_eq!(
            records[3],
            format!(
                "event=end phase=inputs_fetch source=ubs-worker format=rpm provider=kubernetes {fetch_exit}"
            )
        );
        let transfer = matches!(
            scenario,
            PackageCase::RecipeFailure | PackageCase::Fenced | PackageCase::TransferOom
        );
        if matches!(scenario, PackageCase::FetchExit) {
            assert!(!archived.contains("build running"));
        } else {
            let raw = "build running\nfinal build bytes \u{fffd}\n";
            let raw_position = archived
                .find(raw)
                .context("missing contiguous build bytes")?;
            assert!(archived.find(records[3]).unwrap() < raw_position);
            if transfer {
                assert!(records[4].starts_with("event=start phase=artifacts_collect source=ubs-worker format=rpm provider=kubernetes"));
                assert!(raw_position + raw.len() <= archived.find(records[4]).unwrap());
            }
        }
        match scenario {
            PackageCase::RecipeFailure => assert_eq!(
                records[5],
                "event=end phase=artifacts_collect source=ubs-worker format=rpm provider=kubernetes status=ok duration_ms=2000 exit_code=0"
            ),
            PackageCase::TransferOom => assert_eq!(
                records[5],
                "event=end phase=artifacts_collect source=ubs-worker format=rpm provider=kubernetes status=failed"
            ),
            _ => {}
        }
        let transfer_complete = matches!(
            scenario,
            PackageCase::RecipeFailure | PackageCase::TransferOom
        );
        assert_eq!(
            records.len(),
            4 + usize::from(transfer) + usize::from(transfer_complete)
        );
        api.assert_clean();
        let state = api.state();
        assert_eq!(state.upload_projected, transfer);
        assert_eq!(state.creates, 1);
        if matches!(scenario, PackageCase::FetchExit) {
            assert!(state.log_requests.is_empty());
        } else {
            assert_eq!(state.log_requests, [(1, true), (2, false)]);
        }
    }
    Ok(())
}

fn yocto_task() -> YoctoTask {
    YoctoTask {
        check_policy: Some(ubs_proto::worker::v1::YoctoCheckPolicy {
            project_enabled: Some(true),
            overrides: Vec::new(),
        }),
        mode: YoctoMode::Batch.into(),
        plan_id: 7,
        units: vec!["hello".into()],
        execution: Some(YoctoExecution {
            release: YoctoRelease::Scarthgap.into(),
            executor_image: format!("sha256:{}", "2".repeat(64)),
            context_digest: "a".repeat(64),
            bitbake: Some(YoctoBitbakeSnapshot {
                project: "Tools:BitBake".into(),
                commit: "b".repeat(40),
                snapshot_id: 3,
                storage_url: "https://storage.example.invalid/shards".into(),
                ..Default::default()
            }),
            machine: "qemux86-64".into(),
            distro: "nodistro".into(),
            targets: vec!["hello:compile".into()],
            domain_chain: vec![1],
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn yocto_succeeded_pod() -> Value {
    let completed = |name: &str| {
        let mut container = terminated(name, 0);
        let state = &mut container["state"]["terminated"];
        state["startedAt"] = json!("2026-12-31T11:59:59Z");
        state["finishedAt"] = json!("2026-12-31T12:00:00Z");
        container
    };
    json!({
        "phase":"Succeeded",
        "initContainerStatuses":[completed("fetch"), completed("build")],
        "containerStatuses":[completed("transfer")]
    })
}

fn yocto_building_pod() -> Value {
    json!({
        "phase":"Running",
        "initContainerStatuses":[terminated("fetch", 0), {"name":"build","state":{"running":{}}}]
    })
}

async fn wait_for_yocto_log(path: &Path, expected: &[u8]) -> Result<()> {
    loop {
        let bytes = tokio::fs::read(path).await?;
        let bytes = yocto_build_suffix(&bytes);
        if bytes == expected {
            return Ok(());
        }
        assert!(
            expected.starts_with(bytes),
            "unexpected live log: {bytes:?}, expected {expected:?}"
        );
        time::sleep(Duration::from_millis(5)).await;
    }
}

fn yocto_build_suffix(log: &[u8]) -> &[u8] {
    if !log.starts_with(b"\n") {
        return log;
    }
    let marker = b"[ubs-phase] event=end phase=inputs_fetch ";
    log.windows(marker.len())
        .position(|window| window == marker)
        .and_then(|start| {
            log[start..]
                .iter()
                .position(|&byte| byte == b'\n')
                .map(|end| &log[start + end + 1..])
        })
        .unwrap_or_default()
}

fn yocto_receipt_frame() -> Result<(Vec<u8>, Vec<u8>)> {
    let output = YoctoBuildOutput {
        schema_version: 1,
        units: vec![YoctoUnitResult {
            unit: "hello".into(),
            status: Some(yocto_unit_result::Status::Failed(YoctoFailed {
                details: Some("compile error".into()),
                ..Default::default()
            })),
        }],
        ..Default::default()
    }
    .encode_to_vec();
    let mut frame = Vec::new();
    YoctoManifest {
        outcome: JobOutcome::Failed.into(),
        output: output.clone(),
        files: ["meta", "logfile"]
            .into_iter()
            .map(|name| ResultFile {
                name: name.into(),
                size: 100,
                sha256: "a".repeat(64),
                md5: "b".repeat(32),
            })
            .collect(),
    }
    .write_frame(&mut frame)?;
    Ok((frame, output))
}

async fn yocto_fixture(api: &Api, root: &Path) -> Result<(slot::Job, slot::Handle, YoctoPayload)> {
    let config = api.worker_config(root)?;
    let cfg = config.kubernetes().context("Kubernetes settings")?;
    let controller = api.controller(cfg, root).await?;
    let task = yocto_task();
    let assign = AssignJob {
        yocto_task: Some(task.clone()),
        ..assignment()
    };
    controller.initialize(SLOT, &assign)?;
    let payload = YoctoPayload {
        task: task.encode_to_vec(),
        request: b"{}".to_vec(),
        trusted_origins: vec!["https://storage.example.invalid".into()],
        storage_ca: None,
        cachestore_ca: None,
        cachestore_url: "https://storage.example.invalid/cache".into(),
        disk_bytes: 1024 * MIB,
        log_bytes: MIB,
        unit_log_bytes: MIB,
        cache_object_bytes: MIB,
        input_bytes: cfg.input_bytes(),
        output_bytes: cfg.output_bytes(),
        job_id: assign.job_id,
        attempt: assign.attempt,
    };
    let runtime = Arc::new(Runtime {
        yocto: None,
        plane: config.plane()?,
        gateway: Gateway::new(&config).await?,
        cache: BinaryCache::open(&config.cache).await?,
        resources: resources::Resources::fixture(ResourceVector::default()),
        cgroups: None,
        native_kvm: None,
        ready: watch::channel(false).0,
        kube: Some(controller),
        podman: None,
        config,
    });
    let (job, handle) = slot::Job::kube_fixture(
        runtime,
        SLOT,
        assign,
        CapabilityToken::try_from(CAPABILITY.to_owned())?,
    );
    Ok((job, handle, payload))
}

#[tokio::test]
async fn yocto_flushes_raw_follow_chunks_to_the_exact_remaining_cap() -> Result<()> {
    let api = Api::start().await?;
    let root = tempfile::tempdir()?;
    let (job, handle, mut payload) = yocto_fixture(&api, root.path()).await?;
    let path = job.root.join(".build.log");
    let expected = b"existing\nsame\nsame\npart\xff";
    fs::write(&path, b"existing\n")?;
    payload.log_bytes = expected.len() as u64;
    let mut logs = YoctoLogs::new(&path, Ok(b"same\nsame\npart\xffextra bytes"));
    let follow = logs.follow();
    {
        let mut cluster = api.state();
        cluster.pod_status = Some(yocto_building_pod());
        cluster.yocto_logs = Some(logs);
    }
    let controller = job.runtime.kube.as_ref().context("controller")?;
    let (events, mut received) = mpsc::unbounded_channel();
    let execute = controller.execute_yocto_with_clock(
        &job,
        &payload,
        YOCTO_IMAGE,
        &events,
        Instant::now,
        Duration::from_millis(10),
    );
    let produce = async {
        assert!(matches!(
            received.recv().await,
            Some(slot::Event::Started(..))
        ));
        follow.send(Bytes::from_static(b"same\nsa")).await?;
        wait_for_yocto_log(&path, b"existing\nsame\nsa").await?;
        follow
            .send(Bytes::from_static(b"me\npart\xffextra bytes"))
            .await?;
        wait_for_yocto_log(&path, expected).await?;
        assert_eq!(
            api.state().jobs.len(),
            1,
            "raw bytes must be visible while running"
        );
        handle.stop(CancelMode::Discard);
        Ok::<(), anyhow::Error>(())
    };
    let (result, produced) = timeout(Duration::from_secs(5), async {
        tokio::join!(execute, produce)
    })
    .await?;
    produced?;
    assert!(matches!(result, YoctoCompletion::Discard), "{result:?}");
    assert_eq!(fs::read(&path)?.as_slice(), expected.as_slice());
    let cluster = api.state();
    let logs = cluster.yocto_logs.as_ref().context("raw log fixture")?;
    assert_eq!(logs.requests.first(), Some(&true));
    assert_eq!(logs.at_delete.as_deref(), Some(expected.as_slice()));
    drop(cluster);
    api.assert_clean();
    Ok(())
}

#[tokio::test]
async fn yocto_reconciles_follow_replay_and_preserves_written_bytes_on_rotation() -> Result<()> {
    for rotated in [false, true] {
        let api = Api::start().await?;
        let root = tempfile::tempdir()?;
        let (job, handle, payload) = yocto_fixture(&api, root.path()).await?;
        let path = job.root.join(".build.log");
        let initial = b"same\nsame\n";
        let (snapshot, expected): (&[u8], &[u8]) = if rotated {
            (b"same\nlost\nrotated tail\n", initial)
        } else {
            let complete = b"same\nsame\nsame\nnext\xfftail\n";
            (complete, complete)
        };
        let mut logs = YoctoLogs::new(&path, Ok(snapshot));
        let first = logs.follow();
        let second = logs.follow();
        {
            let mut cluster = api.state();
            cluster.pod_status = Some(yocto_building_pod());
            cluster.yocto_logs = Some(logs);
        }
        let controller = job.runtime.kube.as_ref().context("controller")?;
        let (events, _received) = mpsc::unbounded_channel();
        let execute = controller.execute_yocto_with_clock(
            &job,
            &payload,
            YOCTO_IMAGE,
            &events,
            Instant::now,
            Duration::from_millis(10),
        );
        let produce = async {
            first.send(Bytes::from_static(initial)).await?;
            wait_for_yocto_log(&path, initial).await?;
            drop(first);
            // Split the replay differently from the original stream, including
            // a matching initial line before the potential mismatch.
            second.send(Bytes::from_static(b"same\n")).await?;
            if rotated {
                second
                    .send(Bytes::from_static(b"lost\nrotated tail\n"))
                    .await?;
                let polls = loop {
                    let polls = {
                        let cluster = api.state();
                        cluster
                            .yocto_logs
                            .as_ref()
                            .filter(|logs| logs.requests.starts_with(&[true, true]))
                            .map(|_| cluster.polls)
                    };
                    if let Some(polls) = polls {
                        break polls;
                    }
                    time::sleep(Duration::from_millis(5)).await;
                };
                // Leave the mismatching reply available across observation
                // ticks before initiating the final snapshot.
                while api.state().polls < polls + 2 {
                    time::sleep(Duration::from_millis(5)).await;
                }
            } else {
                second.send(Bytes::from_static(b"sa")).await?;
                second
                    .send(Bytes::from_static(b"me\nsame\nnext\xff"))
                    .await?;
                wait_for_yocto_log(&path, b"same\nsame\nsame\nnext\xff").await?;
            }
            handle.stop(CancelMode::Discard);
            Ok::<(), anyhow::Error>(())
        };
        let (result, produced) = timeout(Duration::from_secs(5), async {
            tokio::join!(execute, produce)
        })
        .await?;
        produced?;
        assert!(matches!(result, YoctoCompletion::Discard), "{result:?}");
        assert_eq!(
            yocto_build_suffix(&fs::read(&path)?),
            expected,
            "rotation: {rotated}"
        );
        let cluster = api.state();
        let logs = cluster.yocto_logs.as_ref().context("raw log fixture")?;
        assert!(logs.requests.starts_with(&[true, true]));
        assert_eq!(logs.requests.last(), Some(&false));
        assert_eq!(
            logs.at_delete.as_deref().map(yocto_build_suffix),
            Some(expected)
        );
        drop(cluster);
        api.assert_clean();
    }
    Ok(())
}

#[tokio::test]
async fn yocto_first_observation_terminal_snapshots_without_following() -> Result<()> {
    for snapshot in [Ok(FINAL_LOG), Err(StatusCode::SERVICE_UNAVAILABLE)] {
        let api = Api::start().await?;
        let root = tempfile::tempdir()?;
        let (job, _handle, payload) = yocto_fixture(&api, root.path()).await?;
        let path = job.root.join(".build.log");
        let (frame, output) = yocto_receipt_frame()?;
        {
            let mut cluster = api.state();
            cluster.pod_status = Some(yocto_succeeded_pod());
            cluster.yocto_receipt = Some(frame);
            cluster.yocto_logs = Some(YoctoLogs::new(&path, snapshot));
        }
        let controller = job.runtime.kube.as_ref().context("controller")?;
        let (events, _received) = mpsc::unbounded_channel();
        let result = timeout(
            Duration::from_secs(5),
            controller.execute_yocto_with_clock(
                &job,
                &payload,
                YOCTO_IMAGE,
                &events,
                Instant::now,
                Duration::from_millis(10),
            ),
        )
        .await?;
        let YoctoCompletion::Report {
            outcome: JobOutcome::Failed,
            receipt: Some(receipt),
            telemetry: None,
        } = result
        else {
            anyhow::bail!("build log snapshot changed the receipt or outcome: {result:?}");
        };
        assert_eq!(receipt.output, output);
        let cluster = api.state();
        let logs = cluster.yocto_logs.as_ref().context("raw log fixture")?;
        assert_eq!(logs.requests, [false]);
        let at_delete = logs
            .at_delete
            .as_deref()
            .context("log observed at deletion")?;
        assert_eq!(
            at_delete
                .windows(FINAL_LOG.len())
                .any(|bytes| bytes == FINAL_LOG),
            snapshot.is_ok()
        );
        let text = String::from_utf8_lossy(at_delete);
        let find = |marker: &str| {
            text.find(marker)
                .with_context(|| format!("missing {marker}"))
        };
        let provider = find(
            "event=end phase=provider_prepare source=ubs-worker format=yocto provider=kubernetes status=ok",
        )?;
        let fetch = find(
            "event=end phase=inputs_fetch source=ubs-worker format=yocto provider=kubernetes status=ok duration_ms=1000 exit_code=0",
        )?;
        let transfer_start = find("event=start phase=artifacts_collect")?;
        let transfer = find(
            "event=end phase=artifacts_collect source=ubs-worker format=yocto provider=kubernetes status=ok duration_ms=1000 exit_code=0",
        )?;
        assert!(provider < fetch && fetch < transfer_start && transfer_start < transfer);
        if snapshot.is_ok() {
            let build = find("final build bytes")?;
            assert!(fetch < build && build < transfer_start);
        }
        drop(cluster);
        api.assert_clean();
    }
    Ok(())
}

#[tokio::test]
async fn yocto_finalizes_build_log_on_local_deadline_api_deadline_and_eviction() -> Result<()> {
    enum Stop {
        LocalDeadline,
        ApiDeadline,
        Eviction,
    }
    for stop in [Stop::LocalDeadline, Stop::ApiDeadline, Stop::Eviction] {
        let api = Api::start().await?;
        let root = tempfile::tempdir()?;
        let (job, _handle, payload) = yocto_fixture(&api, root.path()).await?;
        let path = job.root.join(".build.log");
        let mut logs = YoctoLogs::new(&path, Ok(b"build running\nlast pod bytes \xff\n"));
        let follow = logs.follow();
        {
            let mut cluster = api.state();
            cluster.pod_status = Some(yocto_building_pod());
            cluster.yocto_logs = Some(logs);
        }
        let controller = job.runtime.kube.as_ref().context("controller")?;
        let (events, _received) = mpsc::unbounded_channel();
        let began = Instant::now();
        let local_deadline = AtomicBool::new(false);
        let execute = controller.execute_yocto_with_clock(
            &job,
            &payload,
            YOCTO_IMAGE,
            &events,
            || {
                if local_deadline.load(Ordering::Relaxed) {
                    began + job.runtime.config.build.timeout
                } else {
                    began
                }
            },
            Duration::from_millis(10),
        );
        let trigger = async {
            follow.send(Bytes::from_static(LIVE_LOG)).await?;
            wait_for_yocto_log(&path, LIVE_LOG).await?;
            match stop {
                Stop::LocalDeadline => local_deadline.store(true, Ordering::Relaxed),
                Stop::ApiDeadline => api.state().job_deadline_exceeded = true,
                Stop::Eviction => {
                    api.state().pod_status = Some(json!({
                        "phase":"Failed","reason":"Evicted",
                        "message":"Usage of EmptyDir volume \"work\" exceeds the limit \"1Gi\"."
                    }));
                }
            }
            Ok::<(), anyhow::Error>(())
        };
        let (result, triggered) = timeout(Duration::from_secs(5), async {
            tokio::join!(execute, trigger)
        })
        .await?;
        triggered?;
        let YoctoCompletion::Report {
            outcome: JobOutcome::Failed,
            receipt: None,
            telemetry,
        } = result
        else {
            anyhow::bail!("unexpected terminal Yocto outcome: {result:?}");
        };
        assert_eq!(
            telemetry
                .as_deref()
                .and_then(|sample| sample.disk_evictions),
            matches!(stop, Stop::Eviction).then_some(1)
        );
        let cluster = api.state();
        let logs = cluster.yocto_logs.as_ref().context("raw log fixture")?;
        assert_eq!(logs.requests, [true, false]);
        let at_delete = logs
            .at_delete
            .as_deref()
            .context("log observed at deletion")?;
        let tail = b"last pod bytes \xff\n";
        assert!(yocto_build_suffix(at_delete).starts_with(LIVE_LOG));
        assert!(at_delete.windows(tail.len()).any(|bytes| bytes == tail));
        let reason = if matches!(stop, Stop::Eviction) {
            "evicted for exceeding its ephemeral storage budget"
        } else {
            "build timed out"
        };
        assert!(
            at_delete
                .windows(reason.len())
                .any(|bytes| bytes == reason.as_bytes())
        );
        drop(cluster);
        api.assert_clean();
    }
    Ok(())
}

#[tokio::test]
async fn yocto_receipt_requires_complete_transfer_and_confirmed_cleanup() -> Result<()> {
    let (frame, output) = yocto_receipt_frame()?;
    for (status, log, fail_cleanup, expect_receipt, reason) in [
        (
            yocto_succeeded_pod(),
            frame.clone(),
            false,
            true,
            "reported failed units",
        ),
        (
            yocto_succeeded_pod(),
            b"truncated receipt\n".to_vec(),
            false,
            false,
            "malformed",
        ),
        (
            yocto_succeeded_pod(),
            frame.clone(),
            true,
            false,
            "cleanup was not confirmed",
        ),
        (
            json!({"phase":"Failed","initContainerStatuses":[terminated("fetch", 0),terminated("build", 0)],
            "containerStatuses":[terminated("transfer", 1)]}),
            frame.clone(),
            false,
            false,
            "transfer phase failed",
        ),
        (
            json!({"phase":"Failed","initContainerStatuses":[terminated("fetch", 0),terminated("build", 0)],
            "containerStatuses":[terminated("transfer", crate::pod::YOCTO_MALFORMED_REPORT_EXIT_CODE)]}),
            frame.clone(),
            false,
            false,
            "rejected a malformed build report",
        ),
    ] {
        let api = Api::start().await?;
        {
            let mut cluster = api.state();
            cluster.pod_status = Some(status);
            cluster.yocto_receipt = Some(log);
            cluster.fail_delete = fail_cleanup;
            cluster.yocto_wait_for_upload = expect_receipt;
        }
        let root = tempfile::tempdir()?;
        let (job, _handle, payload) = yocto_fixture(&api, root.path()).await?;
        let controller = job.runtime.kube.as_ref().context("controller")?;
        let (events, _received) = mpsc::unbounded_channel();
        let execute = controller.execute_yocto(&job, &payload, YOCTO_IMAGE, &events);
        let result = timeout(Duration::from_secs(5), execute).await?;
        if fail_cleanup {
            assert!(
                matches!(result, YoctoCompletion::Quarantined(_)),
                "{result:?}"
            );
            assert!(job.root.join(state::QUARANTINE).exists());
            assert!(controller.forget(SLOT).is_err());
            api.state().fail_delete = false;
        } else {
            if expect_receipt {
                let YoctoCompletion::Report {
                    outcome: JobOutcome::Failed,
                    receipt: Some(receipt),
                    telemetry: None,
                } = result
                else {
                    anyhow::bail!("a valid failed outcome must be publishable: {result:?}");
                };
                assert_eq!(receipt.output, output);
                assert_eq!(receipt.outcome, i32::from(JobOutcome::Failed));
                assert_eq!(
                    receipt
                        .files
                        .iter()
                        .map(|file| file.name.as_str())
                        .collect::<Vec<_>>(),
                    ["meta", "logfile"]
                );
                assert!(
                    controller
                        .can_resume(SLOT, job.id, job.attempt, assignment().lease_id)
                        .await?,
                    "same-incarnation reconnect must allow commit after cleanup"
                );
            } else {
                assert!(
                    matches!(
                        result,
                        YoctoCompletion::Report {
                            outcome: JobOutcome::Badhost,
                            receipt: None,
                            telemetry: None,
                        }
                    ),
                    "{result:?}"
                );
            }
            api.assert_clean();
        }
        assert!(
            fs::read_to_string(job.root.join(".build.log"))?.contains(reason),
            "{reason}"
        );
        assert!(
            !job.root.join(state::RESULT).exists(),
            "Yocto receipts are never persisted"
        );
        assert!(controller.recover().await?.is_empty());
        assert!(!job.root.exists());
        api.assert_clean();
    }
    Ok(())
}

#[tokio::test]
async fn yocto_reports_build_oom_and_disk_eviction_telemetry() -> Result<()> {
    for (status, oom_kills, disk_evictions) in [
        (
            json!({"phase":"Failed","initContainerStatuses":[{"name":"build","state":{"terminated":{
                "reason":"OOMKilled","exitCode":137
            }}}]}),
            Some(1),
            None,
        ),
        (
            json!({"phase":"Failed","reason":"Evicted",
            "message":"Usage of EmptyDir volume \"work\" exceeds the limit \"1Gi\"."}),
            None,
            Some(1),
        ),
    ] {
        let api = Api::start().await?;
        api.state().pod_status = Some(status);
        let root = tempfile::tempdir()?;
        let (job, _handle, payload) = yocto_fixture(&api, root.path()).await?;
        let controller = job.runtime.kube.as_ref().context("controller")?;
        let (events, _received) = mpsc::unbounded_channel();
        let result = timeout(
            Duration::from_secs(5),
            controller.execute_yocto(&job, &payload, YOCTO_IMAGE, &events),
        )
        .await?;
        let YoctoCompletion::Report {
            outcome: JobOutcome::Failed,
            receipt: None,
            telemetry: Some(sample),
        } = result
        else {
            anyhow::bail!("expected failed Yocto build with resource telemetry: {result:?}");
        };
        assert_eq!(
            (sample.oom_kills, sample.disk_evictions),
            (oom_kills, disk_evictions)
        );
        api.assert_clean();
    }
    Ok(())
}

#[tokio::test]
async fn yocto_maps_scheduling_node_pull_and_phase_failures() -> Result<()> {
    use crate::pod::{PHASE_BADHOST_EXIT_CODE, PHASE_FAILED_EXIT_CODE, PHASE_FENCED_EXIT_CODE};
    let unschedulable = json!({"phase":"Pending","conditions":[
        {"type":"PodScheduled","status":"False","reason":"Unschedulable"}
    ]});
    for (status, outcome) in [
        (unschedulable.clone(), None),
        (
            json!({"phase":"Failed","reason":"NodeLost"}),
            Some(JobOutcome::Badhost),
        ),
        (
            json!({"phase":"Pending","initContainerStatuses":[{"name":"build","state":{"waiting":{
                "reason":"ImagePullBackOff"
            }}}]}),
            Some(JobOutcome::Badhost),
        ),
        (
            json!({"phase":"Failed","initContainerStatuses":[terminated("fetch", PHASE_BADHOST_EXIT_CODE)]}),
            Some(JobOutcome::Badhost),
        ),
        (
            json!({"phase":"Failed","containerStatuses":[terminated("transfer", PHASE_BADHOST_EXIT_CODE)]}),
            Some(JobOutcome::Badhost),
        ),
        (
            json!({"phase":"Failed","initContainerStatuses":[terminated("fetch", PHASE_FAILED_EXIT_CODE)]}),
            Some(JobOutcome::Failed),
        ),
        (
            json!({"phase":"Failed","reason":"NodeLost","containerStatuses":[terminated("transfer", PHASE_FENCED_EXIT_CODE)]}),
            None,
        ),
    ] {
        let api = Api::start().await?;
        {
            let mut cluster = api.state();
            if status == unschedulable {
                cluster.pod_patch = json!({"nodeName": null});
            }
            cluster.pod_status = Some(status.clone());
        }
        let root = tempfile::tempdir()?;
        let (job, _handle, payload) = yocto_fixture(&api, root.path()).await?;
        let controller = job.runtime.kube.as_ref().context("controller")?;
        let (events, mut received) = mpsc::unbounded_channel();
        let began = Instant::now();
        let result = timeout(
            Duration::from_secs(5),
            controller.execute_yocto_with_clock(
                &job,
                &payload,
                YOCTO_IMAGE,
                &events,
                || began + Duration::from_secs(api.state().polls as u64 * 600),
                Duration::from_millis(10),
            ),
        )
        .await?;
        match result {
            YoctoCompletion::Unschedulable if status == unschedulable => {
                assert!(
                    received.try_recv().is_err(),
                    "an unscheduled build must not emit Started"
                );
            }
            YoctoCompletion::Discard if outcome.is_none() && status != unschedulable => {}
            YoctoCompletion::Report {
                outcome: actual,
                receipt: None,
                telemetry: None,
            } => {
                assert_eq!(Some(actual), outcome, "{status}");
            }
            _ => anyhow::bail!("unexpected Yocto completion for {status}: {result:?}"),
        }
        api.assert_clean();
    }
    Ok(())
}

#[tokio::test]
async fn yocto_cancellation_never_returns_a_receipt() -> Result<()> {
    for (mode, outcome) in [
        (CancelMode::Discard, None),
        (CancelMode::Kill, Some(JobOutcome::Failed)),
        (CancelMode::Badhost, Some(JobOutcome::Badhost)),
    ] {
        let api = Api::start().await?;
        let root = tempfile::tempdir()?;
        let (job, handle, payload) = yocto_fixture(&api, root.path()).await?;
        let path = job.root.join(".build.log");
        let mut logs = YoctoLogs::new(&path, Ok(FINAL_LOG));
        let _quiet = logs.follow();
        {
            let mut cluster = api.state();
            cluster.pod_status = Some(yocto_building_pod());
            cluster.yocto_logs = Some(logs);
        }
        let controller = job.runtime.kube.as_ref().context("controller")?;
        let (events, mut received) = mpsc::unbounded_channel();
        let stop = async {
            assert!(matches!(
                received.recv().await,
                Some(slot::Event::Started(..))
            ));
            loop {
                if api
                    .state()
                    .yocto_logs
                    .as_ref()
                    .is_some_and(|logs| logs.requests.contains(&true))
                {
                    break;
                }
                time::sleep(Duration::from_millis(5)).await;
            }
            handle.stop(mode);
        };
        let result = timeout(Duration::from_secs(5), async {
            tokio::join!(
                controller.execute_yocto_with_clock(
                    &job,
                    &payload,
                    YOCTO_IMAGE,
                    &events,
                    Instant::now,
                    Duration::from_millis(10),
                ),
                stop
            )
            .0
        })
        .await?;
        match result {
            YoctoCompletion::Discard if outcome.is_none() => {}
            YoctoCompletion::Report {
                outcome: actual,
                receipt: None,
                telemetry: None,
            } => {
                assert_eq!(Some(actual), outcome);
            }
            _ => anyhow::bail!("unexpected Yocto cancellation for {mode:?}: {result:?}"),
        }
        let cluster = api.state();
        let logs = cluster.yocto_logs.as_ref().context("raw log fixture")?;
        assert_eq!(logs.requests, [true, false]);
        assert_eq!(
            logs.at_delete.as_deref().map(yocto_build_suffix),
            Some(FINAL_LOG)
        );
        drop(cluster);
        api.assert_clean();
    }
    Ok(())
}

#[tokio::test]
async fn yocto_observes_while_disconnected_but_never_projects_or_reports_until_resumed()
-> Result<()> {
    for resume in [true, false] {
        let api = Api::start().await?;
        {
            let mut cluster = api.state();
            cluster.pod_status = Some(json!({"phase":"Running","initContainerStatuses":[
                {"name":"fetch","state":{"running":{}}}
            ]}));
            cluster.yocto_receipt = Some(yocto_receipt_frame()?.0);
        }
        let root = tempfile::tempdir()?;
        let (job, handle, payload) = yocto_fixture(&api, root.path()).await?;
        let controller = job.runtime.kube.as_ref().context("controller")?;
        let connection = job.current_lease().context("initial fixture lease")?;
        let (events, mut received) = mpsc::unbounded_channel();
        let execute = controller.execute_yocto_with_clock(
            &job,
            &payload,
            YOCTO_IMAGE,
            &events,
            Instant::now,
            Duration::from_millis(10),
        );
        tokio::pin!(execute);
        let control = async {
            assert!(matches!(
                received.recv().await,
                Some(slot::Event::Started(..))
            ));
            handle.disconnect();
            let polls = {
                let mut cluster = api.state();
                cluster.pod_status = Some(json!({"phase":"Running",
                    "initContainerStatuses":[terminated("fetch", 0), terminated("build", 0)],
                    "containerStatuses":[{"name":"transfer","state":{"running":{}}}]
                }));
                cluster.polls
            };
            loop {
                {
                    let cluster = api.state();
                    if cluster.polls >= polls + 2 {
                        assert_eq!(cluster.jobs.len(), 1, "disconnect is not lease loss");
                        assert!(
                            !cluster.upload_projected,
                            "no ticket may be projected while disconnected"
                        );
                        break;
                    }
                }
                time::sleep(Duration::from_millis(10)).await;
            }
            // Simulate transfer completing with previously authorized staging.
            api.state().pod_status = Some(yocto_succeeded_pod());
            loop {
                if controller
                    .can_resume(SLOT, job.id, job.attempt, connection.id)
                    .await?
                    && state::JobIdentity::load(&job.root)?.is_some_and(|identity| identity.removed)
                {
                    break;
                }
                time::sleep(Duration::from_millis(10)).await;
            }
            api.assert_clean();
            if resume {
                handle.resume(
                    connection,
                    CapabilityToken::try_from(CAPABILITY.to_owned())?,
                );
            } else {
                handle.stop(CancelMode::Discard);
            }
            Ok::<(), anyhow::Error>(())
        };
        let result = timeout(Duration::from_secs(5), async {
            tokio::select! {
                biased;
                result = &mut execute => anyhow::bail!("completed without a live lease: {result:?}"),
                result = control => result?,
            }
            Ok(execute.await)
        }).await??;
        if resume {
            assert!(
                matches!(
                    result,
                    YoctoCompletion::Report {
                        outcome: JobOutcome::Failed,
                        receipt: Some(_),
                        telemetry: None,
                    }
                ),
                "{result:?}"
            );
        } else {
            assert!(matches!(result, YoctoCompletion::Discard), "{result:?}");
        }
        assert_eq!(api.state().creates, 1);
    }
    Ok(())
}

#[tokio::test]
async fn yocto_discards_and_cleans_up_when_disconnected_lease_expires() -> Result<()> {
    let api = Api::start().await?;
    api.state().pod_status = Some(json!({"phase":"Running",
        "initContainerStatuses":[{"name":"fetch","state":{"running":{}}}]
    }));
    let root = tempfile::tempdir()?;
    let (job, handle, payload) = yocto_fixture(&api, root.path()).await?;
    let controller = job.runtime.kube.as_ref().context("controller")?;
    let deadline = Instant::now() + Duration::from_secs(1);
    handle.resume(
        slot::LeaseConnection {
            id: assignment().lease_id,
            deadline,
        },
        CapabilityToken::try_from(CAPABILITY.to_owned())?,
    );
    let (events, mut received) = mpsc::unbounded_channel();
    let execute = controller.execute_yocto_with_clock(
        &job,
        &payload,
        YOCTO_IMAGE,
        &events,
        Instant::now,
        Duration::from_millis(10),
    );
    let disconnect = async {
        assert!(matches!(
            received.recv().await,
            Some(slot::Event::Started(..))
        ));
        handle.disconnect();
    };
    let result = timeout(Duration::from_secs(5), async {
        tokio::join!(execute, disconnect).0
    })
    .await?;
    assert!(Instant::now() >= deadline);
    assert!(matches!(result, YoctoCompletion::Discard), "{result:?}");
    api.assert_clean();
    Ok(())
}

#[tokio::test]
async fn yocto_resumes_during_foreground_cleanup_without_publishing_early() -> Result<()> {
    let api = Api::start().await?;
    {
        let mut cluster = api.state();
        cluster.pod_status = Some(yocto_succeeded_pod());
        cluster.yocto_receipt = Some(yocto_receipt_frame()?.0);
        cluster.yocto_hold_cleanup = true;
    }
    let root = tempfile::tempdir()?;
    let (job, handle, payload) = yocto_fixture(&api, root.path()).await?;
    let controller = job.runtime.kube.as_ref().context("controller")?;
    let connection = job.current_lease().context("initial fixture lease")?;
    let (events, mut received) = mpsc::unbounded_channel();
    let execute = controller.execute_yocto(&job, &payload, YOCTO_IMAGE, &events);
    tokio::pin!(execute);
    let control = async {
        assert!(matches!(
            received.recv().await,
            Some(slot::Event::Started(..))
        ));
        handle.disconnect();
        while api.state().yocto_cleanup_checks == 0 {
            time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            controller
                .can_resume(SLOT, job.id, job.attempt, connection.id)
                .await?
        );
        handle.resume(
            connection,
            CapabilityToken::try_from(CAPABILITY.to_owned())?,
        );
        while api.state().yocto_cleanup_checks < 2 {
            time::sleep(Duration::from_millis(10)).await;
        }
        api.state().yocto_hold_cleanup = false;
        Ok::<(), anyhow::Error>(())
    };
    let result = timeout(Duration::from_secs(5), async {
        tokio::select! {
            biased;
            result = &mut execute => anyhow::bail!("published before dependent cleanup: {result:?}"),
            result = control => result?,
        }
        Ok(execute.await)
    }).await??;
    assert!(
        matches!(
            result,
            YoctoCompletion::Report {
                outcome: JobOutcome::Failed,
                receipt: Some(_),
                telemetry: None,
            }
        ),
        "{result:?}"
    );
    api.assert_clean();
    Ok(())
}

#[tokio::test]
async fn yocto_never_publishes_the_receipt_of_a_replaced_pod() -> Result<()> {
    let api = Api::start().await?;
    {
        let mut cluster = api.state();
        cluster.pod_status = Some(yocto_succeeded_pod());
        cluster.yocto_receipt = Some(yocto_receipt_frame()?.0);
        cluster.yocto_replace_pod_on_receipt = true;
    }
    let root = tempfile::tempdir()?;
    let (job, _handle, payload) = yocto_fixture(&api, root.path()).await?;
    let controller = job.runtime.kube.as_ref().context("controller")?;
    let (events, _received) = mpsc::unbounded_channel();
    let result = timeout(
        Duration::from_secs(5),
        controller.execute_yocto(&job, &payload, YOCTO_IMAGE, &events),
    )
    .await?;
    assert!(
        matches!(
            result,
            YoctoCompletion::Report {
                outcome: JobOutcome::Badhost,
                receipt: None,
                telemetry: None,
            }
        ),
        "{result:?}"
    );
    api.assert_clean();
    Ok(())
}

struct YoctoLogs {
    follow: VecDeque<mpsc::Receiver<Bytes>>,
    snapshot: Result<&'static [u8], StatusCode>,
    requests: Vec<bool>,
    local: PathBuf,
    at_delete: Option<Vec<u8>>,
}

impl YoctoLogs {
    fn new(local: &Path, snapshot: Result<&'static [u8], StatusCode>) -> Self {
        Self {
            follow: VecDeque::new(),
            snapshot,
            requests: Vec::new(),
            local: local.to_owned(),
            at_delete: None,
        }
    }

    fn follow(&mut self) -> mpsc::Sender<Bytes> {
        let (send, receive) = mpsc::channel(4);
        self.follow.push_back(receive);
        send
    }

    fn reply(&mut self, follow: bool) -> Response {
        self.requests.push(follow);
        if follow {
            return self.follow.pop_front().map_or_else(
                || StatusCode::SERVICE_UNAVAILABLE.into_response(),
                |receive| {
                    Body::from_stream(
                        ReceiverStream::new(receive).map(Ok::<_, std::convert::Infallible>),
                    )
                    .into_response()
                },
            );
        }
        match self.snapshot {
            Ok(bytes) => bytes.into_response(),
            Err(status) => status.into_response(),
        }
    }
}

#[derive(Default)]
struct Cluster {
    jobs: BTreeMap<String, Value>,
    companions: BTreeMap<String, Value>,
    runtime_class: Option<Value>,
    creates: usize,
    deleted: Vec<String>,
    lose_create_reply: bool,
    pod_status: Option<Value>,
    pod_uid: Option<String>,
    pod_job_uid: Option<String>,
    pod_patch: Value,
    package: Option<PackageCase>,
    yocto_logs: Option<YoctoLogs>,
    yocto_receipt: Option<Vec<u8>>,
    yocto_wait_for_upload: bool,
    yocto_replace_pod_on_receipt: bool,
    yocto_hold_cleanup: bool,
    yocto_cleanup_checks: usize,
    fail_delete: bool,
    job_deadline_exceeded: bool,
    polls: usize,
    upload_projected: bool,
    log_requests: Vec<(usize, bool)>,
}

struct Api {
    state: Arc<Mutex<Cluster>>,
    account: TempDir,
    address: SocketAddr,
    gateway: SocketAddr,
    task: JoinHandle<()>,
    gateway_task: JoinHandle<()>,
}

impl Api {
    async fn start() -> Result<Self> {
        // Discover a local non-loopback address without sending traffic: the
        // projected service-account client explicitly rejects loopback.
        let route = UdpSocket::bind("0.0.0.0:0")?;
        route.connect("192.0.2.1:9")?;
        let tcp = TcpListener::bind((route.local_addr()?.ip(), 0)).await?;
        let address = tcp.local_addr()?;
        let account = tempfile::tempdir()?;
        let mut ca = CertificateParams::default();
        ca.distinguished_name
            .push(DnType::CommonName, "UBS Kubernetes test CA");
        ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca.key_usages = vec![KeyUsagePurpose::KeyCertSign];
        let ca_key = KeyPair::generate()?;
        fs::write(
            account.path().join("ca.crt"),
            ca.self_signed(&ca_key)?.pem(),
        )?;
        fs::write(account.path().join("namespace"), "controller-system\n")?;
        fs::write(account.path().join("token"), TOKEN)?;
        let key = KeyPair::generate()?;
        let cert = CertificateParams::new(vec![address.ip().to_string()])?
            .signed_by(&key, &Issuer::new(ca, ca_key))?;
        #[expect(deprecated, reason = "Explicitly select the workspace's ring provider")]
        let provider = rustls::crypto::ring::default_provider();
        let _ = provider.clone().install_default();
        let tls = ServerConfig::builder_with_provider(provider.into())
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.der().clone()],
                PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
            )?;
        let listener = Https {
            tcp,
            tls: TlsAcceptor::from(Arc::new(tls)),
        };
        let grpc = TcpListener::bind((address.ip(), 0)).await?;
        let gateway = grpc.local_addr()?;
        let grpc_tls =
            ServerTlsConfig::new().identity(Identity::from_pem(cert.pem(), key.serialize_pem()));
        let mut server = Server::builder().tls_config(grpc_tls)?;
        let gateway_task = tokio::spawn(async move {
            server
                .add_service(
                    WorkerGatewayServer::new(ExecutionGateway)
                        .send_compressed(CompressionEncoding::Zstd)
                        .accept_compressed(CompressionEncoding::Zstd),
                )
                .serve_with_incoming(TcpListenerStream::new(grpc))
                .await
                .expect("serve fake worker gateway");
        });
        fs::OpenOptions::new()
            .mode(0o600)
            .write(true)
            .create_new(true)
            .open(account.path().join("secret"))?
            .write_all(SECRET.as_bytes())?;
        let state = Arc::new(Mutex::new(Cluster::default()));
        let issuer = format!("https://{address}/issuer");
        let app = Router::new()
            .route(
                "/issuer/.well-known/openid-configuration",
                axum::routing::get(move || async move {
                    Json(json!({"token_endpoint": format!("{issuer}/token"), "issuer": issuer}))
                }),
            )
            .route("/issuer/token", axum::routing::post(oidc_token))
            .fallback(request)
            .with_state(state.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("serve fake Kubernetes API");
        });
        Ok(Self {
            state,
            account,
            address,
            gateway,
            task,
            gateway_task,
        })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, Cluster> {
        self.state.lock().expect("fake Kubernetes state")
    }

    fn assert_clean(&self) {
        let state = self.state();
        assert!(state.jobs.is_empty(), "Job (and its Pod) still present");
        assert!(state.companions.is_empty(), "ConfigMap or Secret leaked");
    }

    async fn controller(&self, cfg: &Kubernetes, root: &Path) -> Result<Controller> {
        let client = Client::from_projected_account(self.address, self.account.path(), |ns| {
            ns != cfg.namespace
        })
        .await?;
        Controller::with_client(cfg, root.to_owned(), client).await
    }

    fn worker_config(&self, root: &Path) -> Result<WorkerConfig> {
        let ca = self.account.path().join("ca.crt");
        let config = json!({
            "worker": {"id": "test-controller", "pool": "test", "hostarch": "x86_64"},
            "gateway": {"url": format!("https://{}", self.gateway), "ca_file": ca},
            "oidc": {
                "issuer": format!("https://{}/issuer", self.address),
                "client_id": "test",
                "client_secret_file": self.account.path().join("secret"),
                "ca_file": ca
            },
            "storage": {"trusted_origins": ["https://storage.example.invalid"], "ca_file": ca},
            "build": {"root_dir": root.join("roots")},
            "cache": {"dir": root.join("cache")},
            "capacity": {"cpu_millis": 1000, "memory": "1GiB", "disk": "16GiB"},
            "provider": {
                "kind": "kubernetes",
                "kubernetes": {
                    "namespace": "ubs-builds",
                    "owner": "controller",
                    "apparmor_profile": "ubs-pod-build",
                    "storage_ip": "192.0.2.10",
                    "storage_hostname": "storage.example.invalid",
                    "node_selector": {"ubs.io.node-restriction.kubernetes.io/build": "true"}
                }
            },
            "workloads": {
                "package": {"formats": ["rpm"], "images": {"rpm": IMAGE}}
            }
        });
        let path = root.join("worker.yaml");
        fs::write(&path, serde_json::to_vec_pretty(&config)?)?;
        WorkerConfig::load(&path)
    }
}

impl Drop for Api {
    fn drop(&mut self) {
        self.task.abort();
        self.gateway_task.abort();
    }
}

struct Https {
    tcp: TcpListener,
    tls: TlsAcceptor,
}

impl Listener for Https {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            if let Ok((tcp, address)) = self.tcp.accept().await
                && let Ok(Ok(stream)) = timeout(Duration::from_secs(1), self.tls.accept(tcp)).await
            {
                return (stream, address);
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.tcp.local_addr()
    }
}

async fn oidc_token(headers: axum::http::HeaderMap, form: String) -> Response {
    let expected = format!("Basic {}", STANDARD.encode(format!("test:{SECRET}")));
    if headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        != Some(expected.as_str())
        || !url::form_urlencoded::parse(form.as_bytes())
            .any(|(key, value)| key == "grant_type" && value == "client_credentials")
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(json!({"access_token": ACCESS, "token_type": "Bearer", "expires_in": 120})).into_response()
}

struct ExecutionGateway;

fn authorized<T>(request: &RpcRequest<T>, id: u64, attempt: u32) -> bool {
    let meta = request.metadata();
    id == 41
        && attempt == 2
        && meta
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            == Some(ACCESS)
        && meta
            .get(CAPABILITY_METADATA_KEY)
            .and_then(|value| value.to_str().ok())
            == Some(CAPABILITY)
}

#[tonic::async_trait]
impl WorkerGateway for ExecutionGateway {
    type SessionStream = ReceiverStream<Result<SessionResponse, Status>>;

    async fn session(
        &self,
        _: RpcRequest<Streaming<SessionRequest>>,
    ) -> Result<RpcResponse<Self::SessionStream>, Status> {
        Err(Status::unimplemented(
            "controller does not initiate sessions directly",
        ))
    }

    async fn stream_log(
        &self,
        _: RpcRequest<Streaming<StreamLogRequest>>,
    ) -> Result<RpcResponse<StreamLogResponse>, Status> {
        Err(Status::unimplemented(
            "controller does not stream logs directly",
        ))
    }

    async fn resolve_inputs(
        &self,
        request: RpcRequest<ResolveInputsRequest>,
    ) -> Result<RpcResponse<ResolveInputsResponse>, Status> {
        if !authorized(
            &request,
            request.get_ref().job_id,
            request.get_ref().attempt,
        ) {
            return Err(Status::unauthenticated("unexpected input request identity"));
        }
        Ok(RpcResponse::new(ResolveInputsResponse::default()))
    }

    async fn begin_upload(
        &self,
        request: RpcRequest<BeginUploadRequest>,
    ) -> Result<RpcResponse<BeginUploadResponse>, Status> {
        if !authorized(
            &request,
            request.get_ref().job_id,
            request.get_ref().attempt,
        ) {
            return Err(Status::unauthenticated(
                "unexpected upload request identity",
            ));
        }
        Ok(RpcResponse::new(BeginUploadResponse {
            upload_url: "https://storage.example.invalid/upload".into(),
            expires_at: state::now() + 120,
            max_chunk_bytes: 4096,
        }))
    }

    async fn commit_result(
        &self,
        _: RpcRequest<CommitResultRequest>,
    ) -> Result<RpcResponse<CommitResultResponse>, Status> {
        Err(Status::unimplemented(
            "controller does not publish results directly",
        ))
    }
}

async fn request(State(state): State<Arc<Mutex<Cluster>>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    if parts
        .headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        != Some(TOKEN)
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let query = parts.uri.query().unwrap_or_default();
    let metadata_only = parts
        .headers
        .get(header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        == Some(METADATA_LIST);
    let selector = url::form_urlencoded::parse(query.as_bytes())
        .find(|(key, _)| key == "labelSelector")
        .map(|(_, selector)| selector);
    let mut body = if matches!(parts.method, Method::POST | Method::PATCH | Method::DELETE) {
        let Ok(bytes) = body::to_bytes(body, MIB as usize).await else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        let Ok(body) = serde_json::from_slice(&bytes) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        body
    } else {
        Value::Null
    };
    let mut cluster = state.lock().expect("fake Kubernetes state");
    match (parts.method, parts.uri.path()) {
        (Method::GET, "/version") => Json(json!({"major":"1","minor":"36+"})).into_response(),
        (Method::GET, path)
            if path.strip_prefix("/apis/node.k8s.io/v1/runtimeclasses/") == Some(RUNTIME_CLASS) =>
        {
            match &cluster.runtime_class {
                Some(class) => Json(class).into_response(),
                None => StatusCode::NOT_FOUND.into_response(),
            }
        }
        (Method::GET, JOBS) if selector.as_deref() == Some("ubs.build/owner=controller") => {
            let items: Vec<_> = cluster
                .jobs
                .values()
                .filter(|job| is_owned(job, "controller"))
                .collect();
            Json(json!({"kind":"JobList","items":items})).into_response()
        }
        (Method::POST, JOBS) => {
            let Ok(job_name) = name(&body).map(str::to_owned) else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            if cluster.jobs.contains_key(&job_name) {
                return StatusCode::CONFLICT.into_response();
            }
            cluster.creates += 1;
            body["metadata"]["uid"] = json!(format!("fixture-uid-{}", cluster.creates));
            let response = Json(&body).into_response();
            cluster.jobs.insert(job_name, body);
            if std::mem::take(&mut cluster.lose_create_reply) {
                StatusCode::SERVICE_UNAVAILABLE.into_response()
            } else {
                response
            }
        }
        (Method::GET, PODS) => {
            let Some(job) = selector
                .as_deref()
                .and_then(|value| value.strip_prefix("batch.kubernetes.io/job-name="))
                .and_then(|value| {
                    if metadata_only {
                        Some(value)
                    } else {
                        value.strip_suffix(",ubs.build/owner=controller")
                    }
                })
            else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            cluster.pod(job, metadata_only)
        }
        (Method::GET, path) if path.starts_with(PODS) && path.ends_with("/log") => {
            cluster.logs(query)
        }
        (method, path) if path.starts_with(MAPS) || path.starts_with(SECRETS) => {
            cluster.companion(method, path, body, metadata_only)
        }
        (method, path) => {
            let Some(job_name) = path
                .strip_prefix(JOBS)
                .and_then(|path| path.strip_prefix('/'))
            else {
                return StatusCode::METHOD_NOT_ALLOWED.into_response();
            };
            let Some(existing) = cluster.jobs.get(job_name) else {
                return StatusCode::NOT_FOUND.into_response();
            };
            match method {
                Method::GET if cluster.job_deadline_exceeded => {
                    let mut current = existing.clone();
                    current["status"] = json!({"conditions":[
                        {"type":"Failed","status":"True","reason":"DeadlineExceeded"}
                    ]});
                    Json(current).into_response()
                }
                Method::GET => Json(existing).into_response(),
                Method::DELETE if cluster.fail_delete => {
                    StatusCode::SERVICE_UNAVAILABLE.into_response()
                }
                Method::DELETE
                    if body["propagationPolicy"] == "Foreground"
                        && body["preconditions"]["uid"] == existing["metadata"]["uid"] =>
                {
                    let id = existing["metadata"]["uid"]
                        .as_str()
                        .expect("fixture UID")
                        .to_owned();
                    if let Some(logs) = &mut cluster.yocto_logs {
                        logs.at_delete =
                            Some(fs::read(&logs.local).expect("read log before deletion"));
                    }
                    cluster.deleted.push(id.clone());
                    cluster.jobs.remove(job_name);
                    cluster.companions.retain(|_, object| {
                        !has_owner(object, &id)
                            || object["metadata"]["ownerReferences"][0]["blockOwnerDeletion"]
                                != true
                    });
                    Json(json!({"status":"Success"})).into_response()
                }
                Method::DELETE => StatusCode::CONFLICT.into_response(),
                _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
            }
        }
    }
}

impl Cluster {
    fn pod(&mut self, job: &str, metadata_only: bool) -> Response {
        let kind = if metadata_only {
            "PartialObjectMetadataList"
        } else {
            "PodList"
        };
        let Some(object) = self.jobs.get(job) else {
            if metadata_only
                && self.yocto_hold_cleanup
                && let Some(owner) = self.deleted.last()
            {
                self.yocto_cleanup_checks += 1;
                return Json(json!({"kind":kind,"items":[{"metadata":{
                    "name": job, "uid":"fixture-pod",
                    "ownerReferences":[{"kind":"Job","uid":owner}]
                }}]}))
                .into_response();
            }
            return Json(json!({"kind":kind,"items":[]})).into_response();
        };
        self.polls += 1;
        let status = if let Some(package) = self.package {
            if !self.companions.contains_key(&format!("{MAPS}/{job}")) {
                return StatusCode::BAD_REQUEST.into_response();
            }
            let fetch = package_terminated("fetch", 0);
            match self.polls {
                1 if matches!(package, PackageCase::FetchExit) => json!({
                    "phase":"Failed", "initContainerStatuses":[package_terminated(
                        "fetch",
                        crate::pod::PHASE_FAILED_EXIT_CODE
                    )]
                }),
                1 => json!({
                    "phase":"Running", "initContainerStatuses":[fetch, {"name":"build","state":{"running":{}}}]
                }),
                _ if matches!(package, PackageCase::BuildExit | PackageCase::BuildOom) => {
                    let mut build = terminated("build", 137);
                    if matches!(package, PackageCase::BuildOom) {
                        build["state"]["terminated"]["reason"] = json!("OOMKilled");
                    } else {
                        build["state"]["terminated"]["message"] = json!("OOMKilled");
                    }
                    json!({"phase":"Failed", "initContainerStatuses":[fetch, build]})
                }
                2 | 3 => json!({
                    "phase":"Running", "initContainerStatuses":[fetch, terminated("build", 0)],
                    "containerStatuses":[{"name":"transfer","state":{"running":{}}}]
                }),
                _ if !self.upload_projected => return StatusCode::BAD_REQUEST.into_response(),
                _ if matches!(package, PackageCase::Fenced) => json!({
                    "phase":"Failed", "reason":"NodeLost",
                    "containerStatuses":[terminated("transfer", crate::pod::PHASE_FENCED_EXIT_CODE)]
                }),
                _ if matches!(package, PackageCase::TransferOom) => json!({
                    "phase":"Failed",
                    "containerStatuses":[{"name":"transfer","state":{"terminated":{
                        "reason":"OOMKilled","exitCode":137
                    }}}]
                }),
                _ => json!({
                    "phase":"Succeeded", "initContainerStatuses":[fetch, terminated("build", 0)],
                    "containerStatuses":[package_terminated("transfer", 0)]
                }),
            }
        } else if self.yocto_wait_for_upload
            && !self.companions.contains_key(&format!("{SECRETS}/{job}"))
        {
            json!({"phase":"Running","initContainerStatuses":[{"name":"fetch","state":{"running":{}}}]})
        } else if self.yocto_wait_for_upload && !self.upload_projected {
            json!({
                "phase":"Running",
                "initContainerStatuses":[terminated("fetch", 0), terminated("build", 0)],
                "containerStatuses":[{"name":"transfer","state":{"running":{}}}]
            })
        } else if let Some(status) = &self.pod_status {
            status.clone()
        } else {
            return Json(json!({"kind":kind,"items":[]})).into_response();
        };
        let mut spec = object["spec"]["template"]["spec"].clone();
        spec["nodeName"] = json!("build-node");
        if let Some(patch) = self.pod_patch.as_object() {
            for (key, value) in patch {
                spec[key] = value.clone();
            }
        }
        Json(json!({"kind":kind,"items":[{
            "metadata":{
                "name": job, "uid":self.pod_uid.as_deref().unwrap_or("fixture-pod"),
                "labels": object["spec"]["template"]["metadata"]["labels"],
                "ownerReferences":[{"kind":"Job",
                    "uid":self.pod_job_uid.as_deref().or_else(|| object["metadata"]["uid"].as_str())}]
            },
            "spec":spec, "status":status
        }]}))
        .into_response()
    }

    fn companion(
        &mut self,
        method: Method,
        path: &str,
        mut body: Value,
        metadata_only: bool,
    ) -> Response {
        match method {
            Method::POST if [MAPS, SECRETS].contains(&path) => {
                let Ok(name) = name(&body) else {
                    return StatusCode::BAD_REQUEST.into_response();
                };
                let key = format!("{path}/{name}");
                if self.companions.contains_key(&key) {
                    return StatusCode::CONFLICT.into_response();
                }
                body["metadata"]["resourceVersion"] = json!("1");
                let response = Json(&body).into_response();
                self.companions.insert(key, body);
                response
            }
            Method::GET if [MAPS, SECRETS].contains(&path) && metadata_only => {
                let items: Vec<_> = self
                    .companions
                    .iter()
                    .filter_map(|(key, object)| {
                        key.strip_prefix(path)?.strip_prefix('/')?;
                        Some(json!({"metadata":object["metadata"]}))
                    })
                    .collect();
                Json(json!({"kind":"PartialObjectMetadataList","items":items})).into_response()
            }
            Method::GET => self.companions.get(path).map_or_else(
                || StatusCode::NOT_FOUND.into_response(),
                |object| Json(object).into_response(),
            ),
            Method::PATCH => {
                let Some(existing) = self.companions.get_mut(path) else {
                    return StatusCode::NOT_FOUND.into_response();
                };
                if body["metadata"]["resourceVersion"] != existing["metadata"]["resourceVersion"] {
                    return StatusCode::CONFLICT.into_response();
                }
                self.upload_projected |= body["data"]["upload"]
                    .as_str()
                    .is_some_and(|value| !value.is_empty());
                existing["data"] = body["data"].take();
                Json(existing).into_response()
            }
            Method::DELETE => {
                let Some(existing) = self.companions.get(path) else {
                    return StatusCode::NOT_FOUND.into_response();
                };
                if body["preconditions"]["uid"] != existing["metadata"]["uid"] {
                    return StatusCode::CONFLICT.into_response();
                }
                self.companions.remove(path);
                Json(json!({"status":"Success"})).into_response()
            }
            _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
        }
    }

    fn logs(&mut self, query: &str) -> Response {
        let mut container = None;
        let mut follow = false;
        for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
            match key.as_ref() {
                "container" => container = Some(value),
                "follow" => follow = value == "true",
                _ => {}
            }
        }
        if container.as_deref() == Some("build")
            && let Some(logs) = &mut self.yocto_logs
        {
            return logs.reply(follow);
        }
        match container.as_deref() {
            Some("build") if self.yocto_receipt.is_some() => LIVE_LOG.into_response(),
            Some("transfer") if self.yocto_receipt.is_some() => {
                if self.yocto_replace_pod_on_receipt {
                    self.pod_uid = Some("replaced-pod".into());
                }
                self.yocto_receipt
                    .clone()
                    .unwrap_or_default()
                    .into_response()
            }
            Some("build") => {
                self.log_requests.push((self.polls, follow));
                let mut frames = format!("UBS_WORKER_LOG_V1 0 {}\n", STANDARD.encode(LIVE_LOG));
                if !follow {
                    frames.push_str(&format!(
                        "UBS_WORKER_LOG_V1 {} {}\n",
                        LIVE_LOG.len(),
                        STANDARD.encode(FINAL_LOG)
                    ));
                    let sample = ResourceTelemetry {
                        memory_peak_bytes: Some(MEMORY_PEAK),
                        disk_peak_bytes: Some(DISK_PEAK),
                        sample_count: Some(1),
                        ..ResourceTelemetry::default()
                    };
                    frames.push_str(&format!(
                        "UBS_WORKER_SAMPLE_V1 0 {}\n",
                        STANDARD.encode(sample.encode_to_vec())
                    ));
                }
                frames.into_response()
            }
            Some("transfer") if matches!(self.package, Some(PackageCase::RecipeFailure)) => {
                format!(
                    "UBS_WORKER_RESULT_V1 {}\n",
                    STANDARD.encode(Report::failure(JobOutcome::Failed).encode_to_vec())
                )
                .into_response()
            }
            _ => StatusCode::BAD_REQUEST.into_response(),
        }
    }
}

fn package_terminated(name: &str, code: i32) -> Value {
    let mut state = terminated(name, code);
    state["state"]["terminated"]["startedAt"] = json!("2027-01-01T00:00:01Z");
    state["state"]["terminated"]["finishedAt"] = json!("2027-01-01T00:00:03Z");
    state
}

fn terminated(name: &str, code: i32) -> Value {
    json!({
        "name":name,
        "state":{"terminated":{"exitCode": code, "reason": if code == 0 { "Completed" } else { "Error" }}}
    })
}
