use std::fmt::Write as _;

use proptest::prelude::*;
use serde_json::{Value, json};
use ubs_model::yocto::{
    LayerPath, YoctoConfig, YoctoConfigError, YoctoFeedFormat, YoctoJobSpec, YoctoJobSpecError,
    YoctoPackageKind, YoctoRelease, YoctoRole,
};

const BASE: &str = "\
version: 1
release: scarthgap
bitbake: {project: home:alice:bitbake}
distro: poky
repositories:
  rpi5: {machine: raspberrypi5}
targets: [core-image-minimal, 'core-image-minimal:do_populate_sdk', virtual/kernel]
";
const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

#[test]
fn parses_all_composition_fields_and_preserves_literal_conf() {
    let text = format!(
        "{BASE}feed: {{enabled: true, format: rpm}}\npins:\n  home:alice:meta: {SHA}\n\
         conf: |\n  # !text &anchor *alias\n  EXTRA_IMAGE_FEATURES += \"debug-tweaks\"\n"
    );
    let config = YoctoConfig::parse(&text).expect("valid composition");
    assert_eq!(config.release, YoctoRelease::Scarthgap);
    assert_eq!(config.bitbake.project.as_str(), "home:alice:bitbake");
    assert_eq!(
        config
            .repositories
            .values()
            .next()
            .expect("repository")
            .machine,
        "raspberrypi5"
    );
    assert_eq!(
        config.targets,
        [
            "core-image-minimal",
            "core-image-minimal:do_populate_sdk",
            "virtual/kernel"
        ]
    );
    let feed = config.feed.expect("configured feed");
    assert!(feed.enabled);
    assert_eq!(feed.format, YoctoFeedFormat::Rpm);
    assert_eq!(
        config.pins.values().next().expect("valid pin").as_str(),
        SHA
    );
    assert_eq!(
        config.conf.as_deref(),
        Some("# !text &anchor *alias\nEXTRA_IMAGE_FEATURES += \"debug-tweaks\"\n")
    );
}

#[test]
fn package_recipe_bindings_identify_the_layer_and_recipe_not_the_pn() {
    let text = format!(
        "{BASE}package_recipes:\n  kernel-policy: {{layer: Core, recipe_path: meta/linux.bb}}\n"
    );
    let config = YoctoConfig::parse(&text).expect("valid binding");
    let layer = "Core".parse().unwrap();
    let path = "meta/linux.bb".parse().unwrap();
    assert_eq!(
        config
            .package_for_recipe(&layer, &path)
            .map(|name| name.as_str()),
        Some("kernel-policy")
    );
    assert!(
        config
            .package_for_recipe(&"Other".parse().unwrap(), &path)
            .is_none()
    );
    assert!(
        config
            .package_for_recipe(&layer, &"other/linux.bb".parse().unwrap())
            .is_none()
    );
    let duplicate =
        format!("{text}  another-package: {{layer: Core, recipe_path: meta/linux.bb}}\n");
    assert_eq!(
        YoctoConfig::parse(&duplicate),
        Err(YoctoConfigError::PackageRecipes)
    );
    assert_eq!(
        YoctoConfig::parse(&text.replace(".bb}", ".bbappend}")),
        Err(YoctoConfigError::PackageRecipes)
    );
}

#[test]
fn rejects_ambiguous_yaml_and_unknown_fields_without_echoing_input() {
    for (old, new) in [
        ("distro: poky", "distro: &secret poky"),
        ("distro: poky", "distro: *secret"),
        ("distro: poky", "distro: !secret poky"),
        ("distro: poky", "distro: !!str secret"),
        ("distro: poky", "distro: ! secret"),
        ("distro: poky", "!secret distro: poky"),
        ("distro: poky", "distro: poky\nsecret: test"),
        ("distro: poky", "<<: {secret: test}\ndistro: poky"),
        ("distro: poky", "distro: poky\n'distro': secret"),
        ("home:alice:bitbake}", "home:alice:bitbake, secret: test}"),
        (
            "machine: raspberrypi5}",
            "machine: raspberrypi5, secret: test}",
        ),
        (
            "machine: raspberrypi5}",
            "machine: raspberrypi5}\n  'rpi5': {machine: secret}",
        ),
    ] {
        let error = YoctoConfig::parse(&BASE.replace(old, new)).expect_err(new);
        assert!(!error.to_string().contains("secret"), "{error}");
    }
    assert!(YoctoConfig::parse(&format!("{BASE}---\n{BASE}")).is_err());
    assert!(
        YoctoConfig::parse(&format!(
            "{BASE}feed: {{enabled: false, format: ipk, secret: test}}\n"
        ))
        .is_err()
    );
    assert!(
        YoctoConfig::parse(&format!(
            "{BASE}pins: {{home:alice:meta: {SHA}, 'home:alice:meta': {SHA}}}\n"
        ))
        .is_err()
    );
}

#[test]
fn validates_targets_identifiers_versions_and_booleans() {
    for (old, new) in [
        ("version: 1", "version: 2"),
        ("scarthgap", "kirkstone"),
        ("scarthgap", "dunfell"),
        ("scarthgap", "{scarthgap: null}"),
        ("distro: poky", "distro: '-poky'"),
        ("distro: poky", "distro: pöky"),
        ("raspberrypi5", "_qemu"),
        ("virtual/kernel", "other/kernel"),
        ("virtual/kernel", "virtual/"),
        ("do_populate_sdk", "populate_sdk"),
        ("do_populate_sdk", "do_"),
        ("do_populate_sdk", "do_populate_sdk:do_build"),
    ] {
        assert!(
            YoctoConfig::parse(&BASE.replace(old, new)).is_err(),
            "{new}"
        );
    }
    for value in ["1", "yes", "off", "'true'", "\"false\""] {
        let text = format!("{BASE}feed: {{enabled: {value}, format: ipk}}\n");
        assert!(YoctoConfig::parse(&text).is_err(), "{value}");
    }
    let text = format!("{BASE}feed: {{enabled: false, format: ipk}}\n");
    assert!(
        !YoctoConfig::parse(&text)
            .expect("valid feed")
            .feed
            .expect("feed")
            .enabled
    );
    let text = format!("{BASE}pins: {{home:alice:meta: NOT-A-COMMIT}}\n");
    assert!(YoctoConfig::parse(&text).is_err());
}

#[test]
fn rejects_future_versions_before_decoding_v1_fields() {
    let future = "release: {future: v2}\nfuture_repositories: [example]\nversion: 2\n";
    assert_eq!(YoctoConfig::parse(future), Err(YoctoConfigError::Version));
    let invalid_v1 = future.replace("version: 2", "version: 1");
    assert_eq!(
        YoctoConfig::parse(&invalid_v1),
        Err(YoctoConfigError::Schema)
    );
}

#[test]
fn enforces_document_and_collection_limits() {
    let too_large = format!("{BASE}#{}", " ".repeat(256 * 1024));
    assert_eq!(
        YoctoConfig::parse(&too_large),
        Err(YoctoConfigError::DocumentSize)
    );
    let max_conf = format!("{BASE}conf: |-\n  {}\n", "x".repeat(64 * 1024));
    assert_eq!(
        YoctoConfig::parse(&max_conf)
            .expect("maximum conf")
            .conf
            .expect("conf")
            .len(),
        64 * 1024
    );
    let too_large_conf = max_conf.replace("|-", "|");
    assert_eq!(
        YoctoConfig::parse(&too_large_conf),
        Err(YoctoConfigError::ConfSize)
    );

    let too_deep = format!("{BASE}conf: [[[[[[[[x]]]]]]]]\n");
    assert_eq!(YoctoConfig::parse(&too_deep), Err(YoctoConfigError::Depth));

    let mut targets = BASE
        .split("targets:")
        .next()
        .expect("configuration")
        .to_owned();
    targets.push_str("targets:\n");
    for index in 0..256 {
        writeln!(targets, "  - target-{index}").expect("write target");
    }
    assert!(YoctoConfig::parse(&targets).is_ok());
    targets.push_str("  - another\n");
    assert_eq!(YoctoConfig::parse(&targets), Err(YoctoConfigError::Targets));

    let mut pins = format!("{BASE}pins:\n");
    for index in 0..257 {
        writeln!(pins, "  pin-{index}: {SHA}").expect("write pin");
    }
    assert_eq!(YoctoConfig::parse(&pins), Err(YoctoConfigError::Pins));

    let mut repositories = BASE.replace("  rpi5: {machine: raspberrypi5}\n", "");
    let mut entries = String::new();
    for index in 0..65 {
        writeln!(entries, "  repo-{index}: {{machine: qemu}}").expect("write repository");
    }
    repositories = repositories.replace("repositories:\n", &format!("repositories:\n{entries}"));
    assert_eq!(
        YoctoConfig::parse(&repositories),
        Err(YoctoConfigError::Repositories)
    );
}

#[test]
fn validates_layer_paths_and_yocto_kinds() {
    assert_eq!(
        "meta/board"
            .parse::<LayerPath>()
            .expect("valid path")
            .as_str(),
        "meta/board"
    );
    for path in [
        "",
        ".",
        "..",
        "-meta",
        "/meta",
        "meta/",
        "meta//board",
        "meta/../board",
        "meta/./board",
        "meta\\board",
        "meta/\tboard",
    ] {
        assert!(path.parse::<LayerPath>().is_err(), "{path:?}");
    }
    assert_eq!("layer".parse(), Ok(YoctoRole::Layer));
    assert_eq!("bitbake".parse(), Ok(YoctoRole::Bitbake));
    assert_eq!(YoctoRole::Composition.as_str(), "composition");
    assert!("Layer".parse::<YoctoRole>().is_err());
    assert_eq!("recipe".parse(), Ok(YoctoPackageKind::Recipe));
    assert_eq!("append".parse(), Ok(YoctoPackageKind::Append));
    assert_eq!(YoctoPackageKind::Image.as_str(), "image");
    assert_eq!(YoctoPackageKind::Sdk.as_str(), "sdk");
    assert!("source".parse::<YoctoPackageKind>().is_err());
}

fn job_json() -> Value {
    json!({
        "version": 1,
        "plan_id": 49,
        "mode": "batch",
        "execution": {
            "release": "scarthgap",
            "executor_image": format!("sha256:{}", "1".repeat(64)),
            "context_digest": "2".repeat(64),
            "bitbake": {"project": "Base:Bitbake", "snapshot_id": 3, "commit": SHA},
            "core_project": null,
            "layers": [],
            "machine": "raspberrypi5",
            "distro": "poky",
            "local_conf": "",
            "targets": ["core-image-minimal"],
            "revisions": {},
            "domain_chain": [4],
        },
        "check_policy": {"project_enabled": true, "overrides": []},
    })
}

#[test]
fn yocto_job_requires_check_policy_and_preserves_recipe_overrides() {
    let mut input = job_json();
    let mut missing = input.clone();
    missing.as_object_mut().unwrap().remove("check_policy");
    assert!(serde_json::from_value::<YoctoJobSpec>(missing).is_err());

    let spec = serde_json::from_value::<YoctoJobSpec>(input.clone()).expect("job");
    assert_eq!(spec.check_policy, Default::default());
    assert!(
        !spec
            .execution
            .as_ref()
            .expect("frozen execution")
            .feed_enabled
    );
    assert_eq!(spec.validate(), Ok(()));
    assert_eq!(serde_json::to_value(spec).unwrap(), input);

    input["execution"]["feed_enabled"] = json!(true);
    let first = json!({"layer": "Base:Layer", "recipe_path": "recipes/dep.bb", "enabled": true});
    let second = json!({"layer": "Other:Layer", "recipe_path": "recipes/dep.bb", "enabled": false});
    input["check_policy"] = json!({"project_enabled": false, "overrides": [first, second]});
    let spec = serde_json::from_value::<YoctoJobSpec>(input.clone()).expect("job with policy");
    assert!(
        spec.execution
            .as_ref()
            .expect("feed execution")
            .feed_enabled
    );
    assert_eq!(spec.validate(), Ok(()));
    assert_eq!(serde_json::to_value(spec).unwrap(), input);

    for overrides in [json!([first, first]), json!([second, first])] {
        input["check_policy"]["overrides"] = overrides;
        let spec = serde_json::from_value::<YoctoJobSpec>(input.clone()).expect("valid identities");
        assert_eq!(spec.validate(), Err(YoctoJobSpecError::CheckOverrideOrder));
    }
    for policy in [
        json!({"overrides": []}),
        json!({"project_enabled": true}),
        json!({"project_enabled": true, "overrides": [{"layer": "Base:Layer", "recipe_path": "../dep.bb", "enabled": true}]}),
        json!(null),
    ] {
        input["check_policy"] = policy;
        assert!(serde_json::from_value::<YoctoJobSpec>(input.clone()).is_err());
    }
}

proptest! {
    #[test]
    fn arbitrary_yaml_and_utf8_bytes_do_not_panic(
        text in any::<String>(),
        bytes in proptest::collection::vec(any::<u8>(), 0..256),
    ) {
        let _ = YoctoConfig::parse(&text);
        let _ = text.parse::<LayerPath>();
        let _ = YoctoConfig::parse(&String::from_utf8_lossy(&bytes));
        if let Ok(valid) = std::str::from_utf8(&bytes) {
            let _ = YoctoConfig::parse(valid);
        }
    }
}
