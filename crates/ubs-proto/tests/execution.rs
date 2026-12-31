use prost::Message;
use ubs_model::types::{
    DiskClass, ExecutionClass, ExecutionFeature, ExecutionOffer, ExecutionProvider,
    InvalidExecutionCapabilities, IsolationPolicy, OfferedWorkload, PackageFormat, YoctoExecutor,
    YoctoTaskSchema,
};
use ubs_model::yocto::YoctoRelease;
use ubs_proto::WORKER_PROTOCOL_REVISION;
use ubs_proto::execution::{
    ExecutionWireError, RESERVED_WORKLOAD_LABELS, Selection, decode_capabilities, encode_offer,
    offer_digest,
};
use ubs_proto::worker::v1 as wire;

fn package() -> Selection {
    Selection {
        provider: ExecutionProvider::Kvm,
        execution_class: ExecutionClass::Kvm,
        offer: ExecutionOffer {
            arch: "x86_64".parse().expect("arch"),
            workload: OfferedWorkload::Package {
                format: PackageFormat::Rpm,
            },
            profile_digest: "ab".repeat(32).parse().expect("profile digest"),
            features: vec![ExecutionFeature::PesignFollowup],
            disk_classes: vec![
                DiskClass::Dynamic {
                    min_bytes: 10,
                    max_bytes: 20,
                    step_bytes: 5,
                },
                DiskClass::Fixed { bytes: 30 },
            ],
        },
        required_features: vec![ExecutionFeature::PesignFollowup],
        isolation: IsolationPolicy::Vm,
        pool: "pool".into(),
    }
}

fn yocto() -> Selection {
    let mut selection = package();
    selection.offer.workload = OfferedWorkload::Yocto {
        executor: YoctoExecutor {
            release: YoctoRelease::Scarthgap,
            manifest_digest: "cd".repeat(32).parse().expect("manifest digest"),
        },
        task_schemas: vec![YoctoTaskSchema::V2, YoctoTaskSchema::V1],
    };
    selection.offer.features.clear();
    selection.required_features.clear();
    selection
}

fn hello() -> wire::Hello {
    wire::Hello {
        protocol_revision: WORKER_PROTOCOL_REVISION,
        hostarch: "x86_64".into(),
        buildarch: vec!["x86_64".into()],
        provider: wire::ExecutionProvider::Kvm.into(),
        execution_class: wire::ExecutionClass::Kvm.into(),
        offers: vec![encode_offer(&package().offer), encode_offer(&yocto().offer)],
        ..Default::default()
    }
}

#[test]
fn capabilities_preserve_full_offers_and_reject_invalid_session_declarations() {
    let original = hello();
    let encoded = original.encode_to_vec();
    let decoded = wire::Hello::decode(encoded.as_slice()).expect("hello wire bytes");
    let capabilities = decode_capabilities(&decoded).expect("session declaration");
    assert_eq!(capabilities.offers(), &[package().offer, yocto().offer]);

    use ExecutionWireError::{Capabilities, InvalidField, Revision};
    use InvalidExecutionCapabilities::{DuplicateOffer, EmptyOffers, OfferArch, ProviderClass};

    let mut candidate = original.clone();
    candidate.protocol_revision = WORKER_PROTOCOL_REVISION - 1;
    assert_eq!(decode_capabilities(&candidate), Err(Revision));
    candidate.protocol_revision = WORKER_PROTOCOL_REVISION + 1;
    assert_eq!(decode_capabilities(&candidate), Err(Revision));

    let mut candidate = original.clone();
    candidate.provider = i32::MAX;
    assert_eq!(
        decode_capabilities(&candidate),
        Err(InvalidField("provider"))
    );
    candidate.provider = wire::ExecutionProvider::Kvm.into();
    candidate.execution_class = wire::ExecutionClass::Container.into();
    assert_eq!(
        decode_capabilities(&candidate),
        Err(Capabilities(ProviderClass))
    );

    let mut candidate = original.clone();
    candidate.offers.clear();
    assert_eq!(
        decode_capabilities(&candidate),
        Err(Capabilities(EmptyOffers))
    );
    candidate.offers = vec![original.offers[0].clone(); 2];
    assert_eq!(
        decode_capabilities(&candidate),
        Err(Capabilities(DuplicateOffer))
    );
    candidate.offers.pop();
    candidate.offers[0].arch = "aarch64".into();
    assert_eq!(
        decode_capabilities(&candidate),
        Err(Capabilities(OfferArch))
    );

    let mut candidate = original;
    for &label in RESERVED_WORKLOAD_LABELS {
        candidate.capabilities = vec![label.into()];
        assert_eq!(
            decode_capabilities(&candidate),
            Err(InvalidField("capabilities"))
        );
    }
}

#[test]
fn selection_requires_a_valid_workload_and_self_consistent_policy() {
    use ExecutionWireError::{Capabilities, InvalidField, Isolation, RequiredFeatures};
    use InvalidExecutionCapabilities::{DiskClasses, TaskSchemas};

    let valid = package().to_wire();
    assert_eq!(Selection::from_wire(&valid), Ok(package()));
    assert_eq!(Selection::from_wire(&yocto().to_wire()), Ok(yocto()));

    let mut candidate = valid.clone();
    candidate.offer = None;
    assert_eq!(Selection::from_wire(&candidate), Err(InvalidField("offer")));
    candidate.offer = Some(encode_offer(&package().offer));
    candidate.required_features.push(i32::MAX);
    assert_eq!(
        Selection::from_wire(&candidate),
        Err(InvalidField("features"))
    );
    candidate.required_features.pop();
    candidate
        .required_features
        .push(wire::ExecutionFeature::PesignFollowup.into());
    assert_eq!(Selection::from_wire(&candidate), Err(RequiredFeatures));
    candidate.required_features.pop();
    let offer = candidate.offer.as_mut().expect("offer");
    offer.features.clear();
    assert_eq!(Selection::from_wire(&candidate), Err(RequiredFeatures));

    let mut candidate = valid;
    candidate.pool.clear();
    assert_eq!(Selection::from_wire(&candidate), Err(InvalidField("pool")));
    candidate.pool = "pool".into();
    candidate.provider = wire::ExecutionProvider::Kubernetes.into();
    candidate.execution_class = wire::ExecutionClass::Kata.into();
    candidate.isolation = wire::IsolationPolicy::Kvm.into();
    assert_eq!(Selection::from_wire(&candidate), Err(Isolation));

    let mut candidate = yocto().to_wire();
    let offer = candidate.offer.as_mut().expect("offer");
    offer.format = wire::PackageFormat::Rpm.into();
    assert_eq!(
        Selection::from_wire(&candidate),
        Err(InvalidField("workload"))
    );
    let offer = candidate.offer.as_mut().expect("offer");
    offer.format = wire::PackageFormat::Unspecified.into();
    offer.yocto.as_mut().expect("Yocto offer").task_schemas = vec![3];
    assert_eq!(
        Selection::from_wire(&candidate),
        Err(InvalidField("yocto.task_schemas"))
    );
    let offer = candidate.offer.as_mut().expect("offer");
    offer.yocto.as_mut().expect("Yocto offer").task_schemas = vec![2, 2];
    assert_eq!(
        Selection::from_wire(&candidate),
        Err(Capabilities(TaskSchemas))
    );
    let offer = candidate.offer.as_mut().expect("offer");
    offer.yocto.as_mut().expect("Yocto offer").task_schemas = vec![1, 2];
    offer.disk_classes[0].fixed_bytes = 1;
    assert_eq!(
        Selection::from_wire(&candidate),
        Err(InvalidField("disk_classes"))
    );
    let offer = candidate.offer.as_mut().expect("offer");
    offer.disk_classes[0].fixed_bytes = 0;
    offer.disk_classes[0]
        .dynamic
        .as_mut()
        .expect("range")
        .step_bytes = 0;
    assert_eq!(
        Selection::from_wire(&candidate),
        Err(Capabilities(DiskClasses))
    );
}

#[test]
fn canonical_selection_and_offer_digests_bind_fixed_wire_independent_vectors() {
    // These fingerprints pin the documented canonical preimages, not a prost encoding.
    let pkg = package();
    assert_eq!(
        &pkg.digest(),
        b"\x05\x1e\x08\x1a\x0b\xc0\xd3\x6e\xd9\x8c\xde\x73\xe8\x4b\x70\xcf\
          \x0a\xae\x24\x72\x75\xdd\x94\xf7\x7a\x6c\xd2\xc5\x9c\x49\xe9\x54",
    );
    assert_eq!(
        &offer_digest(&pkg.offer),
        b"\x94\x6b\xae\x55\x70\xa2\x9d\x57\xde\x48\x36\xff\x37\x8b\xf5\x00\
          \x5d\x5e\xc0\x71\xb1\xd9\x95\xb2\xf6\xfd\xc1\x39\x18\xd2\xd2\x7d",
    );

    let yocto = yocto();
    assert_eq!(
        &yocto.digest(),
        b"\x0a\x37\x2a\x50\x6b\xab\x6e\x90\xd3\x89\x1b\xcc\x30\x1d\x56\x70\
          \x54\x0a\xd7\x15\x0d\xae\xdf\xcb\xfa\x29\x77\x65\x81\x6b\x6c\xa6",
    );
    assert_eq!(
        &offer_digest(&yocto.offer),
        b"\x5e\x7d\x56\xa3\x51\xbc\x0e\x5c\x51\xcb\x46\x32\x80\xd3\x41\x37\
          \xb3\x9e\xf0\x6f\x0e\x7e\x00\x0d\xd7\xd6\xd8\x93\xe7\x96\x11\x71",
    );

    let mut reordered = yocto.clone();
    reordered.offer.disk_classes.reverse();
    let OfferedWorkload::Yocto { task_schemas, .. } = &mut reordered.offer.workload else {
        unreachable!("Yocto fixture")
    };
    task_schemas.reverse();
    assert_eq!(reordered.digest(), yocto.digest());
    if let OfferedWorkload::Yocto { task_schemas, .. } = &mut reordered.offer.workload {
        task_schemas.push(YoctoTaskSchema::V1);
    }
    assert_eq!(reordered.digest(), yocto.digest());
    assert!(Selection::from_wire(&reordered.to_wire()).is_err());

    let mut changed = pkg.clone();
    changed.required_features.clear();
    assert_ne!(changed.digest(), pkg.digest());
    changed.required_features = pkg.required_features.clone();
    changed.pool.push('2');
    assert_ne!(changed.digest(), pkg.digest());

    changed.offer.disk_classes[1] = DiskClass::Fixed { bytes: 31 };
    assert_ne!(offer_digest(&changed.offer), offer_digest(&pkg.offer));
}
