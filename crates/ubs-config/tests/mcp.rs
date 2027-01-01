use std::io::Write as _;
use std::path::Path;

use serde_json::{Value, json};
use tempfile::NamedTempFile;
use ubs_config::{
    ConfigError, EnvSource, FileSource, LoadOptions,
    components::{ApiConfig, McpConfig},
    load,
};

const API_YAML: &str = "\
database:
  url: postgresql://ubs@postgres.example.test/ubs
  max_connections: 8
  min_connections: 1
  acquire_timeout: 5s
redis:
  url: rediss://valkey.example.test/0
public:
  domain_mode: single
  api_url: https://api.example.test
oidc:
  issuer: https://idp.example.test/realms/ubs
  clock_skew: 15s
  jwks_cache_ttl: 10m
";
const ROOT: &str = "https://mcp.example.test";
const PATH_KEYS: [&str; 3] = ["cert_file", "key_file", "client_ca_file"];

fn listener(resource: &str) -> Value {
    json!({
        "listen": "127.0.0.1:8443",
        "cert_file": "not-mounted/server.crt",
        "key_file": "not-mounted/server.key",
        "client_ca_file": "not-mounted/workload-ca.crt",
        "resource": resource,
    })
}

fn load_api(mcp: Option<&Value>, audiences: &[&str]) -> Result<ApiConfig, ConfigError> {
    let mut file = NamedTempFile::new().expect("create config file");
    writeln!(file, "{API_YAML}  audiences: {}", json!(audiences)).expect("write API config");
    if let Some(mcp) = mcp {
        writeln!(file, "mcp: {mcp}").expect("write MCP config");
    }
    let options = LoadOptions {
        file: FileSource::Path(file.path().to_owned()),
        env: EnvSource::None,
        ..LoadOptions::default()
    };
    load(&options)
}

fn assert_issue(error: &ConfigError, path: &str) {
    let [issue] = error.issues() else {
        panic!("expected one issue at {path}: {error}");
    };
    assert_eq!(issue.path(), path, "{error}");
}

#[test]
fn old_api_config_loads_with_mcp_disabled() {
    let api = load_api(None, &[ROOT]).expect("load API without MCP");
    assert!(api.mcp.is_none());
}

#[test]
fn mcp_loads_without_opening_tls_files() {
    let api = load_api(Some(&listener(ROOT)), &["ubs-api"]).expect("load MCP listener");
    let mcp: McpConfig = api.mcp.expect("MCP enabled");
    assert_eq!(mcp.listen.to_string(), "127.0.0.1:8443");
    assert_eq!(mcp.cert_file.as_path(), Path::new("not-mounted/server.crt"));
    assert_eq!(mcp.key_file.as_path(), Path::new("not-mounted/server.key"));
    assert_eq!(
        mcp.client_ca_file.as_path(),
        Path::new("not-mounted/workload-ca.crt")
    );
    assert_eq!(mcp.resource(), ROOT);
}

#[test]
fn mcp_requires_all_listener_fields() {
    for key in [
        "listen",
        "cert_file",
        "key_file",
        "client_ca_file",
        "resource",
    ] {
        let mut mcp = listener(ROOT);
        mcp.as_object_mut().expect("listener mapping").remove(key);
        let error = load_api(Some(&mcp), &["ubs-api"]).expect_err("required MCP field");
        assert_issue(&error, &format!("mcp.{key}"));
    }
}

#[test]
fn mcp_rejects_blank_tls_paths() {
    for key in PATH_KEYS {
        for path in ["", " \t ", "\u{2003}"] {
            let mut mcp = listener(ROOT);
            mcp[key] = json!(path);
            let error = load_api(Some(&mcp), &["ubs-api"]).expect_err("blank TLS path");
            assert_issue(&error, &format!("mcp.{key}"));
        }
    }
}

#[test]
fn mcp_rejects_unknown_fields_including_issuer_override() {
    let mut mcp = listener(ROOT);
    mcp["issuer"] = json!("https://other.example.test");
    let error = load_api(Some(&mcp), &["ubs-api"]).expect_err("MCP uses the API issuer");
    assert_issue(&error, "mcp.issuer");
}

#[test]
fn mcp_rejects_invalid_resources() {
    for resource in [
        "",
        "http://mcp.example.test",
        "https://",
        "https:///mcp.example.test",
        "https:mcp.example.test",
        "https:/mcp.example.test",
        "https://mcp.example.test:",
        "https://mcp.example.test:65536",
        " https://mcp.example.test",
        "https://mcp.example.test/\n",
        "https://mcp.exa\tmple.test",
        "https://mcp.example.test\u{1b}",
        "https://mcp.example.test\\",
        "https://mcp.example.test//",
        "https://mcp.example.test/mcp//readonly",
        "https://mcp.example.test/.",
        "https://mcp.example.test/./",
        "https://mcp.example.test/hidden/..",
        "https://mcp.example.test/hidden/%2e%2E",
        "https://mcp.example.test/%2F",
        "https://mcp.example.test?",
        "https://mcp.example.test#",
        "https://mcp.example.test/?query=1",
        "https://mcp.example.test/#fragment",
        "https://@mcp.example.test",
        "https://:@mcp.example.test",
        "https://user@mcp.example.test",
        "https://%6dcp.example.test",
        "https://127.1",
    ] {
        let Err(error) = load_api(Some(&listener(resource)), &["ubs-api"]) else {
            panic!("accepted invalid origin {resource:?}");
        };
        assert_issue(&error, "mcp.resource");
    }
}

#[test]
fn mcp_resource_errors_redact_credentials() {
    let resource = "https://mcp-user-sentinel:mcp-password-sentinel@mcp.example.test";
    let error = load_api(Some(&listener(resource)), &["ubs-api"]).expect_err("credentials in URL");
    assert_issue(&error, "mcp.resource");
    for secret in ["mcp-user-sentinel", "mcp-password-sentinel"] {
        assert!(!error.to_string().contains(secret));
        assert!(!format!("{error:?}").contains(secret));
    }
}

#[test]
fn mcp_canonicalizes_the_shared_resource() {
    for (input, resource) in [
        ("HTTPS://MCP.Example.Test:443/", ROOT),
        (
            "https://mcp.example.test:8443/api/mcp/",
            "https://mcp.example.test:8443/api/mcp",
        ),
        ("https://[2001:0DB8::1]:8443/", "https://[2001:db8::1]:8443"),
    ] {
        let api = load_api(Some(&listener(input)), &["ubs-api"]).expect("load MCP listener");
        assert_eq!(api.mcp.expect("MCP enabled").resource(), resource);
    }
}

#[test]
fn mcp_resource_must_not_be_a_public_api_audience() {
    let mcp = listener("https://MCP.Example.Test:443/mcp/");
    let error = load_api(Some(&mcp), &["ubs-api", "https://mcp.example.test/mcp"])
        .expect_err("MCP bearer tokens cannot be used on the public API");
    assert_issue(&error, "oidc.audiences");
    load_api(
        Some(&mcp),
        &["ubs-api", "https://mcp.example.test/mcp/readonly"],
    )
    .expect("readonly is a route, not a second resource");
}
