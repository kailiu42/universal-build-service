use std::{collections::BTreeMap, sync::Arc};

use proptest::prelude::*;
use ubs_config::components::SizingSettings;
use ubs_db::build::scheduling::WaitDiagnostic;
use ubs_model::{
    types::{
        DiskClass, EffectivePolicy, ExecutionClass, ExecutionFeature, ExecutionOffer,
        ExecutionProvider, ExecutionProviderPolicy, OfferedWorkload, PackageFormat, ResourceVector,
        WaitReason, YoctoExecutor,
    },
    xml::BuildInfo,
    yocto::YoctoRelease,
};
use ubs_proto::{
    WORKER_PROTOCOL_REVISION,
    execution::{encode_offer, encode_provider},
    worker::v1::{self as wire, Hello},
    yocto::PREPARE_SCHEMA_V1,
};

use super::policy::classify_wait;
use super::{
    JobLane, PackageRoute, RouteError, SessionProfile, WorkerSnapshot, admit_preparation,
    admit_yocto,
};

fn session_profile(hello: &Hello) -> Option<SessionProfile> {
    super::session_profile(hello, &SizingSettings::default())
}

fn snapshot(profile: SessionProfile) -> WorkerSnapshot {
    WorkerSnapshot {
        profile: Arc::new(profile),
        free: ResourceVector::default(),
    }
}

fn package(arch: &str, format: PackageFormat, disk: u64) -> ExecutionOffer {
    ExecutionOffer {
        arch: arch.parse().expect("fixture architecture"),
        workload: OfferedWorkload::Package { format },
        features: Vec::new(),
        disk_classes: vec![DiskClass::Fixed { bytes: disk }],
    }
}

fn yocto(arch: &str) -> ExecutionOffer {
    let mut offer = package(arch, PackageFormat::Rpm, 128);
    offer.workload = OfferedWorkload::Yocto {
        executor: YoctoExecutor {
            release: YoctoRelease::Scarthgap,
            manifest_digest: "a".repeat(64).parse().expect("fixture digest"),
        },
        prepare_schemas: Vec::new(),
    };
    offer
}

fn hello(provider: ExecutionProvider, class: ExecutionClass, offers: &[ExecutionOffer]) -> Hello {
    let mut buildarch: Vec<_> = offers
        .iter()
        .map(|offer| offer.arch.as_str().to_owned())
        .collect();
    buildarch.sort();
    buildarch.dedup();
    Hello {
        worker_id: "pool/host:1".into(),
        pool: "pool".into(),
        hostarch: "x86_64".into(),
        buildarch,
        protocol_revision: WORKER_PROTOCOL_REVISION,
        slots: 1,
        provider: encode_provider(provider) as i32,
        execution_class: match class {
            ExecutionClass::Kvm => wire::ExecutionClass::Kvm,
            ExecutionClass::Kata => wire::ExecutionClass::Kata,
            ExecutionClass::Container => wire::ExecutionClass::Container,
        } as i32,
        offers: offers.iter().map(encode_offer).collect(),
        ..Hello::default()
    }
}

fn container(offers: &[ExecutionOffer]) -> SessionProfile {
    session_profile(&hello(
        ExecutionProvider::Podman,
        ExecutionClass::Container,
        offers,
    ))
    .expect("fixture Hello")
}

fn charged(bytes: u64) -> ResourceVector {
    ResourceVector {
        disk_bytes: bytes,
        ..ResourceVector::default()
    }
}

fn rpm_route(arch: &str, boot: bool) -> PackageRoute {
    let digest = "a".repeat(64);
    let dependency = if boot {
        format!(
            r#"<bdep name="kernel-ubs" vminstall="1" arch="{arch}" repoarch="{arch}" version="1"
 project="Toolchain" repository="standard" package="kernel-ubs"
 binary="kernel-ubs-1.rpm" hdrmd5="aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
 annotation="ubs-buildtime-rpm-sha256:{digest}"/>"#
        )
    } else {
        String::new()
    };
    let info = BuildInfo::from_job_xml(&format!(
        r#"<buildinfo><arch>{arch}</arch><file>hello.spec</file>
<path project="Toolchain" repository="standard"/>{dependency}</buildinfo>"#
    ))
    .expect("fixture buildinfo");
    PackageRoute::from_info(&info, &arch.parse().expect("fixture architecture"))
}

#[test]
fn detects_same_offer_without_combining_format_arch_feature_or_disk() {
    let target = "x86_64".parse().expect("fixture architecture");
    let route = rpm_route("x86_64", false);
    let session = container(&[
        package("aarch64", PackageFormat::Rpm, 128),
        package("x86_64", PackageFormat::Deb, 128),
    ]);
    assert_eq!(
        route.admit(
            &target,
            &EffectivePolicy::default(),
            &session,
            charged(128),
            false,
            false
        ),
        Err(RouteError::Policy(WaitReason::Capabilities)),
    );
    let unqualified = package("x86_64", PackageFormat::Rpm, 128);
    let mut qualified = package("x86_64", PackageFormat::Rpm, 512);
    qualified.features.push(ExecutionFeature::PesignFollowup);
    let kvm = session_profile(&hello(
        ExecutionProvider::Kvm,
        ExecutionClass::Kvm,
        &[unqualified, qualified.clone()],
    ))
    .expect("fixture Hello");
    let route = rpm_route("x86_64", true);
    assert_eq!(
        route.admit(
            &target,
            &EffectivePolicy::default(),
            &kvm,
            charged(128),
            true,
            false
        ),
        Err(RouteError::Policy(WaitReason::Capacity)),
    );
    let selection = route
        .admit(
            &target,
            &EffectivePolicy::default(),
            &kvm,
            charged(512),
            true,
            false,
        )
        .expect("same offer supports signing and charge");
    assert_eq!(selection.offer, qualified);
    assert!(crate::pesign::capable(&selection));
}

#[test]
fn provider_policy_routes_only_to_the_selected_variant_and_pool() {
    use ExecutionProviderPolicy as Policy;

    let target = "x86_64".parse().expect("fixture architecture");
    let offers = [package("x86_64", PackageFormat::Rpm, 128)];
    let route = rpm_route("x86_64", true);
    for (provider, class, matching) in [
        (ExecutionProvider::Kvm, ExecutionClass::Kvm, Policy::Kvm),
        (
            ExecutionProvider::Podman,
            ExecutionClass::Container,
            Policy::Podman,
        ),
        (
            ExecutionProvider::Kubernetes,
            ExecutionClass::Container,
            Policy::K8sUserns,
        ),
        (
            ExecutionProvider::Kubernetes,
            ExecutionClass::Kata,
            Policy::K8sKata,
        ),
    ] {
        let worker = session_profile(&hello(provider, class, &offers)).expect("fixture Hello");
        for execution_provider in [
            Policy::Auto,
            Policy::Kvm,
            Policy::Podman,
            Policy::K8sUserns,
            Policy::K8sKata,
        ] {
            let policy = EffectivePolicy {
                execution_provider,
                ..EffectivePolicy::default()
            };
            let admit = |policy: &EffectivePolicy| {
                route.admit(&target, policy, &worker, charged(128), false, false)
            };
            let result = admit(&policy);
            if execution_provider == Policy::Auto || execution_provider == matching {
                let selection = result.expect("matching worker");
                assert_eq!(selection.provider, provider);
                assert_eq!(selection.execution_class, class);
                assert_eq!(selection.execution_provider, execution_provider);
                let other_pool = EffectivePolicy {
                    worker_pool: Some("other".into()),
                    ..policy
                };
                assert_eq!(
                    admit(&other_pool),
                    Err(RouteError::Policy(WaitReason::WorkerPool)),
                );
            } else {
                assert_eq!(result, Err(RouteError::Policy(WaitReason::Isolation)));
            }
        }
    }
}

#[test]
fn kvm_requires_frozen_project_boot_even_with_auto_policy() {
    for arch in ["x86_64", "aarch64"] {
        let target = arch.parse().expect("fixture architecture");
        let session = session_profile(&Hello {
            hostarch: arch.into(),
            ..hello(
                ExecutionProvider::Kvm,
                ExecutionClass::Kvm,
                &[package(arch, PackageFormat::Rpm, 128)],
            )
        })
        .expect("fixture Hello");
        assert_eq!(
            rpm_route(arch, false).admit(
                &target,
                &EffectivePolicy::default(),
                &session,
                charged(128),
                false,
                false,
            ),
            Err(RouteError::UnfrozenBootstrap),
        );
        assert!(
            rpm_route(arch, true)
                .admit(
                    &target,
                    &EffectivePolicy::default(),
                    &session,
                    charged(128),
                    false,
                    false,
                )
                .is_ok()
        );
        let no_boot = rpm_route(arch, false);
        assert_eq!(
            classify_wait(&target, &BTreeMap::new(), &[snapshot(session)], |worker| {
                no_boot
                    .admit(
                        &target,
                        &EffectivePolicy::default(),
                        &worker.profile,
                        charged(128),
                        false,
                        false,
                    )
                    .map(|_| ())
            }),
            Some(WaitDiagnostic::UnfrozenInputs),
        );
    }
}

#[test]
fn a_container_cannot_ignore_declared_unfrozen_boot_or_mismatched_recipe() {
    let target = "x86_64".parse().expect("fixture architecture");
    let session = container(&[package("x86_64", PackageFormat::Rpm, 128)]);
    for (file, config, reason) in [
        (
            "hello.spec",
            "Type: spec\nBinarytype: rpm\nRepotype: rpm-md\nVMinstall: kernel-ubs",
            RouteError::UnfrozenBootstrap,
        ),
        (
            "hello.dsc",
            "Type: spec\nBinarytype: rpm\nRepotype: rpm-md",
            RouteError::Policy(WaitReason::Capabilities),
        ),
    ] {
        let info = BuildInfo::from_job_xml(&format!(
            "<buildinfo><arch>x86_64</arch><file>{file}</file><config>{config}</config></buildinfo>"
        ))
        .expect("fixture buildinfo");
        assert_eq!(
            PackageRoute::from_info(&info, &target).admit(
                &target,
                &EffectivePolicy::default(),
                &session,
                charged(128),
                false,
                false,
            ),
            Err(reason),
        );
    }
}

#[test]
fn mixed_worker_is_eligible_for_both_lanes_but_yocto_requires_exact_executor() {
    let target = "x86_64".parse().expect("fixture architecture");
    let session = container(&[package("x86_64", PackageFormat::Rpm, 128), yocto("x86_64")]);
    assert!(
        JobLane::ALL
            .into_iter()
            .all(|lane| lane.supports(&target, &session))
    );
    let mut task = wire::YoctoTask {
        mode: wire::YoctoMode::Batch.into(),
        execution: Some(wire::YoctoExecution {
            release: wire::YoctoRelease::Scarthgap as i32,
            executor_image: format!("sha256:{}", "a".repeat(64)),
            ..Default::default()
        }),
        ..Default::default()
    };
    let matches = |task: &wire::YoctoTask| {
        admit_yocto(
            task,
            &target,
            &EffectivePolicy::default(),
            &session,
            charged(128),
            false,
        )
    };
    assert!(matches(&task).is_ok());
    task.execution
        .as_mut()
        .expect("fixture execution")
        .executor_image = format!("sha256:{}", "b".repeat(64));
    assert_eq!(
        matches(&task),
        Err(RouteError::Policy(WaitReason::Capabilities))
    );
}

#[test]
fn preparation_matching_requires_the_independently_advertised_schema() {
    let target = "x86_64".parse().expect("fixture architecture");
    let execution = ubs_db::testing::yocto_execution();
    let mut offer = yocto("x86_64");
    let build_only = container(&[offer.clone()]);
    let policy = EffectivePolicy::default();
    let admit = |session: &SessionProfile| {
        admit_preparation(&execution, &target, &policy, session, charged(128), false)
    };
    assert_eq!(
        admit(&build_only),
        Err(RouteError::Policy(WaitReason::Capabilities))
    );

    let OfferedWorkload::Yocto {
        prepare_schemas, ..
    } = &mut offer.workload
    else {
        panic!("fixture Yocto offer")
    };
    prepare_schemas.push(PREPARE_SCHEMA_V1);
    let session = container(std::slice::from_ref(&offer));
    assert_eq!(
        admit(&session).expect("preparation-capable worker").offer,
        offer
    );
}

#[test]
fn recovery_uses_current_offer_and_respects_current_pool_and_badhost() {
    let target = "x86_64".parse().expect("fixture architecture");
    let mut offer = package("x86_64", PackageFormat::Rpm, 128);
    let route = rpm_route("x86_64", false);
    let policy = EffectivePolicy::default();
    offer.disk_classes.push(DiskClass::Fixed { bytes: 256 });
    let changed = container(&[offer]);
    assert!(
        route
            .admit(&target, &policy, &changed, charged(128), false, false)
            .is_ok()
    );
    let other_pool = EffectivePolicy {
        worker_pool: Some("new-pool".into()),
        ..policy.clone()
    };
    assert_eq!(
        route.admit(&target, &other_pool, &changed, charged(128), false, false),
        Err(RouteError::Policy(WaitReason::WorkerPool)),
    );
    assert_eq!(
        route.admit(&target, &policy, &changed, charged(128), false, true),
        Err(RouteError::Badhost),
    );
}

#[test]
fn rejects_legacy_revision_and_workload_labels_and_never_trusts_sandbox() {
    let target = "x86_64".parse().expect("fixture architecture");
    let offers = [package("x86_64", PackageFormat::Rpm, 128)];
    let mut hello = hello(
        ExecutionProvider::Podman,
        ExecutionClass::Container,
        &offers,
    );
    hello.sandbox = "kvm".into();
    let session = session_profile(&hello).expect("fixture Hello");
    let kvm = EffectivePolicy {
        execution_provider: ExecutionProviderPolicy::Kvm,
        ..EffectivePolicy::default()
    };
    assert_eq!(
        JobLane::Package.admit(&target, &kvm, &session),
        Err(RouteError::Policy(WaitReason::Isolation)),
    );
    for label in [
        "yocto",
        "native-kvm-rpm-v1",
        "native-rpm",
        "pesign-followup-v1",
    ] {
        hello.capabilities = vec![label.into()];
        assert!(session_profile(&hello).is_none());
        let policy = EffectivePolicy {
            capabilities: [label.into()].into(),
            ..EffectivePolicy::default()
        };
        assert_eq!(
            JobLane::Package.admit(&target, &policy, &session),
            Err(RouteError::Policy(WaitReason::Capabilities)),
        );
    }
    hello.capabilities.clear();
    hello.protocol_revision -= 1;
    assert!(session_profile(&hello).is_none());
}

#[test]
fn hello_prioritizes_native_arch_and_rejects_malformed_declarations() {
    let offers = [
        package("aarch64", PackageFormat::Rpm, 128),
        package("x86_64", PackageFormat::Rpm, 128),
    ];
    let valid = hello(
        ExecutionProvider::Podman,
        ExecutionClass::Container,
        &offers,
    );
    let session = session_profile(&valid).expect("fixture Hello");
    let arches: Vec<_> = session
        .build_arches
        .iter()
        .map(|arch| arch.as_str())
        .collect();
    assert_eq!(arches, ["x86_64", "aarch64"]);
    for hello in [
        Hello {
            worker_id: "/host".into(),
            ..valid.clone()
        },
        Hello {
            buildarch: vec!["x86_64".into(), "x86_64".into()],
            ..valid.clone()
        },
        Hello {
            buildarch: vec!["x86_64".into()],
            ..valid.clone()
        },
        Hello {
            offers: vec![encode_offer(&offers[0])],
            ..valid.clone()
        },
        Hello {
            slots: 0,
            ..valid.clone()
        },
        Hello {
            offers: Vec::new(),
            ..valid.clone()
        },
    ] {
        assert!(session_profile(&hello).is_none());
    }
}

#[test]
fn implausible_hardware_and_capacity_cannot_expand_sizing() {
    let mut hello = hello(
        ExecutionProvider::Podman,
        ExecutionClass::Container,
        &[package("x86_64", PackageFormat::Rpm, 128)],
    );
    hello.hardware = Some(wire::Hardware {
        jobs: u32::MAX,
        disk: u64::MAX,
        ..Default::default()
    });
    hello.capacity = Some(wire::ResourceVector {
        cpu_millis: 1_000,
        disk_bytes: u64::MAX,
        memory_bytes: 1 << 30,
    });
    let session = session_profile(&hello).expect("fixture Hello");
    let hardware = session.hardware.as_ref().expect("fixture hardware");
    assert_eq!((hardware.jobs, hardware.disk), (0, 0));
    assert_eq!(session.effective_capacity(), None);
}

proptest! {
    #[test]
    fn badhost_wait_reason_reports_only_eligible_exclusions(
        candidates in prop::collection::vec((any::<bool>(), any::<bool>()), 0..24),
    ) {
        let target = "x86_64".parse().expect("fixture architecture");
        let mut excluded = BTreeMap::new();
        let mut eligible_excluded = BTreeMap::new();
        let mut available = false;
        let workers = candidates.into_iter().enumerate().map(|(index, (qualified, blocked))| {
            let mut worker = container(&[package("x86_64", PackageFormat::Rpm, 128)]);
            worker.worker.worker_id = format!("worker-{index}");
            if qualified {
                worker.worker.capabilities.insert("trusted".into());
                available |= !blocked;
            }
            if blocked {
                excluded.insert(worker.worker_id.clone(), index as i64);
                if qualified {
                    eligible_excluded.insert(worker.worker_id.clone(), index as i64);
                }
            }
            snapshot(worker)
        }).collect::<Vec<_>>();
        excluded.insert("offline".into(), 99);
        let policy = EffectivePolicy { capabilities: ["trusted".into()].into(), ..EffectivePolicy::default() };
        let result = classify_wait(&target, &excluded, &workers, |worker| {
            JobLane::Package.admit(&target, &policy, &worker.profile)
        });
        if available {
            prop_assert_eq!(result, None);
        } else if !eligible_excluded.is_empty() {
            prop_assert_eq!(result, Some(WaitDiagnostic::Badhost(eligible_excluded)));
        } else {
            let ordinary = matches!(result, Some(WaitDiagnostic::Other(_)));
            prop_assert!(ordinary);
        }
    }
}
