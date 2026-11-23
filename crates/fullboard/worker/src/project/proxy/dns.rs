use futures_util::future::{join, join_all};
use md5::{Digest, Md5};
use serde::Deserialize;
use serde_json::{Value, json};
use worker::{Env, Method, Result};

use super::edge::{Edge, address_matches, failure, fetch};
use crate::{databases::valid_id, origin::variable};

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
    name: String,
    #[serde(rename = "type")]
    kind: u16,
    data: String,
}

#[derive(Clone, Copy)]
enum Record {
    A,
    Aaaa,
    Cname,
    Txt,
}

impl Record {
    fn name(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::Aaaa => "AAAA",
            Self::Cname => "CNAME",
            Self::Txt => "TXT",
        }
    }

    fn code(self) -> u16 {
        match self {
            Self::A => 1,
            Self::Aaaa => 28,
            Self::Cname => 5,
            Self::Txt => 16,
        }
    }
}

pub(super) struct Inspection {
    pub(super) records: Vec<Value>,
    pub(super) refusal: Option<String>,
}

pub(super) async fn inspect(
    edge: &Edge,
    env: &Env,
    domain: &str,
    project: &str,
    claim: &str,
    document: &Value,
    stamp: &str,
) -> Result<Inspection> {
    let owner_name = format!("_appwrite.{domain}");
    let ownership = assigned_to(edge, domain, project);
    let mut expected_names = settings(env, "APP_PROXY_CNAME_TARGET");
    if expected_names.is_empty() {
        let site = document["deploymentResourceType"] == "site"
            || (document["type"] == "redirect" && document["deploymentResourceType"].is_null());
        if !site {
            expected_names.extend(settings(env, "_APP_DOMAIN_TARGET_CNAME"));
        }
        if site || document["deploymentResourceType"] == "function" {
            expected_names.extend(settings(env, "_APP_DOMAIN_SITES"));
        }
    }
    expected_names.retain(|name| super::valid_domain(name) && name != domain);
    let mut ipv4 = settings(env, "_APP_DOMAIN_TARGET_A");
    ipv4.retain(|ip| ip.parse::<std::net::Ipv4Addr>().is_ok());
    let mut ipv6 = settings(env, "_APP_DOMAIN_TARGET_AAAA");
    ipv6.retain(|ip| ip.parse::<std::net::Ipv6Addr>().is_ok());
    let expected = [(Record::Cname, expected_names), (Record::A, ipv4), (Record::Aaaa, ipv6)];
    let routes: Vec<_> = expected
        .iter()
        .filter(|(_, targets)| !targets.is_empty())
        .map(|(kind, _)| answers(edge, domain, *kind))
        .collect();
    if routes.is_empty() {
        return Err(failure("No SaaS DNS destination is configured for this rule type"));
    }

    let (assigned, checks) = join(ownership, join_all(routes)).await;
    let assigned = assigned?;
    let mut applied = false;
    let mut resolver_failed = false;
    let mut records = Vec::new();
    let previous = document["records"].as_array();
    for ((kind, targets), result) in expected.into_iter().filter(|(_, targets)| !targets.is_empty()).zip(checks) {
        let code = kind.name();
        let mut values = Vec::new();
        let mut matched = false;
        let status = match result {
            Ok(current) => {
                let valid = |actual: &str, expected: &str| match kind {
                    Record::Cname => actual.trim_end_matches('.').eq_ignore_ascii_case(expected),
                    _ => address_matches(actual, expected),
                };
                matched = current.iter().any(|actual| targets.iter().any(|target| valid(actual, target)));
                applied |= matched;
                values =
                    current.into_iter().take(10).map(|value| value.chars().take(255).collect::<String>()).collect();
                if matched {
                    "verified"
                } else if values.is_empty() {
                    "missing"
                } else {
                    "mismatch"
                }
            }
            Err(_) => {
                resolver_failed = true;
                "failed"
            }
        };
        let message = match status {
            "verified" => String::new(),
            "failed" => format!("Cloudflare DNS could not check the {code} record for {domain}."),
            _ => format!("{domain} must have a {code} record pointing to {}.", targets.join(" or ")),
        };
        let expected_value = if matched {
            targets
                .iter()
                .find(|target| {
                    values.iter().any(|actual| match kind {
                        Record::Cname => actual.trim_end_matches('.').eq_ignore_ascii_case(target),
                        _ => address_matches(actual, target),
                    })
                })
                .unwrap_or(&targets[0])
        } else {
            &targets[0]
        };
        let old = previous.and_then(|records| records.iter().find(|record| record["type"] == code));
        let id = format!("{:x}", Md5::digest(format!("{claim}:{code}").as_bytes()));
        let mut record = json!({
            "$id": old.and_then(|old| old["$id"].as_str()).filter(|id| !id.is_empty()).unwrap_or(&id),
            "$createdAt": old.and_then(|old| old["$createdAt"].as_str()).filter(|date| !date.is_empty()).unwrap_or(stamp),
            "$updatedAt": old.and_then(|old| old["$updatedAt"].as_str()).unwrap_or(stamp),
            "type": code, "name": domain, "expected": expected_value, "current": values,
            "status": status, "message": message, "required": false,
        });
        if old != Some(&record) {
            record["$updatedAt"] = json!(stamp);
        }
        records.push(record);
    }
    if !applied && resolver_failed {
        return Err(failure("Cloudflare DNS could not determine the routing destination"));
    }
    let refusal = if !assigned {
        Some(format!("Publish a TXT record at {owner_name} naming project {project} to verify ownership of {domain}."))
    } else if !applied {
        Some(format!("Configure {domain} to point to the Cloudflare SaaS destination."))
    } else {
        None
    };
    Ok(Inspection { records, refusal })
}

pub(super) async fn assigned_to(edge: &Edge, domain: &str, project: &str) -> Result<bool> {
    let records = answers(edge, &format!("_appwrite.{domain}"), Record::Txt).await?;
    let mut assignments = records
        .iter()
        .map(|record| record.strip_prefix('"').and_then(|value| value.strip_suffix('"')).unwrap_or(record))
        .filter(|value| valid_id(value));
    Ok(assignments.next() == Some(project) && assignments.all(|value| value == project))
}

fn settings(env: &Env, name: &str) -> Vec<String> {
    variable(env, name)
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.trim_end_matches('.').to_ascii_lowercase())
        .collect()
}

async fn answers(edge: &Edge, name: &str, kind: Record) -> Result<Vec<String>> {
    let mut url = edge.dns.clone();
    url.query_pairs_mut().append_pair("name", name).append_pair("type", kind.name());
    let (status, bytes) = fetch(Method::Get, &url, "application/dns-json", None, None).await?;
    if status != 200 {
        return Err(failure(format!("Cloudflare DNS returned HTTP {status}")));
    }
    let answer: AnswerSet = serde_json::from_slice(&bytes)?;
    if answer.truncated || !matches!(answer.status, 0 | 3) {
        return Err(failure("Cloudflare DNS returned an incomplete answer"));
    }
    let mut values: Vec<_> = if answer.status == 0 {
        answer
            .answers
            .into_iter()
            .filter(|answer| answer.kind == kind.code() && answer.name.trim_end_matches('.').eq_ignore_ascii_case(name))
            .map(|answer| answer.data)
            .collect()
    } else {
        Vec::new()
    };
    values.sort_unstable();
    values.dedup();
    Ok(values)
}
