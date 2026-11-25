//! Destination policy for the monitors that leave the Worker.
//!
//! An HTTP or DNS check targets a URL a project supplied, so every hop is
//! validated before it is requested: absolute `http(s)`, no credentials, a
//! public domain or a public address, and manual redirects so a hop cannot
//! move the request to a private address that the first URL passed.
//!
//! The rules mirror `webhooks::url` (public host) and `avatars::generated`
//! (public URL and private address). They are copied here because both are
//! module-private; the right consolidation is one crate-level `outbound`
//! module owning `public_url`, `public_host` and the manual redirect loop. See
//! the run report for that follow-up.
//!
//! Raw `tcp` and `smtp` checks are deliberately *not* restricted to public
//! addresses: checking a database or SMTP relay on a private network is the
//! point of those monitor types, and a Worker's egress cannot reach another
//! tenant's network or the platform's own control plane through `connect()`.
//! The target is still restricted to a non-empty host and a validated port by
//! the schema and the API write path.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use worker::Url;

/// Redirects one HTTP check follows before it reports the last response.
/// Bounded so a run's subrequest budget stays predictable.
pub(super) const MAX_REDIRECTS: usize = 3;

const RESERVED_SUFFIXES: &[&str] =
    &["localhost", "local", "localdomain", "internal", "home.arpa", "test", "invalid", "example"];

/// An absolute `http(s)` URL this Worker may request: a public host or a
/// public address, with no credentials in the authority.
pub(super) fn public_url(value: &str) -> Option<Url> {
    if value.is_empty() || value.len() > 2048 || value.chars().any(char::is_whitespace) {
        return None;
    }
    let url = Url::parse(value).ok()?;
    if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let host = url.host_str()?.trim_matches(['[', ']']).trim_end_matches('.');
    if host.is_empty() {
        return None;
    }
    match host.parse::<IpAddr>() {
        Ok(address) => public_address(address).then_some(url),
        Err(_) => public_host(host).then_some(url),
    }
}

/// A DNS name under a known public suffix. IP literals, single-label hosts and
/// special-use suffixes are refused, as the reference's public-suffix check
/// refuses them.
pub(super) fn public_host(host: &str) -> bool {
    let host = host.trim_matches(['[', ']']).trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() || host.len() > 253 || host.parse::<IpAddr>().is_ok() {
        return false;
    }
    if !host.contains('.') {
        return false;
    }
    if RESERVED_SUFFIXES.iter().any(|suffix| host == *suffix || host.ends_with(&format!(".{suffix}"))) {
        return false;
    }
    utopia_domains::Domain::new(&host).is_ok_and(|domain| domain.is_known())
}

/// Whether an address literal may be requested.
pub(super) fn public_address(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(value) => !private_v4(value),
        IpAddr::V6(value) => !private_v6(value),
    }
}

fn private_v4(address: Ipv4Addr) -> bool {
    let octets = address.octets();
    address.is_private()
        || address.is_loopback()
        || address.is_link_local()
        || address.is_broadcast()
        || address.is_documentation()
        || address.is_unspecified()
        || address.is_multicast()
        || octets[0] == 0
        || octets[0] >= 240
        || (octets[0] == 100 && (64..=127).contains(&octets[1]))
        || (octets[0] == 198 && matches!(octets[1], 18 | 19))
        || (octets[0] == 192 && octets[1] == 0 && octets[2] == 0)
}

fn private_v6(address: Ipv6Addr) -> bool {
    let octets = address.octets();
    address.is_loopback()
        || address.is_unspecified()
        || address.is_multicast()
        || octets[0] & 0xFE == 0xFC
        || octets[0] == 0xFE && octets[1] & 0xC0 == 0x80
        || (octets[0], octets[1]) == (0x20, 0x01) && octets[2..4] == [0x0D, 0xB8]
        || address.to_ipv4_mapped().is_some_and(private_v4)
}
