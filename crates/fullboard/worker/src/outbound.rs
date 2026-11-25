//! Outbound destination policy for hosts a request supplies.
//!
//! Mirrors the reference `Utopia\Client\Destinations\PublicInternet` policy and the
//! `Appwrite\Network\Validator\PublicHostname` check: a destination is accepted only when
//! the host is a known public name and **every** address it resolves to is globally
//! routable. The checked address is then pinned into the request URL, with the original
//! authority kept for the `Host` header, so a second DNS answer cannot change where the
//! connection lands between the check and the request.
//!
//! Resolution goes through a public DNS-over-HTTPS resolver rather than the runtime's own
//! resolver, so a name only the local network knows (`/etc/hosts`, a search domain, a
//! cluster service) never resolves. A host that does not resolve is accepted by
//! [`public_url`] and rejected by [`pin`] with [`Refusal::Unresolved`], matching the
//! reference: a host may be stored while it does not answer yet, and is checked again
//! when the connection is made. Callers that validate only must treat `Unresolved` as
//! deferred; callers that dial must refuse it.
//!
//! Runtime note: the Workers `fetch` API has no connect hook and does not let a request
//! set `Host` or the TLS SNI, so the pinned URL is directly usable for plaintext requests
//! and through a transport that takes the address separately (a proxy, or a platform
//! address override). On an `https` destination in this runtime the pin is the checked
//! address the dial path must enforce where its transport allows it; it cannot by itself
//! force the runtime to connect there.
//!
//! Call sites:
//!
//! * `migrations/providers.rs` validates provider endpoints and database hosts.
//! * The webhook delivery and avatar fetch paths still need the same call; see
//!   `docs/security-verification.md` finding 10 for the exact lines.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use futures_util::future::try_join;
use serde::Deserialize;
use worker::{Method, Result, Url};

use crate::project::proxy::fetch_cloudflare;

/// Public DNS-over-HTTPS resolver. The runtime's own resolver is deliberately not used.
const RESOLVER: &str = "https://cloudflare-dns.com/dns-query";

/// Why a destination was refused.
pub(crate) enum Refusal {
    /// A literal or resolved address is private, loopback, link-local or reserved.
    Address(String),
    /// The name has no address, so a connection cannot be pinned to a checked one.
    Unresolved(String),
}

impl Refusal {
    pub(crate) fn message(&self) -> &str {
        match self {
            Self::Address(message) | Self::Unresolved(message) => message,
        }
    }
}

/// A checked destination. `url` carries the checked address and `host` the original
/// authority, for a transport that can send the `Host` header or SNI separately.
pub(crate) struct Pinned {
    pub(crate) url: Url,
    pub(crate) host: String,
}

#[derive(Deserialize)]
struct AnswerSet {
    #[serde(rename = "Status")]
    status: u16,
    #[serde(rename = "TC", default)]
    truncated: bool,
    #[serde(rename = "Answer", default)]
    answers: Vec<Answer>,
}

#[derive(Deserialize)]
struct Answer {
    #[serde(rename = "type")]
    kind: u16,
    data: String,
}

/// An absolute `http(s)` URL on a public host, with no userinfo.
pub(crate) fn public_url(value: &str) -> Option<Url> {
    if value.is_empty() || value.len() > 2048 {
        return None;
    }
    let url = Url::parse(value).ok()?;
    if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    public_host(url.host_str()?).then_some(url)
}

/// A hostname with a public suffix, or a public IP literal. Special-use suffixes,
/// single-label names and private literals are refused before any lookup.
pub(crate) fn public_host(value: &str) -> bool {
    let host = normalize_host(value);
    if host.is_empty()
        || host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
    {
        return false;
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        return public_address(ip);
    }
    if host.contains(':') {
        return false;
    }
    let labels_ok = host.contains('.')
        && host
            .split('.')
            .all(|label| !label.is_empty() && label.len() <= 63 && !label.starts_with('-') && !label.ends_with('-'));
    labels_ok && utopia_domains::Domain::new(&host).is_ok_and(|domain| domain.is_known())
}

/// A globally routable address. Everything a connection must never reach on a user's
/// behalf: private, loopback, link-local, multicast, documentation, CGNAT, benchmarking,
/// discard, the cloud metadata address, and the IPv6 forms that carry an IPv4 destination
/// (mapped, compatible, translated, 6to4, Teredo).
pub(crate) fn public_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => public_v4(ip),
        IpAddr::V6(ip) => public_v6(ip),
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    if ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_unspecified()
        || ip.is_multicast()
    {
        return false;
    }
    // The ranges PHP's FILTER_FLAG_NO_PRIV_RANGE | FILTER_FLAG_NO_RES_RANGE do not
    // cover: "this network", CGNAT (RFC 6598), IETF protocol assignments, the 6to4
    // relay anycast, benchmarking, and the reserved/broadcast end of the space.
    !matches!(
        ip.octets(),
        [0, ..] | [100, 64..=127, ..] | [192, 0, 0, _] | [192, 88, 99, _] | [198, 18..=19, ..] | [240..=255, ..]
    )
}

fn public_v6(ip: Ipv6Addr) -> bool {
    let segments = ip.segments();
    // `fec0::/10` is the deprecated site-local range.
    let site_local = segments[0] & 0xffc0 == 0xfec0;
    if ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_unique_local()
        || ip.is_unicast_link_local()
        || ip.is_multicast()
        || site_local
    {
        return false;
    }
    // IPv4-mapped (`::ffff:127.0.0.1`, `::ffff:7f00:1`) and the deprecated
    // IPv4-compatible `::/96` range: refused outright, never judged as IPv6.
    if segments[..5].iter().all(|segment| *segment == 0) && segments[5] == 0xffff {
        return false;
    }
    if segments[..6].iter().all(|segment| *segment == 0) {
        return false;
    }
    // `64:ff9b::/96` and `64:ff9b:1::/48` translate IPv4;
    // `100::/64` is discard; `2001::/32` is Teredo; `2001:db8::/32` is documentation;
    // `2002::/16` is 6to4, which can embed a private IPv4 address.
    !matches!((segments[0], segments[1]), (0x0064, 0xff9b) | (0x0100, 0) | (0x2001, 0) | (0x2001, 0x0db8) | (0x2002, _))
}

/// Resolve a host to the address a connection must use, refusing every non-public answer.
pub(crate) async fn resolve_address(host: &str) -> std::result::Result<IpAddr, Refusal> {
    let host = normalize_host(host);
    if host.is_empty() {
        return Err(Refusal::Unresolved("Hostname is empty.".to_owned()));
    }
    if let Ok(address) = host.parse::<IpAddr>() {
        if !public_address(address) {
            return Err(Refusal::Address(format!("Address {host} is in a private or reserved range.")));
        }
        return Ok(address);
    }
    let addresses = resolve(&host).await;
    if addresses.is_empty() {
        return Err(Refusal::Unresolved(format!("Hostname {host} does not resolve.")));
    }
    if let Some(address) = addresses.iter().find(|address| !public_address(**address)) {
        return Err(Refusal::Address(format!("Hostname {host} resolves to private or reserved address {address}.")));
    }
    Ok(addresses[0])
}

/// Resolve the URL host and pin the checked address into its place. The returned `host`
/// keeps the original authority for the `Host` header.
pub(crate) async fn pin(url: &Url) -> std::result::Result<Pinned, Refusal> {
    let Some(host) = url.host_str() else {
        return Err(Refusal::Unresolved("Hostname is empty.".to_owned()));
    };
    let authority = match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    };
    let address = resolve_address(host).await?;
    let literal = match address {
        IpAddr::V4(address) => address.to_string(),
        IpAddr::V6(address) => format!("[{address}]"),
    };
    let mut pinned = url.clone();
    pinned.set_host(Some(&literal)).map_err(|_| Refusal::Unresolved(format!("Hostname {host} cannot be pinned.")))?;
    Ok(Pinned { url: pinned, host: authority })
}

fn normalize_host(value: &str) -> String {
    value.trim().trim_start_matches('[').trim_end_matches(']').trim_end_matches('.').to_ascii_lowercase()
}

/// Every A and AAAA answer, or none when the resolver fails or the name does not exist.
/// Both families are required: a resolver that answers only one is treated as failing,
/// so a hostname never resolves to half its addresses.
async fn resolve(host: &str) -> Vec<IpAddr> {
    let Ok(endpoint) = Url::parse(RESOLVER) else { return Vec::new() };
    let Ok((v4, v6)) = try_join(query(&endpoint, host, "A", 1), query(&endpoint, host, "AAAA", 28)).await else {
        return Vec::new();
    };
    v4.into_iter().chain(v6).collect()
}

async fn query(endpoint: &Url, host: &str, kind: &str, code: u16) -> Result<Vec<IpAddr>> {
    let mut url = endpoint.clone();
    url.query_pairs_mut().append_pair("name", host).append_pair("type", kind);
    let (status, body) = fetch_cloudflare(Method::Get, &url, "application/dns-json", None, None).await?;
    if status != 200 {
        return Err(worker::Error::RustError(format!("DNS resolver returned HTTP {status}")));
    }
    let answer: AnswerSet = serde_json::from_slice(&body)?;
    if answer.truncated || !matches!(answer.status, 0 | 3) {
        return Err(worker::Error::RustError("DNS resolver returned an incomplete answer".into()));
    }
    Ok(answer
        .answers
        .into_iter()
        .filter(|answer| answer.kind == code)
        .filter_map(|answer| answer.data.parse().ok())
        .collect())
}
