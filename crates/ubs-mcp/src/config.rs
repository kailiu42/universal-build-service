use std::{
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
};

use anyhow::{Result, ensure};
use clap::Parser;
use url::{Host, Url};

/// Configuration for the gateway-facing listener and private API connection.
#[derive(Parser)]
#[command(name = "ubs-mcp", version, about)]
pub struct Config {
    /// Listen address for HTTP behind the trusted TLS gateway.
    #[arg(long, default_value = "127.0.0.1:8080")]
    pub listen: SocketAddr,

    /// Private listener for liveness and readiness probes.
    #[arg(long, default_value = "0.0.0.0:9464")]
    pub admin_listen: SocketAddr,

    /// Also serve the standard MCP endpoint (read-only is always available).
    #[arg(long)]
    pub enable_write: bool,

    /// External HTTPS OAuth resource identifier, including the optional MCP base path.
    #[arg(long)]
    pub resource: String,

    /// Exact HTTPS OAuth issuer to advertise.
    #[arg(long)]
    pub issuer: String,

    /// Fixed HTTPS origin of the API's private MCP listener, not the public API.
    #[arg(long)]
    pub api_origin: String,

    /// Dedicated PEM CA bundle for validating the API listener.
    #[arg(long, value_name = "PEM")]
    pub api_ca_file: PathBuf,

    /// PEM certificate chain for this MCP workload's TLS client identity.
    #[arg(long, value_name = "PEM")]
    pub api_cert_file: PathBuf,

    /// PEM private key for this MCP workload's TLS client identity.
    #[arg(long, value_name = "PEM")]
    pub api_key_file: PathBuf,
}

pub(crate) fn resource(input: &str) -> Result<(String, &str)> {
    let (scheme, rest) = input
        .split_once("://")
        .ok_or_else(|| anyhow::anyhow!("invalid HTTPS MCP resource"))?;
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    // Check raw authority and path before URL normalization.
    ensure!(
        scheme.eq_ignore_ascii_case("https")
            && !authority.is_empty()
            && !authority.ends_with(':')
            && authority.chars().all(|ch| {
                if ch.is_ascii() {
                    ch.is_ascii_alphanumeric() || "-._~!$&'()*+,;=:[]".contains(ch)
                } else {
                    !ch.is_control() && !ch.is_whitespace()
                }
            }),
        "invalid HTTPS MCP resource authority"
    );
    let url = https_url(input, "invalid HTTPS MCP resource")?;
    if let Some(Host::Ipv4(ip)) = url.host() {
        let host = authority
            .split_once(':')
            .map_or(authority, |(host, _)| host);
        ensure!(
            host.parse::<Ipv4Addr>().ok() == Some(ip),
            "invalid HTTPS MCP resource authority"
        );
    }
    let path = path.strip_suffix('/').unwrap_or(path);
    ensure!(
        path.is_empty()
            || path[1..].split('/').all(|segment| {
                !segment.is_empty()
                    && !matches!(segment, "." | "..")
                    && segment
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-~".contains(&b))
            }),
        "invalid MCP resource path"
    );
    Ok((url.origin().ascii_serialization(), path))
}

pub(crate) fn origin(input: &str) -> Result<Url> {
    let url = https_url(input, "invalid HTTPS origin")?;
    let canonical = url.origin().ascii_serialization();
    ensure!(
        input == canonical || input.strip_suffix('/') == Some(canonical.as_str()),
        "expected a canonical HTTPS origin without a path"
    );
    Ok(url)
}

pub(crate) fn issuer(input: &str) -> Result<Url> {
    let url = https_url(input, "invalid HTTPS issuer")?;
    ensure!(
        url.as_str() == input
            || (url.path() == "/" && url.as_str().strip_suffix('/') == Some(input)),
        "expected an exact HTTPS issuer"
    );
    Ok(url)
}

fn https_url(input: &str, error: &'static str) -> Result<Url> {
    let url = Url::parse(input).map_err(|_| anyhow::anyhow!(error))?;
    ensure!(
        url.scheme() == "https"
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && !input.contains('@')
            && url.query().is_none()
            && url.fragment().is_none(),
        "{error}"
    );
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_path_is_canonical_and_not_normalized_by_the_url_parser() {
        for (suffix, path) in [("", ""), ("/", ""), ("/mcp/v1~/", "/mcp/v1~")] {
            assert_eq!(
                resource(&format!("https://example.test{suffix}")).expect("resource"),
                ("https://example.test".into(), path)
            );
        }
        assert_eq!(
            resource("HTTPS://Example.TEST:443/mcp/").expect("resource"),
            ("https://example.test".into(), "/mcp")
        );
        for invalid in [
            "https://127.1/mcp",
            "https://example.test:/mcp",
            "https://user@example.test/mcp",
            "https://example.test/a//b",
            "https://example.test/a//",
            "https://example.test/a/../mcp",
            "https://example.test/./mcp",
            "https://example.test/%6dcp",
            "https://example.test/a\\b",
            "https://example.test/a?x",
            "https://example.test/a#x",
        ] {
            assert!(resource(invalid).is_err(), "{invalid}");
        }
    }
}
