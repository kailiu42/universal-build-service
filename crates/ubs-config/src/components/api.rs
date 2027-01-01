use std::collections::BTreeMap;
use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::num::{NonZeroU32, NonZeroUsize};
use std::path::PathBuf;

use ipnet::IpNet;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, de};
use ubs_model::types::Arch;
use url::{Host, Url};

use super::storage::RepostorePlanCacheConfig;
use crate::{
    Component, ComponentConfig, SecretFiles, Validate, ValidationIssues,
    sections::{
        ApiOidcConfig, DatabaseConfig, LogConfig, ProbesConfig, PublicConfig, RedisConfig,
        TriggerTokensConfig, key_ring::session_key_materials, validate_http_endpoint,
    },
};

/// Configuration for the API server and its background tasks.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct ApiConfig {
    /// Process-wide logging settings.
    #[serde(default)]
    pub log: LogConfig,
    /// Health and metrics listener.
    #[serde(default)]
    pub probes: ProbesConfig,
    /// PostgreSQL settings.
    pub database: DatabaseConfig,
    /// Redis-compatible service settings.
    pub redis: RedisConfig,
    /// Public API and Web UI addresses.
    pub public: PublicConfig,
    /// API listener and request settings.
    #[serde(default)]
    pub api: ApiSettings,
    /// Authentication and identity settings.
    pub oidc: ApiOidcConfig,
    /// Workload MCP listener. Omit to leave it disabled.
    pub mcp: Option<McpConfig>,
    /// Operation token encryption keys. Omit to leave token issuance and triggering disabled.
    pub trigger_tokens: Option<TriggerTokensConfig>,
    /// Signer client settings for project key administration. If omitted,
    /// `createkey` and `extendkey` return 503 on this replica, while `_pubkey`
    /// and `_keyinfo` continue to read from PostgreSQL.
    pub signer: Option<SignerClientConfig>,
    /// On-demand build information. If omitted, `_buildinfo` GET and POST return HTTP 503.
    pub buildinfo: Option<BuildInfoClientConfig>,
    /// Read installed Yocto artifacts from cachestore. Omit to disable these reads.
    pub yocto: Option<ApiYoctoConfig>,
}

/// Connection to the signer for project key administration.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct SignerClientConfig {
    /// HTTP(S) signer address without credentials. The API authenticates with
    /// the projected token at `/var/run/secrets/ubs/signer/token`. Its
    /// ServiceAccount must be listed in the signer's `key_admin_service_accounts`.
    pub endpoint: Url,
}

impl ComponentConfig for ApiConfig {
    const COMPONENT: Component = Component::Api;
}

impl Validate for ApiConfig {
    fn validate(&self, issues: &mut ValidationIssues) {
        self.database.validate(issues);
        self.redis.validate(issues);
        self.public.validate(issues);
        self.api.validate(issues);
        self.oidc.validate(issues);
        if let Some(mcp) = &self.mcp {
            mcp.validate(issues);
            if self
                .oidc
                .audiences
                .iter()
                .any(|audience| audience == mcp.resource())
            {
                issues.add("oidc.audiences", "must not include the MCP audience");
            }
        }
        self.validate_key_separation(issues);
        if let Some(signer) = &self.signer {
            validate_http_endpoint(&signer.endpoint, "signer.endpoint", issues);
        }
        if let Some(client) = &self.buildinfo {
            client.validate(issues);
        }
        if let Some(yocto) = &self.yocto {
            yocto.validate(issues);
        }
    }
}

impl ApiConfig {
    fn validate_key_separation(&self, issues: &mut ValidationIssues) {
        let Some(tokens) = &self.trigger_tokens else {
            return;
        };
        let mut trigger_keys = tokens.validate(issues);
        if issues.secret_files != SecretFiles::Read || trigger_keys.is_empty() {
            return;
        }
        let Some(session_keys) = self
            .oidc
            .web_client
            .as_ref()
            .and_then(|client| client.session_keys.as_ref())
        else {
            return;
        };
        for session_key in session_key_materials(session_keys) {
            trigger_keys.validate_session_key(&session_key, issues);
        }
    }
}

const MAX_GRAPH_DEPTH: usize = 16;
const MAX_GRAPH_NODES: usize = 10_000;
const MAX_DIFF_ARCHIVE_BYTES: usize = 256 * 1024 * 1024;

/// Cachestore connection and resource limits for reading Yocto artifacts.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct ApiYoctoConfig {
    /// Cachestore HTTPS origin and trust roots for artifact reads.
    pub cache: RepostorePlanCacheConfig,
    /// Maximum depth of a bounded plan graph query.
    #[serde(default = "default_graph_max_depth")]
    #[schemars(range(min = 1, max = MAX_GRAPH_DEPTH))]
    pub graph_max_depth: usize,
    /// Maximum number of nodes in a bounded plan graph query.
    #[serde(default = "default_graph_max_nodes")]
    #[schemars(range(min = 1, max = MAX_GRAPH_NODES))]
    pub graph_max_nodes: usize,
    /// Maximum bytes retained per signature diff, at most `diff_file_max_bytes`.
    #[serde(default = "default_sigdiff_max_bytes")]
    pub sigdiff_max_bytes: usize,
    /// Combined in-memory artifact cache budget in bytes; 0 disables caching.
    #[serde(default = "default_artifact_cache_bytes")]
    pub artifact_cache_bytes: usize,
    /// Maximum decompressed plan size in bytes.
    #[serde(default = "default_plan_max_bytes")]
    pub plan_max_bytes: usize,
    /// Maximum decompressed diff archive size in bytes, at most 256 MiB.
    #[serde(default = "default_diff_archive_max_bytes")]
    #[schemars(range(max = MAX_DIFF_ARCHIVE_BYTES))]
    pub diff_archive_max_bytes: usize,
    /// Maximum size in bytes of a single file in a diff archive.
    #[serde(default = "default_diff_file_max_bytes")]
    pub diff_file_max_bytes: usize,
    /// Maximum number of files in a diff archive.
    #[serde(default = "default_diff_max_entries")]
    pub diff_max_entries: usize,
}

impl Validate for ApiYoctoConfig {
    fn validate(&self, issues: &mut ValidationIssues) {
        self.cache
            .validate_connection("yocto.cache.endpoint", "yocto.cache.ca_file", issues);
        if !(1..=MAX_GRAPH_DEPTH).contains(&self.graph_max_depth) {
            issues.add("yocto.graph_max_depth", "must be between 1 and 16");
        }
        if !(1..=MAX_GRAPH_NODES).contains(&self.graph_max_nodes) {
            issues.add("yocto.graph_max_nodes", "must be between 1 and 10000");
        }
        if self.sigdiff_max_bytes > self.diff_file_max_bytes {
            issues.add(
                "yocto.sigdiff_max_bytes",
                "must not exceed yocto.diff_file_max_bytes",
            );
        }
        if self.diff_archive_max_bytes > MAX_DIFF_ARCHIVE_BYTES {
            issues.add("yocto.diff_archive_max_bytes", "must be at most 256 MiB");
        }
    }
}

const fn default_graph_max_depth() -> usize {
    3
}

const fn default_graph_max_nodes() -> usize {
    200
}

const fn default_sigdiff_max_bytes() -> usize {
    256 * 1024
}

const fn default_artifact_cache_bytes() -> usize {
    64 * 1024 * 1024
}

const fn default_plan_max_bytes() -> usize {
    16 * 1024 * 1024
}

const fn default_diff_archive_max_bytes() -> usize {
    64 * 1024 * 1024
}

const fn default_diff_file_max_bytes() -> usize {
    1024 * 1024
}

const fn default_diff_max_entries() -> usize {
    16_384
}

/// Separate mTLS listener for workloads, using the issuer in `oidc.issuer`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct McpConfig {
    /// Bind address for the MCP listener.
    pub listen: SocketAddr,
    /// PEM server certificate chain.
    #[schemars(length(min = 1))]
    pub cert_file: PathBuf,
    /// PEM private key for the server certificate.
    #[schemars(length(min = 1))]
    pub key_file: PathBuf,
    /// PEM CA bundle dedicated to authenticating workload client certificates.
    #[schemars(length(min = 1))]
    pub client_ca_file: PathBuf,
    /// Public HTTPS resource shared by both MCP routes. An optional path prefixes the routes.
    #[serde(deserialize_with = "deserialize_mcp_resource")]
    #[schemars(with = "Url", regex(pattern = HTTPS_RESOURCE_PATTERN))]
    resource: String,
}

const HTTPS_RESOURCE_PATTERN: &str =
    r"^[Hh][Tt][Tt][Pp][Ss]://[^/?#@\\%\s]+(?:/(?!(?:\.{1,2})(?:/|$))[A-Za-z0-9._~-]+)*/?$";

impl McpConfig {
    /// Canonical HTTPS resource identifier and expected JWT audience.
    #[must_use]
    pub fn resource(&self) -> &str {
        &self.resource
    }
}

impl Validate for McpConfig {
    fn validate(&self, issues: &mut ValidationIssues) {
        for (path, file) in [
            ("mcp.cert_file", &self.cert_file),
            ("mcp.key_file", &self.key_file),
            ("mcp.client_ca_file", &self.client_ca_file),
        ] {
            if file
                .as_os_str()
                .to_str()
                .is_some_and(|name| name.trim().is_empty())
            {
                issues.add(path, "must not be blank");
            }
        }
    }
}

fn deserialize_mcp_resource<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<String, D::Error> {
    struct ResourceVisitor;

    impl de::Visitor<'_> for ResourceVisitor {
        type Value = String;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("an HTTPS resource URL")
        }

        fn visit_str<E: de::Error>(self, value: &str) -> Result<String, E> {
            parse_mcp_resource(value).ok_or_else(|| E::custom("invalid HTTPS resource URL"))
        }
    }

    deserializer.deserialize_str(ResourceVisitor)
}

fn parse_mcp_resource(value: &str) -> Option<String> {
    let (scheme, rest) = value.split_once("://")?;
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    // Reject credentials and malformed paths before URL normalization.
    if !scheme.eq_ignore_ascii_case("https")
        || authority.is_empty()
        || authority.ends_with(':')
        || authority.chars().any(|ch| {
            if ch.is_ascii() {
                !ch.is_ascii_alphanumeric() && !"-._~!$&'()*+,;=:[]".contains(ch)
            } else {
                ch.is_control() || ch.is_whitespace()
            }
        })
        || path.starts_with('/')
        || !path.is_empty()
            && path
                .strip_suffix('/')
                .unwrap_or(path)
                .split('/')
                .any(|part| {
                    part.is_empty()
                        || matches!(part, "." | "..")
                        || !part
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || b"._~-".contains(&byte))
                })
    {
        return None;
    }
    let url = Url::parse(value).ok()?;
    if let Host::Ipv4(ip) = url.host()? {
        let host = authority
            .split_once(':')
            .map_or(authority, |(host, _)| host);
        if host.parse::<Ipv4Addr>().ok() != Some(ip) {
            return None;
        }
    }
    let mut resource: String = url.into();
    if resource.ends_with('/') {
        resource.pop();
    }
    Some(resource)
}

/// Scheduler RPC destinations. The API uses the projected token at
/// `/var/run/secrets/ubs/buildinfo/token` (`DEFAULT_BUILDINFO_TOKEN_PATH`).
/// Each scheduler must include the API service account in `allowed_service_accounts`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct BuildInfoClientConfig {
    /// OBS architecture names (at most 200 UTF-8 bytes) mapped to credential-free HTTP(S) URLs.
    #[schemars(extend(
        "minProperties" = 1,
        "propertyNames" = {
            "pattern": r"^(?:[A-Za-z0-9_+=,%{}@#~^-]|[^\u0000-\u007f])+$",
            "maxLength": 200,
            "not": {"const": "0"}
        }
    ))]
    pub endpoints: BTreeMap<String, Url>,
}

impl Validate for BuildInfoClientConfig {
    fn validate(&self, issues: &mut ValidationIssues) {
        if self.endpoints.is_empty() {
            issues.add(
                "buildinfo.endpoints",
                "must not be empty; omit the buildinfo section instead",
            );
        }
        for (arch, url) in &self.endpoints {
            if Arch::try_from(arch.as_str()).is_err() {
                issues.add(
                    "buildinfo.endpoints",
                    "keys must be valid OBS architecture names",
                );
                continue;
            }
            validate_http_endpoint(url, &format!("buildinfo.endpoints.{arch}"), issues);
        }
    }
}

/// API listener and request settings.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
#[non_exhaustive]
pub struct ApiSettings {
    /// Address for the API listener.
    pub listen: SocketAddr,
    /// Default request body limit for XML API routes, in bytes.
    pub max_body_size: NonZeroUsize,
    /// CIDRs of peers allowed to supply forwarded client addresses.
    ///
    /// When empty, use only the peer address. Canonicalize peer addresses with
    /// `IpAddr::to_canonical` before matching so IPv4-mapped IPv6 addresses
    /// match IPv4 networks on dual-stack listeners.
    pub trusted_proxies: Vec<IpNet>,
    /// Per-replica token bucket settings.
    pub rate_limit: RateLimitConfig,
    /// Per-request limits for owner searches.
    pub owner_search: OwnerSearchLimits,
}

impl Default for ApiSettings {
    fn default() -> Self {
        Self {
            listen: (Ipv4Addr::UNSPECIFIED, 8080).into(),
            max_body_size: NonZeroUsize::new(16 * 1024 * 1024).expect("16 MiB is nonzero"),
            trusted_proxies: Vec::new(),
            rate_limit: RateLimitConfig::default(),
            owner_search: OwnerSearchLimits::default(),
        }
    }
}

impl Validate for ApiSettings {
    fn validate(&self, issues: &mut ValidationIssues) {
        for (i, network) in self.trusted_proxies.iter().enumerate() {
            if network.prefix_len() == 0 {
                issues.add(
                    format!("api.trusted_proxies[{i}]"),
                    "must not trust every address in an IP family",
                );
            } else if network.addr() != network.network() {
                issues.add(
                    format!("api.trusted_proxies[{i}]"),
                    "must have all host bits set to zero",
                );
            }
        }
    }
}

/// Request quotas for authenticated and anonymous clients.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
#[non_exhaustive]
pub struct RateLimitConfig {
    /// Enable request rate limiting.
    pub enabled: bool,
    /// Quota for authenticated clients, keyed by login.
    pub authenticated: RateLimitQuota,
    /// Quota for anonymous clients, keyed by client IP address.
    pub anonymous: RateLimitQuota,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            authenticated: RateLimitQuota {
                per_second: NonZeroU32::new(50).expect("authenticated rate is nonzero"),
                burst: NonZeroU32::new(200).expect("authenticated burst is nonzero"),
            },
            anonymous: RateLimitQuota {
                per_second: NonZeroU32::new(10).expect("anonymous rate is nonzero"),
                burst: NonZeroU32::new(50).expect("anonymous burst is nonzero"),
            },
        }
    }
}

/// Refill rate and burst capacity of one client's token bucket.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct RateLimitQuota {
    /// Tokens replenished per second.
    pub per_second: NonZeroU32,
    /// Maximum tokens held in the bucket.
    pub burst: NonZeroU32,
}

/// Work limits for a single owner or missing-owner search request.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
#[non_exhaustive]
pub struct OwnerSearchLimits {
    /// Maximum owner, missing-owner, binary candidate and role rows, and live package names read.
    pub max_fact_rows: NonZeroU32,
    /// Maximum project expansion results, counting repeats and cached results.
    pub max_projects: NonZeroU32,
    /// Maximum package existence and source-read checks, and package or project metadata
    /// lookups during linked development traversal.
    pub max_package_lookups: NonZeroU32,
}

impl Default for OwnerSearchLimits {
    fn default() -> Self {
        Self {
            max_fact_rows: NonZeroU32::new(50_000).expect("fact row limit is nonzero"),
            max_projects: NonZeroU32::new(1_000).expect("project limit is nonzero"),
            max_package_lookups: NonZeroU32::new(2_000).expect("package lookup limit is nonzero"),
        }
    }
}
