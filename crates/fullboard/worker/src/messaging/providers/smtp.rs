use std::net::IpAddr;

use futures_util::future::try_join;
use serde::Deserialize;
use worker::{Env, Error, Method, Result, Url, url::Host};

use crate::{origin::variable, project::proxy::fetch_cloudflare};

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

pub(super) async fn validate(env: &Env, hosts: &str) -> Result<std::result::Result<(), String>> {
    let mut servers = hosts.split(';').map(str::trim).filter(|host| !host.is_empty()).peekable();
    if servers.peek().is_none() {
        return Ok(Err("Hostname is empty.".into()));
    }
    let mut dns = None;
    for host in servers {
        let host = if matches!(host.get(..6).map(str::to_ascii_lowercase).as_deref(), Some("ssl://" | "tls://")) {
            &host[6..]
        } else {
            host
        };
        let host = match host.rsplit_once(':') {
            Some((name, port))
                if !port.is_empty()
                    && port.bytes().all(|byte| byte.is_ascii_digit())
                    && (!name.contains(':') || name.starts_with('[') && name.ends_with(']')) =>
            {
                name
            }
            _ => host,
        };
        let host = host.trim_matches([' ', '\t', '\n', '\r', '\0', '\x0b', '[', ']']).to_ascii_lowercase();
        if host.is_empty() {
            return Ok(Err("Hostname is empty.".into()));
        }

        if let Ok(address) = host.parse::<IpAddr>() {
            if !public(address) {
                return Ok(Err(format!("Address {host} is in a private or reserved range.")));
            }
            continue;
        }
        // Unresolved names may be stored. Resolve connectable names before accepting them.
        let name = match Host::parse(&host) {
            Ok(Host::Domain(name)) => name,
            Ok(Host::Ipv4(address)) => {
                if !public(address.into()) {
                    return Ok(Err(format!("Address {host} is in a private or reserved range.")));
                }
                continue;
            }
            Ok(Host::Ipv6(address)) => {
                if !public(address.into()) {
                    return Ok(Err(format!("Address {host} is in a private or reserved range.")));
                }
                continue;
            }
            Err(_) => return Ok(Err(format!("Hostname {host} is invalid."))),
        };
        if dns.is_none() {
            dns = Some(resolver(env)?);
        }
        let dns = dns.as_ref().expect("resolver is initialized");
        // The reference keeps a name it cannot resolve yet and checks again when it dials.
        // A resolver failure is therefore not a validation refusal; a resolved private
        // address still is.
        let Ok((v4, v6)) = try_join(answers(dns, &name, "A", 1), answers(dns, &name, "AAAA", 28)).await else {
            continue;
        };
        if let Some(address) = v4.into_iter().chain(v6).find(|address| !public(*address)) {
            return Ok(Err(format!("Hostname {host} resolves to private or reserved address {address}.")));
        }
    }
    Ok(Ok(()))
}

fn resolver(env: &Env) -> Result<Url> {
    let Some(fixture) = variable(env, "APP_SMTP_DNS_FIXTURE_ORIGIN") else {
        return Ok(Url::parse("https://cloudflare-dns.com/dns-query")?);
    };
    let origin = Url::parse(&fixture)?;
    let loopback = match origin.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    };
    if !loopback
        || origin.scheme() != "http"
        || origin.port().is_none()
        || !origin.username().is_empty()
        || origin.password().is_some()
        || origin.path() != "/"
        || origin.query().is_some()
        || origin.fragment().is_some()
    {
        return Err(Error::RustError("SMTP DNS fixture must be a numeric loopback HTTP origin".into()));
    }
    Ok(origin.join("dns-query")?)
}

async fn answers(endpoint: &Url, name: &str, kind: &str, code: u16) -> Result<Vec<IpAddr>> {
    let mut url = endpoint.clone();
    url.query_pairs_mut().append_pair("name", name).append_pair("type", kind);
    let (status, bytes) = fetch_cloudflare(Method::Get, &url, "application/dns-json", None, None).await?;
    if status != 200 {
        return Err(Error::RustError(format!("Cloudflare DNS returned HTTP {status}")));
    }
    let answer: AnswerSet = serde_json::from_slice(&bytes)?;
    if answer.truncated || !matches!(answer.status, 0 | 3) {
        return Err(Error::RustError("Cloudflare DNS returned an incomplete answer".into()));
    }
    if answer.status == 3 {
        return Ok(Vec::new());
    }
    answer
        .answers
        .into_iter()
        .filter(|answer| answer.kind == code)
        .map(|answer| {
            answer.data.parse().map_err(|_| Error::RustError("Cloudflare DNS returned an invalid address".into()))
        })
        .collect()
}

fn public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => !matches!(
            address.octets(),
            [0 | 10 | 127 | 224..=255, ..]
                | [100, 64..=127, ..]
                | [169, 254, ..]
                | [172, 16..=31, ..]
                | [192, 168, ..]
                | [192, 0, 0 | 2, _]
                | [198, 18 | 19, ..]
                | [198, 51, 100, _]
                | [203, 0, 113, _]
        ),
        IpAddr::V6(address) => {
            let segments = address.segments();
            !address.is_unspecified()
                && !address.is_loopback()
                && !address.is_unique_local()
                && !address.is_unicast_link_local()
                && !address.is_multicast()
                && address.to_ipv4_mapped().is_none()
                && !matches!(
                    segments,
                    [0x0064, 0xff9b, 0, 0, 0, 0, ..]
                        | [0x0064, 0xff9b, 1, ..]
                        | [0x0100, 0, 0, 0, ..]
                        | [0x2001, 0 | 0x0db8, ..]
                        | [0x2002, ..]
                )
        }
    }
}
