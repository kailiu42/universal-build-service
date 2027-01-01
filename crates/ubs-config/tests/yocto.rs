use std::fs;

use serde_json::{Value, json};
use tempfile::tempdir;
use ubs_config::components::SchedulerConfig;
use ubs_config::{Component, ConfigError, EnvSource, FileSource, LoadOptions, load, schema};
use ubs_model::types::Prp;

fn scheduler() -> Value {
    json!({
        "database": {"url": "postgresql://ubs@db.example.test/ubs"},
        "redis": {"url": "redis://redis.example.test/"},
        "scheduler": {"arch": "x86_64", "solv_cache_dir": "/var/cache/ubs/solv"}
    })
}

fn yocto() -> Value {
    json!({
        "endpoint": "https://cache.example.test/",
        "scarthgap": executor('b', 2, "OE:Scarthgap"),
        "autorev_overrides": {"My:Project/frozen": 0, "My:Project/fast": 30}
    })
}

fn executor(hex: char, snapshot: i64, project: &str) -> Value {
    json!({
        "digest": format!("sha256:{}", hex.to_string().repeat(64)),
        "core_project": project,
        "core_snapshot_id": snapshot,
        "core_commit": hex.to_string().repeat(40)
    })
}

fn load_config(config: &Value) -> Result<SchedulerConfig, ConfigError> {
    let dir = tempdir().expect("config directory");
    let path = dir.path().join("scheduler.yaml");
    fs::write(&path, config.to_string()).expect("write scheduler config");
    load(&LoadOptions {
        file: FileSource::Path(path),
        env: EnvSource::Vars(Default::default()),
        ..LoadOptions::default()
    })
}

#[test]
fn yocto_is_opt_in_and_accepts_a_zero_repository_interval() {
    let mut config = scheduler();
    assert!(load_config(&config).unwrap().scheduler.yocto.is_none());
    config["scheduler"]["yocto"] = yocto();
    let settings = load_config(&config)
        .expect("valid scheduler configuration")
        .scheduler
        .yocto
        .expect("Yocto configured");
    assert_eq!(settings.autorev_interval_secs, 900);
    let frozen: Prp = "My:Project/frozen".parse().unwrap();
    let fast: Prp = "My:Project/fast".parse().unwrap();
    assert_eq!(settings.autorev_overrides[&frozen], 0);
    assert_eq!(settings.autorev_overrides[&fast], 30);
    assert_eq!(settings.scarthgap.digest.as_str(), "b".repeat(64));
    assert_eq!(settings.scarthgap.core_snapshot_id, 2);
}

#[test]
fn scheduler_rejects_removed_yocto_configuration() {
    let validator =
        jsonschema::validator_for(&schema(Component::Scheduler)).expect("compile scheduler schema");
    let mut config = scheduler();
    for (field, value) in [
        ("kirkstone", executor('a', 1, "OE:Kirkstone")),
        ("precise_overrides", json!({})),
        ("max_batch_rounds", json!(3)),
    ] {
        let mut settings = yocto();
        settings[field] = value;
        config["scheduler"]["yocto"] = settings;
        assert!(!validator.is_valid(&config), "schema accepted {field}");
        assert!(load_config(&config).is_err(), "loader accepted {field}");
    }
}

#[test]
fn yocto_rejects_untrusted_origins_and_bad_executor_or_repository_pins() {
    let mut config = scheduler();
    for (pointer, invalid) in [
        (
            "/endpoint",
            json!("https://user:secret@cache.example.test/"),
        ),
        ("/endpoint", json!("http://cache.example.test/")),
        (
            "/endpoint",
            json!("https://cache.example.test/another-path/"),
        ),
        ("/token_file", json!("relative-token")),
        ("/ca_file", json!("relative-ca")),
        ("/scarthgap/digest", json!("a".repeat(64))),
        ("/scarthgap/core_commit", json!("main")),
        ("/scarthgap/core_snapshot_id", json!(0)),
        ("/autorev_overrides", json!({"missing-repository": 0})),
    ] {
        let mut settings = yocto();
        if let Some(field) = settings.pointer_mut(pointer) {
            *field = invalid;
        } else {
            settings[&pointer[1..]] = invalid;
        }
        config["scheduler"]["yocto"] = settings;
        assert!(load_config(&config).is_err(), "invalid {pointer}");
    }
}

#[test]
fn scheduler_schema_requires_a_complete_scarthgap_executor() {
    let validator =
        jsonschema::validator_for(&schema(Component::Scheduler)).expect("compile scheduler schema");
    let mut config = scheduler();
    assert!(validator.is_valid(&config));
    config["scheduler"]["yocto"] = yocto();
    assert!(validator.is_valid(&config));
    for field in ["digest", "core_project", "core_snapshot_id", "core_commit"] {
        config["scheduler"]["yocto"]["scarthgap"]
            .as_object_mut()
            .expect("executor profile")
            .remove(field);
        assert!(!validator.is_valid(&config), "missing scarthgap.{field}");
        config["scheduler"]["yocto"] = yocto();
    }
    config["scheduler"]["yocto"]
        .as_object_mut()
        .expect("Yocto settings")
        .remove("scarthgap");
    assert!(!validator.is_valid(&config), "missing scarthgap");
}
