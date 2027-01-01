use serde_json::json;
use ubs_model::scc::{OnLimit, PolicyError, PolicyMode, PolicyOptions};
use ubs_model::xml::{ProjectMeta, XmlError, from_str_strict, to_string};

#[test]
fn distinguishes_explicit_defaults_and_empty_lists_from_omission() {
    let implicit: PolicyOptions = serde_json::from_value(json!({})).expect("default policy");
    let options = json!({
        "mode": "legacy",
        "max_waves": 2,
        "on_limit": "held",
        "required_local_producers": []
    });
    let explicit: PolicyOptions = serde_json::from_value(options.clone()).expect("explicit policy");
    let effective = implicit.effective();
    assert_eq!(effective.mode, PolicyMode::Legacy);
    assert_eq!(effective.max_waves.get(), 2);
    assert_eq!(effective.on_limit, OnLimit::Held);
    assert_eq!(explicit.effective(), effective);
    assert_ne!(explicit, implicit);
    assert_eq!(
        serde_json::to_value(explicit).expect("encode policy"),
        options
    );
    assert_eq!(
        serde_json::to_value(implicit).expect("encode policy"),
        json!({})
    );
}

#[test]
fn wave_limits_are_validated_on_decode() {
    for limit in [1_u8, 2, 16] {
        let explicit: PolicyOptions =
            serde_json::from_value(json!({"max_waves": limit, "on_limit": "discard"}))
                .expect("valid wave budget");
        let effective = explicit.effective();
        assert_eq!(effective.max_waves.get(), limit);
        assert_eq!(effective.on_limit, OnLimit::Discard);
    }
    for limit in [-1, 0, 17, 256] {
        assert!(serde_json::from_value::<PolicyOptions>(json!({"max_waves": limit})).is_err());
    }
}

#[test]
fn seed_selectors_must_name_an_ordinary_member_in_an_exact_local_target() {
    let project = "Factory".parse().expect("valid project");
    for (target, producer, expected) in [
        ("Factory/standard/x86_64", "example:libs", Ok(())),
        (
            "Factory/*/x86_64",
            "example",
            Err(PolicyError::InexactSelector),
        ),
        (
            "Other/standard/x86_64",
            "example",
            Err(PolicyError::ForeignProject),
        ),
        (
            "Factory/standard/x86_64",
            "_product:installer",
            Err(PolicyError::InexactSelector),
        ),
    ] {
        let policy: PolicyOptions = serde_json::from_value(json!({
            "required_local_producers": [{"target": target, "producer": producer}]
        }))
        .expect("well-formed selector");
        assert_eq!(policy.validate(&project), expected);
    }
    assert!(
        serde_json::from_value::<PolicyOptions>(json!({
            "required_local_producers": [{"target": "Factory/standard", "producer": "example"}]
        }))
        .is_err()
    );
}

#[test]
fn policy_stays_out_of_project_metadata_xml() {
    let input = r#"<project name="demo"><title>Demo</title><description/><repository name="standard"><arch>x86_64</arch></repository></project>"#;
    let project: ProjectMeta = from_str_strict(input).expect("ordinary project metadata");
    let canonical = to_string(&project).expect("encode project metadata");
    let attempt = canonical.replace(
        "</project>",
        "<scc_policy mode=\"bounded\" max_waves=\"1\"/></project>",
    );
    assert!(matches!(
        from_str_strict::<ProjectMeta>(&attempt),
        Err(XmlError::Unsupported { .. })
    ));
}
