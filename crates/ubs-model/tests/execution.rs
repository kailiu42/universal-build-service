use std::{collections::BTreeSet, ptr};

use proptest::prelude::*;
use serde_json::{Value, json};
use ubs_model::{
    types::{
        Arch, DiskClass, EffectivePolicy, ExecutionCapabilities, ExecutionClass, ExecutionFeature,
        ExecutionOffer, ExecutionProvider, ExecutionRejection, ExecutionRequirement,
        ExecutionSession, FrozenWorkload, InvalidExecutionCapabilities, IsolationPolicy,
        OfferedWorkload, PackageFormat, ResourceVector, Sha256, YoctoExecutor, YoctoTaskSchema,
    },
    yocto::YoctoRelease,
};

const POOL: &str = "builders";
const PESIGN: ExecutionFeature = ExecutionFeature::PesignFollowup;
const FORMATS: [PackageFormat; 4] = [
    PackageFormat::Rpm,
    PackageFormat::Deb,
    PackageFormat::Arch,
    PackageFormat::Apk,
];
const POLICIES: [IsolationPolicy; 3] = [
    IsolationPolicy::Any,
    IsolationPolicy::Vm,
    IsolationPolicy::Kvm,
];
const ENVIRONMENTS: [(ExecutionProvider, ExecutionClass, usize); 4] = [
    (ExecutionProvider::Kvm, ExecutionClass::Kvm, 3),
    (ExecutionProvider::Podman, ExecutionClass::Container, 1),
    (ExecutionProvider::Kubernetes, ExecutionClass::Container, 1),
    (ExecutionProvider::Kubernetes, ExecutionClass::Kata, 2),
];

fn arch(value: &str) -> Arch {
    value.parse().expect("valid architecture fixture")
}

fn digest(value: usize) -> Sha256 {
    format!("{value:064x}")
        .parse()
        .expect("valid digest fixture")
}

fn package(format: PackageFormat) -> ExecutionOffer {
    ExecutionOffer {
        arch: arch("x86_64"),
        workload: OfferedWorkload::Package { format },
        features: vec![],
        disk_classes: vec![DiskClass::Fixed { bytes: 64 }],
    }
}

fn yocto_offer() -> ExecutionOffer {
    ExecutionOffer {
        workload: OfferedWorkload::Yocto {
            executor: YoctoExecutor {
                release: YoctoRelease::Scarthgap,
                manifest_digest: digest(42),
            },
            task_schemas: vec![YoctoTaskSchema::V1],
            prepare_schemas: vec![],
        },
        ..package(PackageFormat::Rpm)
    }
}

fn capabilities(
    provider: ExecutionProvider,
    class: ExecutionClass,
    offers: Vec<ExecutionOffer>,
) -> ExecutionCapabilities {
    let host = arch("x86_64");
    ExecutionCapabilities::new(provider, class, host.clone(), vec![host], offers)
        .expect("valid capability fixture")
}

fn kvm(offers: Vec<ExecutionOffer>) -> ExecutionCapabilities {
    capabilities(ExecutionProvider::Kvm, ExecutionClass::Kvm, offers)
}

fn session<'a>(
    capabilities: &'a ExecutionCapabilities,
    labels: &'a BTreeSet<String>,
) -> ExecutionSession<'a> {
    ExecutionSession {
        capabilities,
        pool: POOL,
        policy_labels: labels,
        badhost: false,
    }
}

fn requirement<'a>(
    offer: &'a ExecutionOffer,
    policy: &'a EffectivePolicy,
) -> ExecutionRequirement<'a> {
    let workload = match &offer.workload {
        OfferedWorkload::Package { format } => FrozenWorkload::Package {
            format: *format,
            project_boot_verified: true,
        },
        OfferedWorkload::Yocto { executor, .. } => FrozenWorkload::Yocto {
            executor,
            task_schema: YoctoTaskSchema::V1,
        },
    };
    ExecutionRequirement {
        arch: &offer.arch,
        workload,
        required_features: &[],
        charged: ResourceVector {
            disk_bytes: 64,
            ..ResourceVector::default()
        },
        authorized_pool: POOL,
        policy,
    }
}

#[test]
fn isolation_matrix_applies_to_every_workload() {
    let labels = BTreeSet::new();
    for (provider, class, allowed) in ENVIRONMENTS {
        let offers = FORMATS.into_iter().map(package).chain([yocto_offer()]);
        let caps = capabilities(provider, class, offers.collect());
        let worker = session(&caps, &labels);
        for (index, isolation_policy) in POLICIES.into_iter().enumerate() {
            let policy = EffectivePolicy {
                isolation_policy,
                ..EffectivePolicy::default()
            };
            for offer in caps.offers() {
                let mut job = requirement(offer, &policy);
                if provider != ExecutionProvider::Kvm
                    && let FrozenWorkload::Package {
                        project_boot_verified,
                        ..
                    } = &mut job.workload
                {
                    *project_boot_verified = false;
                }
                let selection = worker.select(&job);
                if index < allowed {
                    assert!(ptr::eq(selection.expect("matrix admits workload"), offer));
                } else {
                    assert_eq!(
                        selection.expect_err("isolation must not fall back"),
                        ExecutionRejection::Isolation
                    );
                }
            }
        }
    }
}

#[test]
fn kvm_package_requires_native_arch_and_verified_project_boot() {
    let mut rpm = package(PackageFormat::Rpm);
    let caps = kvm(vec![rpm.clone()]);
    let policy = EffectivePolicy::default();
    let labels = BTreeSet::new();
    let worker = session(&caps, &labels);
    let mut job = requirement(&rpm, &policy);
    job.workload = FrozenWorkload::Package {
        format: PackageFormat::Rpm,
        project_boot_verified: false,
    };
    assert_eq!(
        worker.select(&job).expect_err("KVM needs verified boot"),
        ExecutionRejection::ProjectBoot
    );

    let arm = arch("aarch64");
    rpm.arch = arm.clone();
    let host = arch("x86_64");
    let cross = ExecutionCapabilities::new(
        ExecutionProvider::Kvm,
        ExecutionClass::Kvm,
        host.clone(),
        vec![host.clone(), arm.clone()],
        vec![rpm.clone()],
    )
    .expect("unprivileged architecture declaration");
    assert_eq!(
        session(&cross, &labels)
            .select(&requirement(&rpm, &policy))
            .expect_err("no KVM cross builds"),
        ExecutionRejection::NonNativePackage,
    );
    let mut cross_signing = rpm.clone();
    cross_signing.features.push(PESIGN);
    assert!(
        ExecutionCapabilities::new(
            ExecutionProvider::Kvm,
            ExecutionClass::Kvm,
            host.clone(),
            vec![host, arm.clone()],
            vec![cross_signing],
        )
        .is_err()
    );

    let arm_caps = ExecutionCapabilities::new(
        ExecutionProvider::Kvm,
        ExecutionClass::Kvm,
        arm.clone(),
        vec![arm.clone()],
        vec![rpm.clone()],
    )
    .expect("native aarch64 RPM stays supported");
    assert!(
        session(&arm_caps, &labels)
            .select(&requirement(&rpm, &policy))
            .is_ok()
    );
    for format in [PackageFormat::Deb, PackageFormat::Arch, PackageFormat::Apk] {
        let unsupported = ExecutionOffer {
            workload: OfferedWorkload::Package { format },
            ..rpm.clone()
        };
        let caps = ExecutionCapabilities::new(
            ExecutionProvider::Kvm,
            ExecutionClass::Kvm,
            arm.clone(),
            vec![arm.clone()],
            vec![unsupported.clone()],
        )
        .expect("unprivileged architecture declaration");
        assert_eq!(
            session(&caps, &labels)
                .select(&requirement(&unsupported, &policy))
                .expect_err("aarch64 only supports RPM"),
            ExecutionRejection::NonNativePackage,
            "{format:?}",
        );
    }
}

#[test]
fn one_session_must_pass_pool_policy_labels_and_badhost_checks() {
    let caps = kvm(vec![package(PackageFormat::Rpm)]);
    let labels = BTreeSet::from(["trusted".to_owned(), "local".to_owned()]);
    let policy = EffectivePolicy {
        worker_pool: Some(POOL.to_owned()),
        capabilities: BTreeSet::from(["trusted".to_owned()]),
        ..EffectivePolicy::default()
    };
    let mut job = requirement(&caps.offers()[0], &policy);
    let mut worker = session(&caps, &labels);
    assert!(worker.select(&job).is_ok());
    job.authorized_pool = "another-pool";
    assert_eq!(
        worker
            .select(&job)
            .expect_err("policy pool cannot replace authorized pool"),
        ExecutionRejection::Pool
    );
    worker.pool = "another-pool";
    assert_eq!(
        worker
            .select(&job)
            .expect_err("authorized pool cannot replace policy pool"),
        ExecutionRejection::Pool
    );
    worker.pool = POOL;
    job.authorized_pool = POOL;
    let missing_label = BTreeSet::from(["local".to_owned()]);
    worker.policy_labels = &missing_label;
    assert_eq!(
        worker.select(&job).expect_err("required label missing"),
        ExecutionRejection::PolicyLabels
    );
    worker.policy_labels = &labels;
    worker.badhost = true;
    assert_eq!(
        worker.select(&job).expect_err("badhost cannot take work"),
        ExecutionRejection::Badhost
    );
}

#[test]
fn an_architecture_cannot_borrow_a_workload_from_another_offer() {
    let rpm = package(PackageFormat::Rpm);
    let arm_deb = ExecutionOffer {
        arch: arch("aarch64"),
        ..package(PackageFormat::Deb)
    };
    let caps = ExecutionCapabilities::new(
        ExecutionProvider::Kubernetes,
        ExecutionClass::Kata,
        rpm.arch.clone(),
        vec![rpm.arch.clone(), arm_deb.arch.clone()],
        vec![rpm.clone(), arm_deb.clone()],
    )
    .expect("valid offers for two architectures");
    let labels = BTreeSet::new();
    let policy = EffectivePolicy::default();
    let worker = session(&caps, &labels);
    let mut job = requirement(&rpm, &policy);
    assert!(worker.select(&job).is_ok());
    assert!(worker.select(&requirement(&arm_deb, &policy)).is_ok());
    job.arch = &arm_deb.arch;
    assert_eq!(
        worker
            .select(&job)
            .expect_err("RPM is not offered on aarch64"),
        ExecutionRejection::NoMatchingOffer,
    );
}

#[test]
fn features_and_disk_classes_must_come_from_the_same_offer() {
    let plain = package(PackageFormat::Rpm);
    let mut signing = plain.clone();
    signing.features = vec![PESIGN];
    signing.disk_classes = vec![DiskClass::Fixed { bytes: 32 }];
    let caps = kvm(vec![plain.clone(), signing.clone()]);
    let policy = EffectivePolicy::default();
    let labels = BTreeSet::new();
    let worker = session(&caps, &labels);
    let mut job = requirement(&plain, &policy);
    assert_eq!(worker.select(&job), Ok(&plain));
    job.required_features = &[PESIGN];
    assert_eq!(worker.select(&job), Err(ExecutionRejection::DiskClass));
    job.charged.disk_bytes = 32;
    assert_eq!(worker.select(&job), Ok(&signing));
}

#[test]
fn reordered_set_members_do_not_make_an_offer_distinct() {
    let mut offer = yocto_offer();
    let OfferedWorkload::Yocto { task_schemas, .. } = &mut offer.workload else {
        unreachable!("Yocto fixture")
    };
    task_schemas.push(YoctoTaskSchema::V2);
    offer.disk_classes.push(DiskClass::Fixed { bytes: 128 });

    let mut reordered = offer.clone();
    let OfferedWorkload::Yocto { task_schemas, .. } = &mut reordered.workload else {
        unreachable!("Yocto fixture")
    };
    task_schemas.reverse();
    reordered.disk_classes.reverse();
    assert!(offer.same_identity(&reordered));
    let mut different_disk = reordered.clone();
    different_disk.disk_classes = vec![DiskClass::Fixed { bytes: 256 }];
    assert!(offer.same_workload_and_features(&different_disk));
    assert!(!offer.same_identity(&different_disk));
    assert_eq!(
        ExecutionCapabilities::new(
            ExecutionProvider::Kvm,
            ExecutionClass::Kvm,
            offer.arch.clone(),
            vec![offer.arch.clone()],
            vec![offer, reordered],
        ),
        Err(InvalidExecutionCapabilities::DuplicateOffer),
    );
}

#[test]
fn pesign_can_only_be_advertised_for_kvm_rpm() {
    for (provider, class, _) in ENVIRONMENTS {
        let host = arch("x86_64");
        for mut offer in [
            package(PackageFormat::Rpm),
            package(PackageFormat::Deb),
            yocto_offer(),
        ] {
            let allowed = provider == ExecutionProvider::Kvm
                && matches!(
                    offer.workload,
                    OfferedWorkload::Package {
                        format: PackageFormat::Rpm
                    }
                );
            offer.features = vec![PESIGN];
            assert_eq!(
                ExecutionCapabilities::new(
                    provider,
                    class,
                    host.clone(),
                    vec![host.clone()],
                    vec![offer]
                )
                .is_ok(),
                allowed
            );
        }
    }
}

#[test]
fn yocto_requires_the_exact_frozen_executor_and_task_schema() {
    let offer = yocto_offer();
    let caps = kvm(vec![offer.clone()]);
    let policy = EffectivePolicy::default();
    let labels = BTreeSet::new();
    let worker = session(&caps, &labels);
    let job = requirement(&offer, &policy);
    let FrozenWorkload::Yocto { executor, .. } = job.workload else {
        unreachable!("Yocto fixture")
    };
    assert!(worker.select(&job).is_ok());
    let schema_v2_job = ExecutionRequirement {
        workload: FrozenWorkload::Yocto {
            executor,
            task_schema: YoctoTaskSchema::V2,
        },
        ..job
    };
    assert_eq!(
        worker
            .select(&schema_v2_job)
            .expect_err("V2 is not offered"),
        ExecutionRejection::NoMatchingOffer
    );
    let changed = YoctoExecutor {
        manifest_digest: digest(2),
        ..executor.clone()
    };
    let changed_job = ExecutionRequirement {
        workload: FrozenWorkload::Yocto {
            executor: &changed,
            task_schema: YoctoTaskSchema::V1,
        },
        ..job
    };
    assert_eq!(
        worker
            .select(&changed_job)
            .expect_err("frozen executor mismatch"),
        ExecutionRejection::NoMatchingOffer
    );
}

#[test]
fn yocto_preparation_requires_the_frozen_executor_and_an_explicit_schema_offer() {
    let offer = yocto_offer();
    let policy = EffectivePolicy::default();
    let labels = BTreeSet::new();
    let job = requirement(&offer, &policy);
    let FrozenWorkload::Yocto { executor, .. } = job.workload else {
        unreachable!("Yocto fixture")
    };
    let prepare_job = |executor, schema_version| ExecutionRequirement {
        workload: FrozenWorkload::YoctoPrepare {
            executor,
            schema_version,
        },
        ..job
    };
    let build_only_caps = kvm(vec![offer.clone()]);
    assert_eq!(
        session(&build_only_caps, &labels)
            .select(&prepare_job(executor, 1))
            .expect_err("a build schema does not advertise preparation"),
        ExecutionRejection::NoMatchingOffer
    );

    let mut prepare_offer = offer.clone();
    let OfferedWorkload::Yocto {
        prepare_schemas, ..
    } = &mut prepare_offer.workload
    else {
        unreachable!("Yocto fixture")
    };
    prepare_schemas.push(1);
    let prepare_caps = kvm(vec![prepare_offer]);
    let worker = session(&prepare_caps, &labels);
    assert!(worker.select(&prepare_job(executor, 1)).is_ok());
    let wrong_executor = YoctoExecutor {
        manifest_digest: digest(2),
        ..executor.clone()
    };
    for job in [prepare_job(executor, 2), prepare_job(&wrong_executor, 1)] {
        assert_eq!(
            worker
                .select(&job)
                .expect_err("frozen preparation mismatch"),
            ExecutionRejection::NoMatchingOffer
        );
    }
}

#[test]
fn disk_classes_admit_exact_fixed_sizes_and_bounded_steps_without_overflow() {
    let offer = ExecutionOffer {
        disk_classes: vec![
            DiskClass::Fixed { bytes: 64 },
            DiskClass::Dynamic {
                min_bytes: 11,
                max_bytes: 32,
                step_bytes: 10,
            },
            DiskClass::Dynamic {
                min_bytes: u64::MAX - 4,
                max_bytes: u64::MAX,
                step_bytes: 2,
            },
        ],
        ..package(PackageFormat::Rpm)
    };
    let caps = kvm(vec![offer.clone()]);
    let policy = EffectivePolicy::default();
    let labels = BTreeSet::new();
    let worker = session(&caps, &labels);
    let mut job = requirement(&offer, &policy);
    for bytes in [11, 21, 31, 64, u64::MAX - 4, u64::MAX - 2, u64::MAX] {
        job.charged.disk_bytes = bytes;
        assert!(worker.select(&job).is_ok(), "{bytes} bytes");
    }
    for bytes in [0, 10, 12, 30, 32, 41, 63, 65, u64::MAX - 5, u64::MAX - 1] {
        job.charged.disk_bytes = bytes;
        assert_eq!(
            worker.select(&job).expect_err("unavailable disk size"),
            ExecutionRejection::DiskClass,
            "{bytes} bytes"
        );
    }
}

#[test]
fn podman_refuses_even_a_valid_dynamic_disk_class() {
    let offer = ExecutionOffer {
        disk_classes: vec![DiskClass::Dynamic {
            min_bytes: 64,
            max_bytes: 128,
            step_bytes: 64,
        }],
        ..package(PackageFormat::Rpm)
    };
    assert!(
        ExecutionCapabilities::new(
            ExecutionProvider::Podman,
            ExecutionClass::Container,
            offer.arch.clone(),
            vec![offer.arch.clone()],
            vec![offer],
        )
        .is_err()
    );

    let mut wire = wire_capabilities();
    wire["provider"] = json!("podman");
    wire["execution_class"] = json!("container");
    wire["offers"][0]["features"] = json!([]);
    assert!(serde_json::from_value::<ExecutionCapabilities>(wire).is_err());
}

fn wire_capabilities() -> Value {
    json!({
        "provider": "kvm",
        "execution_class": "kvm",
        "host_arch": "x86_64",
        "build_arches": ["x86_64"],
        "offers": [
            {
                "arch": "x86_64",
                "workload": {"kind": "package", "format": "rpm"},
                "features": ["pesign_followup"],
                "disk_classes": [
                    {"kind": "fixed", "bytes": 64},
                    {"kind": "dynamic", "min_bytes": 11, "max_bytes": 31, "step_bytes": 10}
                ]
            },
            {
                "arch": "x86_64",
                "workload": {
                    "kind": "yocto",
                    "executor": {"release": "scarthgap", "manifest_digest": digest(42)},
                    "task_schemas": [1],
                    "prepare_schemas": [1]
                },
                "features": [],
                "disk_classes": [{"kind": "fixed", "bytes": 64}]
            }
        ]
    })
}

#[test]
fn capability_serde_preserves_the_validated_wire_shape() {
    let wire = wire_capabilities();
    let decoded: ExecutionCapabilities =
        serde_json::from_value(wire.clone()).expect("valid wire capabilities");
    assert_eq!(
        serde_json::to_value(decoded).expect("serialize capabilities"),
        wire
    );
}

#[test]
fn capability_serde_rejects_invalid_preparation_schemas() {
    for schemas in [json!([0]), json!([2]), json!([1, 1])] {
        let mut wire = wire_capabilities();
        wire["offers"][1]["workload"]["prepare_schemas"] = schemas;
        assert!(serde_json::from_value::<ExecutionCapabilities>(wire).is_err());
    }
}

#[test]
fn serde_rejects_missing_unknown_malformed_and_illegal_capabilities() {
    let wire = wire_capabilities();
    for (parent, key) in [
        ("", "provider"),
        ("", "execution_class"),
        ("", "host_arch"),
        ("", "build_arches"),
        ("", "offers"),
        ("/offers/0", "arch"),
        ("/offers/0", "features"),
        ("/offers/0", "disk_classes"),
        ("/offers/0/workload", "format"),
        ("/offers/1/workload", "task_schemas"),
        ("/offers/1/workload/executor", "manifest_digest"),
    ] {
        let mut invalid = wire.clone();
        invalid
            .pointer_mut(parent)
            .expect("fixture path")
            .as_object_mut()
            .expect("fixture object")
            .remove(key)
            .expect("fixture field");
        assert!(
            serde_json::from_value::<ExecutionCapabilities>(invalid).is_err(),
            "missing {parent}/{key}"
        );
    }
    for object in [
        "",
        "/offers/0",
        "/offers/0/workload",
        "/offers/1/workload/executor",
        "/offers/0/disk_classes/0",
    ] {
        let mut invalid = wire.clone();
        invalid.pointer_mut(object).expect("fixture path")["unknown"] = json!(true);
        assert!(
            serde_json::from_value::<ExecutionCapabilities>(invalid).is_err(),
            "unknown field at {object}"
        );
    }
    for (field, value) in [
        ("/provider", json!("docker")),
        ("/execution_class", json!("kata")),
        ("/host_arch", json!("bad/arch")),
        ("/build_arches", json!([])),
        ("/build_arches", json!(["x86_64", "x86_64"])),
        ("/offers", json!([])),
        ("/offers", json!([wire["offers"][0], wire["offers"][0]])),
        ("/offers/0/arch", json!("aarch64")),
        ("/offers/0/workload/kind", json!("unknown")),
        ("/offers/0/workload/format", json!("deb")),
        ("/offers/0/features", json!(["unknown"])),
        (
            "/offers/0/features",
            json!(["pesign_followup", "pesign_followup"]),
        ),
        ("/offers/0/disk_classes", json!([])),
        (
            "/offers/0/disk_classes",
            json!([{"kind": "fixed", "bytes": 64}, {"kind": "fixed", "bytes": 64}]),
        ),
        ("/offers/0/disk_classes/0/bytes", json!(0)),
        ("/offers/0/disk_classes/0/bytes", json!(-1)),
        ("/offers/0/disk_classes/1/min_bytes", json!(0)),
        ("/offers/0/disk_classes/1/step_bytes", json!(0)),
        ("/offers/0/disk_classes/1/max_bytes", json!(10)),
        ("/offers/1/workload/task_schemas", json!([])),
        ("/offers/1/workload/task_schemas", json!([1, 1])),
        ("/offers/1/workload/task_schemas", json!([1, 3])),
    ] {
        let mut invalid = wire.clone();
        *invalid.pointer_mut(field).expect("fixture path") = value.clone();
        assert!(
            serde_json::from_value::<ExecutionCapabilities>(invalid).is_err(),
            "accepted {field} = {value}"
        );
    }
    let invalid = format!(r#"{{"provider":"kvm",{}"#, &wire.to_string()[1..]);
    assert!(
        serde_json::from_str::<ExecutionCapabilities>(&invalid).is_err(),
        "duplicate struct field"
    );
}

proptest! {
    #[test]
    fn tightening_policy_never_adds_offer_identities(
        extra in prop::collection::vec((0..FORMATS.len(), any::<bool>(), any::<bool>()), 0..8),
        extra_label in any::<bool>(),
    ) {
        let mut any = BTreeSet::new();
        let mut vm = BTreeSet::new();
        let mut kvm_only = BTreeSet::new();
        let mut tagged = BTreeSet::new();
        let mut more_tagged = BTreeSet::new();
        let mut signing = BTreeSet::new();
        let untagged = BTreeSet::new();
        let trusted = BTreeSet::from(["trusted".to_owned()]);
        let both = BTreeSet::from(["trusted".to_owned(), "extra".to_owned()]);
        let policy = |isolation_policy, capabilities| EffectivePolicy {
            isolation_policy, capabilities, ..EffectivePolicy::default()
        };
        for (env, (provider, class, _)) in ENVIRONMENTS.into_iter().enumerate() {
            // Each environment has two viable offers; only native KVM opts in to PESIGN.
            let mut opted_in = package(PackageFormat::Rpm);
            if provider == ExecutionProvider::Kvm {
                opted_in.features.push(PESIGN);
            }
            opted_in.disk_classes.push(DiskClass::Fixed { bytes: 128 });
            let mut offers = vec![package(PackageFormat::Rpm), opted_in];
            offers.extend(extra.iter().enumerate().map(|(index, &(format, pesign, disk_fits))| {
                let mut offer = package(FORMATS[format]);
                if pesign && provider == ExecutionProvider::Kvm && format == 0 {
                    offer.features.push(PESIGN);
                }
                offer.disk_classes.push(DiskClass::Fixed { bytes: 129 + index as u64 });
                if !disk_fits {
                    offer.disk_classes.remove(0);
                }
                offer
            }));
            let caps = capabilities(provider, class, offers);
            let labels = if !env.is_multiple_of(2) {
                &untagged
            } else if extra_label {
                &both
            } else {
                &trusted
            };
            let worker = session(&caps, labels);
            for offer in caps.offers() {
                for (matches, policy, features) in [
                    (&mut any, policy(IsolationPolicy::Any, BTreeSet::new()), &[][..]),
                    (&mut vm, policy(IsolationPolicy::Vm, BTreeSet::new()), &[][..]),
                    (&mut kvm_only, policy(IsolationPolicy::Kvm, BTreeSet::new()), &[][..]),
                    (&mut tagged, policy(IsolationPolicy::Any, trusted.clone()), &[][..]),
                    (&mut more_tagged, policy(IsolationPolicy::Any, both.clone()), &[][..]),
                    (&mut signing, policy(IsolationPolicy::Any, BTreeSet::new()), &[PESIGN][..]),
                ] {
                    let mut job = requirement(offer, &policy);
                    job.required_features = features;
                    if let Ok(selected) = worker.select(&job) {
                        let index = caps.offers().iter().position(|offer| ptr::eq(selected, offer))
                            .expect("selection must come from the advertised offers");
                        matches.insert((env, index));
                    }
                }
            }
        }
        prop_assert!(kvm_only.is_subset(&vm) && vm.is_subset(&any));
        prop_assert!(more_tagged.is_subset(&tagged) && tagged.is_subset(&any));
        prop_assert!(any.contains(&(1, 0)) && !vm.contains(&(1, 0)));
        prop_assert!(vm.contains(&(3, 0)) && !kvm_only.contains(&(3, 0)));
        prop_assert!(tagged.contains(&(0, 0)) && !tagged.contains(&(1, 0)));
        prop_assert_eq!(more_tagged.contains(&(0, 0)), extra_label);
        prop_assert!(signing.contains(&(0, 1)) && any.contains(&(0, 0)) && !signing.contains(&(0, 0)));
    }
}
