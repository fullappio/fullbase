//! Webhook URL rules.
//!
//! The reference validates with `Utopia\Validator\URL` (http or https, a host)
//! followed by `Utopia\Domains\Validator\PublicDomain` (the host must end in a
//! public suffix). The development compose stack additionally allows the
//! `request-catcher-webhook` and `request-catcher-sms` single-label hosts; the
//! same exception is kept here for the local campaign.

use worker::Env;

const TEST_HOSTS: &[&str] = &["request-catcher-webhook", "request-catcher-sms"];
const RESERVED_SUFFIXES: &[&str] =
    &["localhost", "local", "localdomain", "internal", "home.arpa", "test", "invalid", "example"];

pub(super) fn production(env: &Env) -> bool {
    env.var("APP_ENV")
        .map(|value| value.to_string())
        .map_or(true, |value| value.is_empty() || value.eq_ignore_ascii_case("production"))
}

fn test_host_allowed(env: &Env, host: &str) -> bool {
    !production(env) && TEST_HOSTS.iter().any(|allowed| host.eq_ignore_ascii_case(allowed))
}

pub(super) fn valid(env: &Env, value: &str) -> bool {
    if value.is_empty() || value.len() > 2048 || value.chars().any(char::is_whitespace) {
        return false;
    }
    let Ok(url) = worker::Url::parse(value) else { return false };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = url.host_str() else { return false };
    if host.is_empty() {
        return false;
    }
    public_host(env, host)
}

/// A DNS name with a public-looking suffix. IP literals, single-label hosts
/// (except the local request catchers in development), and special-use suffixes
/// are refused, matching the reference's public-suffix check closely enough for
/// every public TLD.
pub(super) fn public_host(env: &Env, host: &str) -> bool {
    let host = host.trim_matches(['[', ']']).trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() || host.parse::<std::net::IpAddr>().is_ok() {
        return false;
    }
    if test_host_allowed(env, &host) {
        return true;
    }
    if !host.contains('.') {
        return false;
    }
    if RESERVED_SUFFIXES.iter().any(|suffix| host == *suffix || host.ends_with(&format!(".{suffix}"))) {
        return false;
    }
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() < 2
        || labels.iter().any(|label| {
            label.is_empty()
                || label.len() > 63
                || label.starts_with('-')
                || label.ends_with('-')
                || !label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
    {
        return false;
    }
    let Some(tld) = labels.last() else { return false };
    if let Some(punycode) = tld.strip_prefix("xn--") {
        punycode.len() >= 2 && punycode.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    } else {
        tld.len() >= 2 && tld.bytes().all(|byte| byte.is_ascii_alphabetic())
    }
}

/// The destination check repeated at delivery time. A webhook accepted in a
/// development workspace that points at the local catcher stops resolving to an
/// allowed destination if the workspace later runs in production.
pub(super) fn deliverable(env: &Env, value: &str) -> bool {
    let Ok(url) = worker::Url::parse(value) else { return false };
    matches!(url.scheme(), "http" | "https") && url.host_str().is_some_and(|host| public_host(env, host))
}
