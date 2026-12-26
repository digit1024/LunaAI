//! SSRF guard for MCP server URLs submitted through the API (probe / add /
//! edit).
//!
//! - `https` only; plain `http` only for `localhost`, `127.0.0.1`, `[::1]`
//!   (local dev servers);
//! - the host is resolved and every address must be public: loopback,
//!   private (RFC 1918), link-local (incl. 169.254.169.254 cloud metadata),
//!   CGNAT (100.64/10), unique-local (fc00::/7), unspecified, broadcast,
//!   multicast and documentation ranges are rejected unless
//!   `[mcp_oauth] allow_private_mcp_urls = true`. Loopback is accepted
//!   without the flag only when the URL names it explicitly (so a public
//!   name resolving to 127.0.0.1 is still rejected).
//!
//! This is a check at submission time; the later connection resolves the
//! host again (DNS rebinding is not prevented here). Redirects are limited
//! by the MCP HTTP client (same-origin 307/308 only).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

/// How long resolving the host may take.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UrlGuardError {
    /// Not a usable URL (syntax, scheme, no host).
    Invalid(String),
    /// A valid URL this server refuses to reach.
    NotAllowed(String),
    /// The host does not resolve.
    Unresolvable(String),
}

impl std::fmt::Display for UrlGuardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(m) | Self::NotAllowed(m) | Self::Unresolvable(m) => f.write_str(m),
        }
    }
}

/// Host named explicitly as loopback in the URL.
fn is_loopback_host(host: &url::Host<&str>) -> bool {
    match host {
        url::Host::Domain(d) => d.eq_ignore_ascii_case("localhost"),
        url::Host::Ipv4(ip) => *ip == Ipv4Addr::LOCALHOST,
        url::Host::Ipv6(ip) => *ip == Ipv6Addr::LOCALHOST,
    }
}

fn is_blocked_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        || o[0] == 0 // "this network"
        || (o[0] == 100 && (o[1] & 0xC0) == 64) // CGNAT 100.64.0.0/10
        || (o[0] == 192 && o[1] == 0 && o[2] == 0) // IETF protocol assignments
        || (o[0] == 198 && (o[1] & 0xFE) == 18) // benchmarking 198.18.0.0/15
        || o[0] >= 240 // reserved
}

fn is_blocked_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_blocked_v4(v4);
    }
    let s = ip.segments();
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (s[0] & 0xFE00) == 0xFC00 // unique local fc00::/7
        || (s[0] & 0xFFC0) == 0xFE80 // link-local fe80::/10
        || (s[0] == 0x2001 && s[1] == 0x0DB8) // documentation
        || (s[0] == 0x0064 && s[1] == 0xFF9B) // NAT64 (may embed private v4)
}

/// Whether `ip` is outside the public internet.
pub fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_v4(v4),
        IpAddr::V6(v6) => is_blocked_v6(v6),
    }
}

/// Syntax / scheme check only (no DNS). Returns the parsed URL.
pub fn check_url_syntax(raw: &str) -> Result<url::Url, UrlGuardError> {
    let raw = raw.trim();
    let url = url::Url::parse(raw).map_err(|e| UrlGuardError::Invalid(format!("not a valid URL: {e}")))?;
    let host = url.host().ok_or_else(|| UrlGuardError::Invalid("the URL has no host".into()))?;
    match url.scheme() {
        "https" => {}
        "http" if is_loopback_host(&host) => {}
        "http" => {
            return Err(UrlGuardError::NotAllowed(
                "only https URLs are allowed (plain http only for localhost)".into(),
            ));
        }
        other => return Err(UrlGuardError::Invalid(format!("unsupported URL scheme '{other}' (use https)"))),
    }
    Ok(url)
}

/// Full check: syntax, scheme, and every resolved address (see module docs).
pub async fn check_mcp_url(raw: &str, allow_private: bool) -> Result<url::Url, UrlGuardError> {
    let url = check_url_syntax(raw)?;
    let host = url.host().ok_or_else(|| UrlGuardError::Invalid("the URL has no host".into()))?;
    let explicit_loopback = is_loopback_host(&host);
    let port = url.port_or_known_default().unwrap_or(443);
    let addrs: Vec<IpAddr> = match host {
        url::Host::Ipv4(ip) => vec![IpAddr::V4(ip)],
        url::Host::Ipv6(ip) => vec![IpAddr::V6(ip)],
        url::Host::Domain(d) => {
            let lookup = tokio::net::lookup_host((d.to_string(), port));
            match tokio::time::timeout(RESOLVE_TIMEOUT, lookup).await {
                Ok(Ok(it)) => it.map(|sa| sa.ip()).collect(),
                Ok(Err(_)) | Err(_) => {
                    return Err(UrlGuardError::Unresolvable(format!("the host '{d}' could not be resolved")));
                }
            }
        }
    };
    if addrs.is_empty() {
        return Err(UrlGuardError::Unresolvable("the host has no addresses".into()));
    }
    if allow_private {
        return Ok(url);
    }
    for ip in addrs {
        if explicit_loopback && ip.is_loopback() {
            continue;
        }
        if is_blocked_ip(ip) {
            return Err(UrlGuardError::NotAllowed(
                "the URL points to a private, loopback or link-local address; set \
                 [mcp_oauth] allow_private_mcp_urls = true to allow it"
                    .into(),
            ));
        }
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rejects_private_and_plain_http_by_default() {
        for url in [
            "https://10.0.0.1/mcp",
            "https://169.254.169.254/latest/meta-data",
            "https://192.168.1.10/mcp",
            "https://172.16.0.1/mcp",
            "https://100.64.0.1/mcp",
            "https://[fd00::1]/mcp",
            "https://[fe80::1]/mcp",
            "https://[::ffff:10.0.0.1]/mcp",
            "https://0.0.0.0/mcp",
        ] {
            assert!(matches!(check_mcp_url(url, false).await, Err(UrlGuardError::NotAllowed(_))), "{url}");
        }
        assert!(matches!(check_mcp_url("http://example.com/mcp", false).await, Err(UrlGuardError::NotAllowed(_))));
        assert!(matches!(check_mcp_url("http://10.0.0.1/mcp", true).await, Err(UrlGuardError::NotAllowed(_))));
        assert!(matches!(check_mcp_url("ftp://example.com/", false).await, Err(UrlGuardError::Invalid(_))));
        assert!(matches!(check_mcp_url("not a url", false).await, Err(UrlGuardError::Invalid(_))));
        assert!(matches!(check_mcp_url("file:///etc/passwd", false).await, Err(UrlGuardError::Invalid(_))));
    }

    #[tokio::test]
    async fn explicit_loopback_and_allow_flag() {
        for url in ["http://127.0.0.1:8080/mcp", "http://[::1]:9/mcp", "https://127.0.0.1/mcp", "http://localhost:1/mcp"] {
            assert!(check_mcp_url(url, false).await.is_ok(), "{url}");
        }
        // Private addresses with the flag.
        assert!(check_mcp_url("https://10.0.0.1/mcp", true).await.is_ok());
        assert!(check_mcp_url("https://169.254.169.254/", true).await.is_ok());
        // Public IP literal.
        assert!(check_mcp_url("https://1.1.1.1/mcp", false).await.is_ok());
    }

    #[test]
    fn blocked_ranges() {
        for ip in ["10.1.2.3", "127.0.0.2", "169.254.0.1", "100.127.255.255", "198.18.0.1", "240.0.0.1", "::1", "fc00::1", "64:ff9b::a00:1"] {
            assert!(is_blocked_ip(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["1.1.1.1", "100.128.0.1", "8.8.8.8", "2606:4700::1111"] {
            assert!(!is_blocked_ip(ip.parse().unwrap()), "{ip}");
        }
    }
}
