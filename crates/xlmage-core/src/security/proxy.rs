//! Trusted reverse-proxy client IP resolution and `public_base_url` normalization/joining.

use std::net::{IpAddr, SocketAddr};
use std::str::FromStr;

use ipnet::IpNet;
use url::Url;

use crate::error::CoreError;

/// Parsed list of explicit CIDR networks allowed to forward client IP headers.
#[derive(Debug, Clone, Default)]
pub struct TrustedProxies {
    cidrs: Vec<IpNet>,
}

impl TrustedProxies {
    pub fn parse(entries: &[String]) -> Result<Self, CoreError> {
        let mut cidrs = Vec::with_capacity(entries.len());
        for entry in entries {
            let trimmed = entry.trim();
            if trimmed.is_empty() {
                continue;
            }
            let net = IpNet::from_str(trimmed).map_err(|e| {
                CoreError::Config(format!("invalid trusted_proxies CIDR '{trimmed}': {e}"))
            })?;
            cidrs.push(net);
        }
        Ok(Self { cidrs })
    }

    pub fn is_trusted(&self, ip: IpAddr) -> bool {
        let normalized = match ip {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
            v4 => v4,
        };
        self.cidrs.iter().any(|net| net.contains(&normalized))
    }

    /// Resolves the effective client IP from `peer_ip` and optional proxy headers.
    ///
    /// Security invariant (`docs/design.md` 2.2 / chapter 9):
    /// `X-Forwarded-For` and RFC 7239 `Forwarded` headers are COMPLETELY ignored unless
    /// `peer_ip` itself matches an explicitly configured `trusted_proxies` CIDR.
    pub fn resolve_client_ip(
        &self,
        peer_ip: IpAddr,
        x_forwarded_for: Option<&str>,
        forwarded: Option<&str>,
    ) -> IpAddr {
        if !self.is_trusted(peer_ip) {
            return peer_ip;
        }

        if let Some(xff) = x_forwarded_for
            && let Some(ip) = pick_first_untrusted_from_xff(self, xff)
        {
            return ip;
        }

        if let Some(fwd) = forwarded
            && let Some(ip) = pick_first_untrusted_from_forwarded(self, fwd)
        {
            return ip;
        }

        peer_ip
    }
}

fn pick_first_untrusted_from_xff(proxies: &TrustedProxies, header: &str) -> Option<IpAddr> {
    let mut last_valid = None;
    for raw in header.split(',').rev() {
        let token = raw.trim();
        if token.is_empty() {
            continue;
        }
        let Ok(ip) = parse_forwarded_ip_token(token) else {
            // Stop trusting further left once a malformed hop is encountered.
            break;
        };
        last_valid = Some(ip);
        if !proxies.is_trusted(ip) {
            return Some(ip);
        }
    }
    last_valid
}

fn pick_first_untrusted_from_forwarded(proxies: &TrustedProxies, header: &str) -> Option<IpAddr> {
    let mut last_valid = None;
    for element in header.split(',').rev() {
        let mut hop_ip = None;
        for param in element.split(';') {
            let Some((k, v)) = param.split_once('=') else {
                continue;
            };
            if k.trim().eq_ignore_ascii_case("for") {
                let cleaned = v.trim().trim_matches('"');
                if let Ok(ip) = parse_forwarded_ip_token(cleaned) {
                    hop_ip = Some(ip);
                    break;
                }
            }
        }
        let Some(ip) = hop_ip else {
            break;
        };
        last_valid = Some(ip);
        if !proxies.is_trusted(ip) {
            return Some(ip);
        }
    }
    last_valid
}

fn parse_forwarded_ip_token(token: &str) -> Result<IpAddr, ()> {
    if let Ok(ip) = token.parse::<IpAddr>() {
        return Ok(ip);
    }
    if let Ok(sa) = token.parse::<SocketAddr>() {
        return Ok(sa.ip());
    }
    if let Some(stripped) = token.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
        && let Ok(ip) = stripped.parse::<IpAddr>()
    {
        return Ok(ip);
    }
    Err(())
}

/// Validates and normalizes `server.public_base_url` (strips trailing `/`, rejects query/fragment/userinfo).
pub fn normalize_public_base_url(raw: &str) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(CoreError::Config(
            "public_base_url must be a non-empty valid http(s) URL".to_string(),
        ));
    }
    let parsed = Url::parse(trimmed)
        .map_err(|e| CoreError::Config(format!("invalid public_base_url: {e}")))?;

    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(CoreError::Config(
            "public_base_url scheme must be http or https".to_string(),
        ));
    }
    if parsed.host_str().is_none() {
        return Err(CoreError::Config(
            "public_base_url must include a host".to_string(),
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(CoreError::Config(
            "public_base_url must not contain userinfo credentials".to_string(),
        ));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(CoreError::Config(
            "public_base_url must not contain query or fragment".to_string(),
        ));
    }

    Ok(parsed.as_str().trim_end_matches('/').to_string())
}

/// Safely joins a normalized `public_base_url` with an application-relative path starting with `/`.
pub fn join_public_url(base: &str, path: &str) -> Result<String, CoreError> {
    let normalized = normalize_public_base_url(base)?;
    if !path.starts_with('/')
        || path.starts_with("//")
        || path.contains("..")
        || path.contains('\\')
        || path.chars().any(char::is_control)
    {
        return Err(CoreError::InvalidRequest(
            "public URL path must be relative, start with a single '/', and contain no traversal"
                .to_string(),
        ));
    }
    Ok(format!("{normalized}{path}"))
}
