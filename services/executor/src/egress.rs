// Copyright © 2026 北京祺智科技有限公司. All rights reserved.
// https://www.qzso.com/ · managecode@gmail.com

//! Shared outbound HTTP egress policy for the Rust execution engine.
//!
//! Mirrors the Python AI runtime's locked-down egress contract (`tools.py`):
//! - default-deny unless the destination host is in `EXECUTOR_HTTP_ALLOW_HOSTS`
//!   or `EXECUTOR_HTTP_ALLOW_PUBLIC=true` is explicitly enabled;
//! - SSRF validation rejecting loopback, private, link-local (cloud metadata),
//!   CGNAT, IPv4-mapped IPv6, ULA, NAT64, multicast, and reserved IP ranges;
//! - DNS-rebinding defense via a custom `reqwest::dns::Resolve` implementation
//!   that validates every resolved IP once and hands the exact validated
//!   addresses to hyper while preserving `Host` and TLS SNI;
//! - redirect disabling (`Policy::none()`) and bounded response body reads.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::{redirect, Client, Response, Url};

/// Maximum response body size read from external HTTP nodes (2 MiB).
pub const MAX_EGRESS_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

const BLOCKED_HOST_LITERALS: &[&str] = &[
    "localhost",
    "metadata.google.internal",
    "metadata.goog",
    "instance-data",
];

/// Outbound HTTP egress policy enforced by the executor.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EgressPolicy {
    /// Explicit allowlist of trusted hosts (lowercase hostnames or literal IPs).
    /// When `Some`, ONLY listed hosts are permitted; allowlisted hosts are
    /// explicitly operator-trusted and may resolve to internal addresses.
    pub allow_hosts: Option<Vec<String>>,
    /// When `allow_hosts` is `None`, permit requests to validated public IPs.
    /// Defaults to `false` (default-deny).
    pub allow_public: bool,
}

impl EgressPolicy {
    /// Default-deny policy: blocks all outbound HTTP unless explicitly opened.
    pub fn default_deny() -> Self {
        Self {
            allow_hosts: None,
            allow_public: false,
        }
    }

    /// Public-only policy: allows verified public destinations while blocking
    /// all private, loopback, link-local, metadata, and reserved addresses.
    pub fn allow_public_only() -> Self {
        Self {
            allow_hosts: None,
            allow_public: true,
        }
    }

    /// Explicit host allowlist policy.
    pub fn with_allow_hosts<I, S>(hosts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let normalized: Vec<String> = hosts
            .into_iter()
            .filter_map(|h| normalize_host(h.as_ref()))
            .collect();
        Self {
            allow_hosts: if normalized.is_empty() {
                None
            } else {
                Some(normalized)
            },
            allow_public: false,
        }
    }

    /// Load policy from `EXECUTOR_HTTP_ALLOW_HOSTS` and `EXECUTOR_HTTP_ALLOW_PUBLIC`.
    pub fn from_env() -> Self {
        let allow_hosts = std::env::var("EXECUTOR_HTTP_ALLOW_HOSTS")
            .ok()
            .map(|raw| {
                raw.split(',')
                    .filter_map(normalize_host)
                    .collect::<Vec<String>>()
            })
            .filter(|hosts| !hosts.is_empty());

        let allow_public = std::env::var("EXECUTOR_HTTP_ALLOW_PUBLIC")
            .ok()
            .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
            .unwrap_or(false);

        Self {
            allow_hosts,
            allow_public,
        }
    }

    /// Returns true if `host` is explicitly listed in `allow_hosts`.
    pub fn is_allowlisted(&self, host: &str) -> bool {
        let Some(normalized) = normalize_host(host) else {
            return false;
        };
        self.allow_hosts
            .as_ref()
            .is_some_and(|hosts| hosts.iter().any(|allowed| allowed == &normalized))
    }

    /// Check whether a host (already normalized) is allowed by policy before DNS.
    /// Returns `Ok(true)` if allowlisted (skip non-public IP rejection),
    /// `Ok(false)` if permitted under `allow_public` (must pass public IP check),
    /// or `Err(reason)` if denied.
    fn check_host_policy(&self, normalized_host: &str) -> Result<bool, String> {
        if let Some(hosts) = &self.allow_hosts {
            if hosts.iter().any(|allowed| allowed == normalized_host) {
                return Ok(true);
            }
            return Err(format!(
                "outbound HTTP blocked: host '{normalized_host}' is not in EXECUTOR_HTTP_ALLOW_HOSTS"
            ));
        }

        if !self.allow_public {
            return Err(
                "outbound HTTP is disabled; set EXECUTOR_HTTP_ALLOW_HOSTS or EXECUTOR_HTTP_ALLOW_PUBLIC=true"
                    .to_string(),
            );
        }

        if is_blocked_host_literal(normalized_host) {
            return Err(format!(
                "outbound HTTP blocked: host '{normalized_host}' is blocked"
            ));
        }

        Ok(false)
    }
}

fn normalize_host(raw: &str) -> Option<String> {
    let trimmed = raw
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn is_blocked_host_literal(normalized_host: &str) -> bool {
    BLOCKED_HOST_LITERALS.contains(&normalized_host) || normalized_host.ends_with(".localhost")
}

/// Returns true if `ip` is not a globally routable public unicast IP address.
pub fn is_non_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_non_public_ipv4(v4),
        IpAddr::V6(v6) => is_non_public_ipv6(v6),
    }
}

fn is_non_public_ipv4(v4: Ipv4Addr) -> bool {
    let octets = v4.octets();
    let is_this_network = octets[0] == 0; // 0.0.0.0/8
    let is_cgnat = octets[0] == 100 && (octets[1] & 0b1100_0000) == 64; // 100.64.0.0/10
    let is_ietf_protocol = octets[0] == 192 && octets[1] == 0 && octets[2] == 0; // 192.0.0.0/24
    let is_benchmarking = octets[0] == 198 && (octets[1] & 0xfe) == 18; // 198.18.0.0/15
    let is_reserved = octets[0] >= 240; // 240.0.0.0/4

    v4.is_private()
        || v4.is_loopback()
        || v4.is_link_local()
        || v4.is_broadcast()
        || v4.is_documentation()
        || v4.is_unspecified()
        || v4.is_multicast()
        || is_this_network
        || is_cgnat
        || is_ietf_protocol
        || is_benchmarking
        || is_reserved
}

fn is_non_public_ipv6(v6: Ipv6Addr) -> bool {
    // Unwrap IPv4-mapped (::ffff:a.b.c.d) and deprecated IPv4-compatible (::a.b.c.d)
    if let Some(v4) = v6.to_ipv4_mapped() {
        return is_non_public_ipv4(v4);
    }
    let segs = v6.segments();
    if segs[0..6] == [0, 0, 0, 0, 0, 0] && !(segs[6] == 0 && segs[7] <= 1) {
        let v4 = Ipv4Addr::new(
            (segs[6] >> 8) as u8,
            (segs[6] & 0xff) as u8,
            (segs[7] >> 8) as u8,
            (segs[7] & 0xff) as u8,
        );
        return is_non_public_ipv4(v4);
    }

    let is_ula = (segs[0] & 0xfe00) == 0xfc00; // fc00::/7
    let is_link_local = (segs[0] & 0xffc0) == 0xfe80; // fe80::/10
    let is_site_local = (segs[0] & 0xffc0) == 0xfec0; // fec0::/10
    let is_documentation = segs[0] == 0x2001 && segs[1] == 0x0db8; // 2001:db8::/32
    let is_nat64 = segs[0] == 0x0064 && segs[1] == 0xff9b; // 64:ff9b::/32 (covers /96 & /48)

    v6.is_loopback()
        || v6.is_unspecified()
        || v6.is_multicast()
        || is_ula
        || is_link_local
        || is_site_local
        || is_documentation
        || is_nat64
}

/// Parse and validate a URL against `policy` (scheme, host, literal IP, and
/// policy checks). Does not perform DNS lookup; DNS lookup and IP pinning are
/// enforced by [`EgressDnsResolver`] when `reqwest` connects, or by calling
/// [`validate_url`] directly for pre-flight checks.
pub fn validate_url_static(raw_url: &str, policy: &EgressPolicy) -> Result<Url, String> {
    let parsed = Url::parse(raw_url).map_err(|e| format!("invalid URL '{raw_url}': {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("outbound HTTP blocked: only http/https URLs are allowed".to_string());
    }
    let host_raw = parsed
        .host_str()
        .ok_or_else(|| "outbound HTTP blocked: URL has no host".to_string())?;
    let host = normalize_host(host_raw)
        .ok_or_else(|| "outbound HTTP blocked: URL has empty host".to_string())?;

    let is_allowlisted = policy.check_host_policy(&host)?;
    if !is_allowlisted {
        if let Ok(ip) = host.parse::<IpAddr>() {
            if is_non_public_ip(ip) {
                return Err(format!(
                    "outbound HTTP blocked: host resolves to a non-public address ({ip})"
                ));
            }
        }
    }

    Ok(parsed)
}

/// Full pre-flight URL validation including DNS resolution and non-public IP
/// rejection. Used by explicit URL-taking nodes (`Http`, `GraphQL`, `Webhook`,
/// `Custom`, `Rss`) before issuing requests, complementing `EgressDnsResolver`.
pub async fn validate_url(raw_url: &str, policy: &EgressPolicy) -> Result<Url, String> {
    let parsed = validate_url_static(raw_url, policy)?;
    let host_raw = parsed.host_str().unwrap_or_default();
    let host = normalize_host(host_raw).unwrap_or_default();

    // Allowlisted hosts and literal IPs have already been authorized by `validate_url_static`.
    if policy.is_allowlisted(&host) || host.parse::<IpAddr>().is_ok() {
        return Ok(parsed);
    }

    let port = parsed.port_or_known_default().unwrap_or(80);
    let addrs = resolve_and_validate_host(&host, port, policy)
        .await
        .map_err(|e| e.to_string())?;
    if addrs.is_empty() {
        return Err(format!(
            "outbound HTTP blocked: no address resolved for '{host}'"
        ));
    }
    Ok(parsed)
}

/// Scan any `http://` or `https://` URL strings inside a resolved node config
/// that target a literal IP address and reject them if disallowed by `policy`.
///
/// `hyper` bypasses `reqwest::dns::Resolve` when a URL host is a literal IP, so
/// running this check in `dispatch_builtin` closes the literal-IP gap for all
/// 100+ external integration nodes without interfering with required-field
/// validation on hostname-based configs.
pub fn reject_disallowed_literal_ip_urls(
    value: &serde_json::Value,
    policy: &EgressPolicy,
) -> Result<(), String> {
    match value {
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                if let Ok(parsed) = Url::parse(trimmed) {
                    if let Some(host_raw) = parsed.host_str() {
                        if let Some(host) = normalize_host(host_raw) {
                            if host.parse::<IpAddr>().is_ok() {
                                validate_url_static(trimmed, policy)?;
                            }
                        }
                    }
                }
            }
            Ok(())
        }
        serde_json::Value::Array(arr) => {
            for item in arr {
                reject_disallowed_literal_ip_urls(item, policy)?;
            }
            Ok(())
        }
        serde_json::Value::Object(map) => {
            for v in map.values() {
                reject_disallowed_literal_ip_urls(v, policy)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

async fn resolve_and_validate_host(
    host: &str,
    port: u16,
    policy: &EgressPolicy,
) -> Result<Vec<SocketAddr>, io::Error> {
    let normalized = normalize_host(host)
        .ok_or_else(|| io::Error::new(io::ErrorKind::PermissionDenied, "empty host"))?;
    let is_allowlisted = policy
        .check_host_policy(&normalized)
        .map_err(|msg| io::Error::new(io::ErrorKind::PermissionDenied, msg))?;

    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((normalized.as_str(), port))
        .await
        .map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("DNS resolution failed for '{normalized}': {e}"),
            )
        })?
        .collect();

    if addrs.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("outbound HTTP blocked: no address resolved for '{normalized}'"),
        ));
    }

    if !is_allowlisted {
        for addr in &addrs {
            if is_non_public_ip(addr.ip()) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "outbound HTTP blocked: host '{normalized}' resolves to a non-public address ({})",
                        addr.ip()
                    ),
                ));
            }
        }
    }

    Ok(addrs)
}

/// Custom `reqwest` DNS resolver that validates every resolved address against
/// `EgressPolicy` and returns the validated `SocketAddr`s directly to hyper,
/// closing the DNS-rebinding window while preserving `Host` and TLS SNI.
pub struct EgressDnsResolver {
    policy: EgressPolicy,
}

impl EgressDnsResolver {
    pub fn new(policy: EgressPolicy) -> Self {
        Self { policy }
    }
}

impl Resolve for EgressDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        let policy = self.policy.clone();
        Box::pin(async move {
            let addrs = resolve_and_validate_host(&host, 0, &policy).await?;
            let iter: Addrs = Box::new(addrs.into_iter());
            Ok(iter)
        })
    }
}

/// Build an external `reqwest::Client` locked down by `policy`:
/// - `EgressDnsResolver` enforces host allowlist, SSRF checks, and IP pinning;
/// - `redirect::Policy::none()` prevents 3xx redirect bypasses to private IPs;
/// - explicit connect (15s) and request (300s) timeouts.
pub fn build_egress_client(policy: &EgressPolicy) -> Client {
    Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(300))
        .redirect(redirect::Policy::none())
        .dns_resolver(Arc::new(EgressDnsResolver::new(policy.clone())))
        .build()
        .unwrap_or_else(|_| Client::new())
}

/// Build an internal `reqwest::Client` for operator-configured service URLs
/// (such as `AI_RUNTIME_BASE_URL`) that legitimately run on loopback or cluster
/// private networks. Redirects remain disabled.
pub fn build_internal_client() -> Client {
    Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(300))
        .redirect(redirect::Policy::none())
        .build()
        .unwrap_or_else(|_| Client::new())
}

/// Read at most `max_bytes` from an HTTP response body to protect the executor
/// from unbounded / OOM responses.
pub async fn read_bounded_text(mut response: Response, max_bytes: usize) -> Result<String, String> {
    let mut buf = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| format!("Failed to read response: {e}"))?
    {
        let remaining = max_bytes.saturating_sub(buf.len());
        if remaining == 0 {
            break;
        }
        let take = chunk.len().min(remaining);
        buf.extend_from_slice(&chunk[..take]);
        if buf.len() >= max_bytes {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_public_ip_detects_all_private_and_special_ranges() {
        let blocked = [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "198.18.0.1",
            "240.0.0.1",
            "::1",
            "::",
            "fc00::1",
            "fd12:3456::1",
            "fe80::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "::ffff:10.0.0.5",
            "64:ff9b::169.254.169.254",
            "2001:db8::1",
            "ff02::1",
        ];
        for raw in blocked {
            let ip: IpAddr = raw.parse().unwrap();
            assert!(is_non_public_ip(ip), "expected {raw} to be non-public");
        }

        let public = [
            "1.1.1.1",
            "8.8.8.8",
            "93.184.216.34",
            "2606:4700:4700::1111",
        ];
        for raw in public {
            let ip: IpAddr = raw.parse().unwrap();
            assert!(!is_non_public_ip(ip), "expected {raw} to be public");
        }
    }

    #[test]
    fn default_deny_blocks_public_and_private_urls() {
        let policy = EgressPolicy::default_deny();
        let err = validate_url_static("https://example.com/api", &policy).unwrap_err();
        assert!(err.contains("outbound HTTP is disabled"));

        let err2 = validate_url_static("http://127.0.0.1:8080/healthz", &policy).unwrap_err();
        assert!(err2.contains("outbound HTTP is disabled"));
    }

    #[test]
    fn allow_public_blocks_ssrf_targets_and_allows_public_ip() {
        let policy = EgressPolicy::allow_public_only();
        assert!(validate_url_static("https://1.1.1.1/dns-query", &policy).is_ok());

        for bad in [
            "http://127.0.0.1:38080/v1/workflows",
            "http://169.254.169.254/latest/meta-data/",
            "http://10.0.0.5/internal",
            "http://[::1]:8080/",
            "http://[::ffff:127.0.0.1]/",
            "http://localhost:38070/healthz",
            "http://foo.localhost/secret",
            "http://metadata.google.internal/computeMetadata/v1/",
            "file:///etc/passwd",
            "ftp://example.com/file",
        ] {
            assert!(
                validate_url_static(bad, &policy).is_err(),
                "expected {bad} to be rejected under allow_public"
            );
        }
    }

    #[test]
    fn allowlist_permits_only_listed_hosts() {
        let policy = EgressPolicy::with_allow_hosts(["127.0.0.1", "api.example.com"]);
        assert!(validate_url_static("http://127.0.0.1:9000/execute", &policy).is_ok());
        assert!(validate_url_static("https://API.EXAMPLE.COM/v1", &policy).is_ok());
        assert!(validate_url_static("https://other.example.com/v1", &policy).is_err());
        assert!(validate_url_static("http://169.254.169.254/", &policy).is_err());
    }

    #[test]
    fn literal_ip_scanner_catches_nested_urls_and_ignores_hostnames() {
        let policy = EgressPolicy::allow_public_only();
        let safe_cfg = serde_json::json!({
            "base_url": "https://api.example.com",
            "nested": { "webhook_url": "https://hooks.slack.com/services/x" }
        });
        assert!(reject_disallowed_literal_ip_urls(&safe_cfg, &policy).is_ok());

        let evil_cfg = serde_json::json!({
            "base_url": "http://169.254.169.254/latest/meta-data"
        });
        assert!(reject_disallowed_literal_ip_urls(&evil_cfg, &policy).is_err());
    }
}
