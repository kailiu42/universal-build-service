use prost::Message;
use ubs_model::types::{
    DiskClass, ExecutionClass, ExecutionFeature, ExecutionOffer, ExecutionProvider,
    ExecutionProviderPolicy, InvalidExecutionCapabilities, OfferedWorkload, PackageFormat,
    YoctoExecutor,
};
use ubs_model::yocto::YoctoRelease;
use ubs_proto::WORKER_PROTOCOL_REVISION;
use ubs_proto::execution::{
    ExecutionWireError, RESERVED_WORKLOAD_LABELS, Selection, decode_capabilities, encode_offer,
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
        execution_provider: ExecutionProviderPolicy::Kvm,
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
        prepare_schemas: Vec::new(),
    };
    selection.offer.features.clear();
    selection.required_features.clear();
    selection
}

#[test]
fn preparation_support_is_bound_to_the_selection() {
    let build = yocto();
    let mut prepare = build.clone();
    let OfferedWorkload::Yocto {
        prepare_schemas, ..
    } = &mut prepare.offer.workload
    else {
        unreachable!("Yocto fixture");
    };
    prepare_schemas.push(1);

    let decoded = Selection::from_wire(&prepare.to_wire()).unwrap();
    assert_eq!(decoded, prepare);
    assert_ne!(decoded, build);
    let mut retired = prepare.to_wire();
    retired
        .offer
        .as_mut()
        .unwrap()
        .yocto
        .as_mut()
        .unwrap()
        .release = 1;
    assert!(Selection::from_wire(&retired).is_err());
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
    let mut different_disk = package().offer;
    different_disk.disk_classes = vec![DiskClass::Fixed { bytes: 45 }];
    candidate.offers[1] = encode_offer(&different_disk);
    assert_eq!(
        decode_capabilities(&candidate)
            .expect("distinct offers")
            .offers(),
        &[package().offer, different_disk],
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
    use ExecutionWireError::{Capabilities, InvalidField, ProviderPolicy, RequiredFeatures};
    use InvalidExecutionCapabilities::{DiskClasses, PrepareSchemas};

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
    candidate.execution_provider = wire::ExecutionProviderPolicy::Kvm.into();
    assert_eq!(Selection::from_wire(&candidate), Err(ProviderPolicy));
    candidate.execution_provider = i32::MAX;
    assert_eq!(
        Selection::from_wire(&candidate),
        Err(InvalidField("execution_provider"))
    );

    let mut candidate = yocto().to_wire();
    let offer = candidate.offer.as_mut().expect("offer");
    offer.format = wire::PackageFormat::Rpm.into();
    assert_eq!(
        Selection::from_wire(&candidate),
        Err(InvalidField("workload"))
    );
    let offer = candidate.offer.as_mut().expect("offer");
    offer.format = wire::PackageFormat::Unspecified.into();
    offer.yocto.as_mut().expect("Yocto offer").prepare_schemas = vec![2];
    assert_eq!(
        Selection::from_wire(&candidate),
        Err(Capabilities(PrepareSchemas))
    );
    let offer = candidate.offer.as_mut().expect("offer");
    offer.yocto.as_mut().expect("Yocto offer").prepare_schemas = vec![1];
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
fn legacy_assignment_cannot_supply_the_execution_provider_policy() {
    let mut selection = package().to_wire();
    selection.execution_provider = wire::ExecutionProviderPolicy::Unspecified.into();
    let mut legacy = selection.encode_to_vec();
    // Old field 5 held ISOLATION_POLICY_VM (2), now the value for explicit KVM.
    legacy.extend_from_slice(&[5 << 3, 2]);
    let decoded = wire::ExecutionSelection::decode(legacy.as_slice()).expect("decode old message");
    assert_eq!(
        Selection::from_wire(&decoded),
        Err(ExecutionWireError::InvalidField("execution_provider"))
    );
}

#[test]
fn execution_offer_keeps_surviving_wire_tags_and_ignores_retired_tag_four() {
    let encoded = b"\x0a\x06x86_64\x10\x01\x18\x01\x2a\x01\x01\
                    \x32\x08\x12\x06\x08\x0a\x10\x14\x18\x05\x32\x02\x08\x1e";
    let with_retired_tag = [&encoded[..], &b"\x22\x01x"[..]].concat();
    let decoded =
        wire::ExecutionOffer::decode(with_retired_tag.as_slice()).expect("ignore retired tag 4");
    assert_eq!(decoded, encode_offer(&package().offer));
    assert_eq!(decoded.encode_to_vec().as_slice(), encoded);
}
