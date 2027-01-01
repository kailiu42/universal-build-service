use std::{
    io::{self, Write as _},
    net::{SocketAddr, UdpSocket},
    os::unix::fs::OpenOptionsExt as _,
    path::Path,
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router, body,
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
use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream};
use tonic::{
    Request as RpcRequest, Response as RpcResponse, Status, Streaming,
    transport::{Identity, Server, ServerTlsConfig},
};
use ubs_proto::{
    capability::{CAPABILITY_METADATA_KEY, CapabilityToken},
    worker::v1::{
        BeginUploadRequest, BeginUploadResponse, CommitResultRequest, CommitResultResponse,
        ExecutionClass, ExecutionDiskClass, ExecutionOffer, ExecutionProvider, ExecutionSelection,
        ExecutionWorkload, IsolationPolicy, JobOutcome, PackageFormat, ResolveInputsRequest,
        ResolveInputsResponse, ResourceGrant, ResourceTelemetry, SessionRequest, SessionResponse,
        StreamLogRequest, StreamLogResponse,
        worker_gateway_server::{WorkerGateway, WorkerGatewayServer},
    },
};

use super::*;
use crate::{Runtime, cache::BinaryCache, config::WorkerConfig, gateway::Gateway, resources, slot};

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
            isolation: IsolationPolicy::Any.into(),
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
    BuildExit,
    BuildOom,
    TransferOom,
}

#[tokio::test]
async fn package_adapter_preserves_build_peaks_and_honors_storage_fences() -> Result<()> {
    for scenario in [
        PackageCase::RecipeFailure,
        PackageCase::Fenced,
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
        let (job, _cancel) = slot::Job::kube_fixture(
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
                let telemetry = report.telemetry.as_ref().context("missing build sample")?;
                assert_eq!(telemetry.memory_peak_bytes, Some(MEMORY_PEAK));
                assert_eq!(telemetry.disk_peak_bytes, Some(DISK_PEAK));
                assert_eq!(
                    telemetry.oom_kills,
                    matches!(scenario, PackageCase::BuildOom).then_some(1)
                );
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
        let expected = [LIVE_LOG, FINAL_LOG].concat();
        if matches!(scenario, PackageCase::BuildExit | PackageCase::TransferOom) {
            assert!(archived.starts_with(&expected));
        } else {
            assert_eq!(archived, expected);
        }
        api.assert_clean();
        let state = api.state();
        assert_eq!(
            state.upload_projected,
            matches!(
                scenario,
                PackageCase::RecipeFailure | PackageCase::Fenced | PackageCase::TransferOom
            )
        );
        assert_eq!(state.creates, 1);
        assert_eq!(state.log_requests, [(1, true), (2, false)]);
    }
    Ok(())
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
                .add_service(WorkerGatewayServer::new(ExecutionGateway))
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
                Method::GET => Json(existing).into_response(),
                Method::DELETE
                    if body["propagationPolicy"] == "Foreground"
                        && body["preconditions"]["uid"] == existing["metadata"]["uid"] =>
                {
                    let id = existing["metadata"]["uid"]
                        .as_str()
                        .expect("fixture UID")
                        .to_owned();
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
            return Json(json!({"kind":kind,"items":[]})).into_response();
        };
        self.polls += 1;
        let status = if let Some(package) = self.package {
            if !self.companions.contains_key(&format!("{MAPS}/{job}")) {
                return StatusCode::BAD_REQUEST.into_response();
            }
            match self.polls {
                1 => json!({
                    "phase":"Running", "initContainerStatuses":[{"name":"build","state":{"running":{}}}]
                }),
                _ if matches!(package, PackageCase::BuildExit | PackageCase::BuildOom) => {
                    let mut build = terminated("build", 137);
                    if matches!(package, PackageCase::BuildOom) {
                        build["state"]["terminated"]["reason"] = json!("OOMKilled");
                    } else {
                        build["state"]["terminated"]["message"] = json!("OOMKilled");
                    }
                    json!({"phase":"Failed", "initContainerStatuses":[build]})
                }
                2 | 3 => json!({
                    "phase":"Running", "initContainerStatuses":[terminated("build", 0)],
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
                _ => json!({"phase":"Succeeded"}),
            }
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
        match container.as_deref() {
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

fn terminated(name: &str, code: i32) -> Value {
    json!({
        "name":name,
        "state":{"terminated":{"exitCode": code, "reason": if code == 0 { "Completed" } else { "Error" }}}
    })
}
