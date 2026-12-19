//! Comprehensive SSRF IP and outbound URL validator (`docs/design.md` 6.3 & chapter 9).
//!
//! Covers IPv4 private/loopback/link-local/metadata/CGNAT/multicast/reserved ranges and
//! IPv6 unspecified/loopback/IPv4-mapped/IPv4-compatible/NAT64/ULA/link-local/multicast/
//! 6to4/documentation/discard/Teredo (`2001::/32`).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use url::{Host, Url};

use crate::error::CoreError;

/// Policy governing outbound URL fetches (`[V1]` URL remote upload).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundUrlPolicy {
    pub allowed_ports: Vec<u16>,
    pub allow_http: bool,
}

impl Default for OutboundUrlPolicy {
    fn default() -> Self {
        Self {
            allowed_ports: vec![80, 443],
            allow_http: true,
        }
    }
}

/// Returns `true` if `ip` belongs to any forbidden non-public or tunneling range.
pub fn is_forbidden_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_forbidden_ipv4(v4),
        IpAddr::V6(v6) => is_forbidden_ipv6(v6),
    }
}

/// Checks an IPv4 address against all blocked RFC/IANA ranges.
pub fn is_forbidden_ipv4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    let matches_cidr = |base: [u8; 4], prefix_len: u32| -> bool {
        let mask = if prefix_len == 0 {
            0
        } else {
            u32::MAX << (32 - prefix_len)
        };
        (u32::from_be_bytes(o) & mask) == (u32::from_be_bytes(base) & mask)
    };

    matches_cidr([0, 0, 0, 0], 8) // 0.0.0.0/8 ("this host on this network")
        || matches_cidr([10, 0, 0, 0], 8) // 10.0.0.0/8 (RFC 1918)
        || matches_cidr([100, 64, 0, 0], 10) // 100.64.0.0/10 (CGNAT RFC 6598)
        || matches_cidr([127, 0, 0, 0], 8) // 127.0.0.0/8 (Loopback)
        || matches_cidr([169, 254, 0, 0], 16) // 169.254.0.0/16 (Link-local & cloud metadata)
        || matches_cidr([172, 16, 0, 0], 12) // 172.16.0.0/12 (RFC 1918)
        || matches_cidr([192, 0, 0, 0], 24) // 192.0.0.0/24 (IETF protocol assignments)
        || matches_cidr([192, 0, 2, 0], 24) // 192.0.2.0/24 (TEST-NET-1)
        || matches_cidr([192, 168, 0, 0], 16) // 192.168.0.0/16 (RFC 1918)
        || matches_cidr([198, 18, 0, 0], 15) // 198.18.0.0/15 (Benchmarking)
        || matches_cidr([198, 51, 100, 0], 24) // 198.51.100.0/24 (TEST-NET-2)
        || matches_cidr([203, 0, 113, 0], 24) // 203.0.113.0/24 (TEST-NET-3)
        || matches_cidr([224, 0, 0, 0], 4) // 224.0.0.0/4 (Multicast)
        || matches_cidr([240, 0, 0, 0], 4) // 240.0.0.0/4 (Reserved incl. 255.255.255.255)
}

/// Checks an IPv6 address against all blocked ranges, including IPv4-mapped, 6to4, and Teredo.
pub fn is_forbidden_ipv6(ip: Ipv6Addr) -> bool {
    let seg = ip.segments();

    // Unwrap IPv4-mapped IPv6 (::ffff:0:0/96) and re-check against IPv4 blocklist.
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_forbidden_ipv4(v4);
    }

    // Block deprecated IPv4-compatible IPv6 (::/96, includes :: and ::1).
    if seg[0] == 0 && seg[1] == 0 && seg[2] == 0 && seg[3] == 0 && seg[4] == 0 && seg[5] == 0 {
        return true;
    }

    // Unspecified (::/128) & loopback (::1/128) already covered above; check explicitly for clarity.
    if ip.is_unspecified() || ip.is_loopback() || ip.is_multicast() {
        return true;
    }

    // 64:ff9b::/96 (NAT64 well-known prefix)
    if seg[0] == 0x0064
        && seg[1] == 0xff9b
        && seg[2] == 0
        && seg[3] == 0
        && seg[4] == 0
        && seg[5] == 0
    {
        return true;
    }

    // 64:ff9b:1::/48 (NAT64 local-use prefix)
    if seg[0] == 0x0064 && seg[1] == 0xff9b && seg[2] == 0x0001 {
        return true;
    }

    // 100::/64 (Discard-only)
    if seg[0] == 0x0100 && seg[1] == 0 && seg[2] == 0 && seg[3] == 0 {
        return true;
    }

    // 2001::/32 (Teredo tunneling — GHSA-2gf7-wwrr-gx2r)
    if seg[0] == 0x2001 && seg[1] == 0x0000 {
        return true;
    }

    // 2001:db8::/32 (Documentation)
    if seg[0] == 0x2001 && seg[1] == 0x0db8 {
        return true;
    }

    // 2002::/16 (6to4 tunneling)
    if seg[0] == 0x2002 {
        return true;
    }

    // fc00::/7 (Unique local address / ULA)
    if (seg[0] & 0xfe00) == 0xfc00 {
        return true;
    }

    // fe80::/10 (Link-local unicast)
    if (seg[0] & 0xffc0) == 0xfe80 {
        return true;
    }

    // fec0::/10 (Deprecated site-local)
    if (seg[0] & 0xffc0) == 0xfec0 {
        return true;
    }

    // ff00::/8 (Multicast)
    if (seg[0] & 0xff00) == 0xff00 {
        return true;
    }

    false
}

/// Validates a candidate outbound URL before DNS resolution and on every redirect hop.
///
/// Note: callers performing the actual HTTP request MUST also invoke [`validate_resolved_addrs`]
/// inside their connection resolver/hook (anti-DNS-rebinding) and follow at most 3 manual redirects.
pub fn check_safe_outbound_url(
    raw_url: &str,
    policy: &OutboundUrlPolicy,
) -> Result<Url, CoreError> {
    if raw_url.chars().any(char::is_control) {
        return Err(CoreError::SsrfBlocked(
            "URL contains control characters".to_string(),
        ));
    }

    let parsed = Url::parse(raw_url)
        .map_err(|e| CoreError::SsrfBlocked(format!("invalid URL: {e}")))?;

    match parsed.scheme() {
        "https" => {}
        "http" if policy.allow_http => {}
        other => {
            return Err(CoreError::SsrfBlocked(format!(
                "disallowed URL scheme: {other}"
            )));
        }
    }

    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(CoreError::SsrfBlocked(
            "URL must not contain userinfo credentials".to_string(),
        ));
    }

    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| CoreError::SsrfBlocked("URL has no known port".to_string()))?;
    if !policy.allowed_ports.contains(&port) {
        return Err(CoreError::SsrfBlocked(format!(
            "disallowed URL port: {port}"
        )));
    }

    let Some(host) = parsed.host() else {
        return Err(CoreError::SsrfBlocked("URL has no host".to_string()));
    };

    match host {
        Host::Ipv4(v4) => {
            if is_forbidden_ipv4(v4) {
                return Err(CoreError::SsrfBlocked(format!(
                    "forbidden IPv4 destination: {v4}"
                )));
            }
        }
        Host::Ipv6(v6) => {
            if is_forbidden_ipv6(v6) {
                return Err(CoreError::SsrfBlocked(format!(
                    "forbidden IPv6 destination: {v6}"
                )));
            }
        }
        Host::Domain(domain) => {
            let trimmed = domain.trim_end_matches('.').to_ascii_lowercase();
            if trimmed.is_empty()
                || trimmed == "localhost"
                || trimmed.ends_with(".localhost")
                || trimmed == "metadata.google.internal"
                || trimmed == "metadata.goog"
            {
                return Err(CoreError::SsrfBlocked(format!(
                    "forbidden hostname: {domain}"
                )));
            }
            // Also guard against literal IP strings that could slip through normalization.
            if let Ok(ip) = trimmed.parse::<IpAddr>()
                && is_forbidden_ip(ip)
            {
                return Err(CoreError::SsrfBlocked(format!(
                    "forbidden literal IP host: {ip}"
                )));
            }
        }
    }

    Ok(parsed)
}

/// Validates all DNS-resolved socket addresses right before opening a TCP connection.
pub fn validate_resolved_addrs(addrs: &[SocketAddr]) -> Result<(), CoreError> {
    if addrs.is_empty() {
        return Err(CoreError::SsrfBlocked(
            "hostname resolved to zero addresses".to_string(),
        ));
    }
    for addr in addrs {
        if is_forbidden_ip(addr.ip()) {
            return Err(CoreError::SsrfBlocked(format!(
                "resolved address blocked by SSRF policy: {}",
                addr.ip()
            )));
        }
    }
    Ok(())
}
