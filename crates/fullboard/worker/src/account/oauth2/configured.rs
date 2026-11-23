use serde_json::Value;
use worker::{Url, url::Host};

pub(super) const OPENID_OFFLINE: &[&str] = &["openid", "profile", "email", "offline_access"];

pub(in crate::account) struct Endpoints {
    pub authorization: Url,
    pub token: Url,
    pub userinfo: Url,
    pub fallback_userinfo: Option<Url>,
}

pub(in crate::account) fn handles(provider: &str) -> bool {
    matches!(provider, "auth0" | "authentik" | "fusionauth" | "gitlab" | "keycloak" | "okta")
}

impl Endpoints {
    pub fn resolve(provider: &str, settings: &Value) -> Option<Self> {
        let default = |key: &str| settings[key].as_str().filter(|value| !value.is_empty());
        let (base, prefix, paths): (_, &[&str], _) = match provider {
            "auth0" => (domain(default("auth0Domain")?)?, &[], ["authorize", "oauth/token", "userinfo"]),
            "authentik" => {
                (domain(default("authentikDomain")?)?, &["application", "o"], ["authorize/", "token/", "userinfo/"])
            }
            "fusionauth" => (domain(default("fusionAuthDomain")?)?, &["oauth2"], ["authorize", "token", "userinfo"]),
            "gitlab" => (
                base_url(default("endpoint").unwrap_or("https://gitlab.com"))?,
                &[],
                ["oauth/authorize", "oauth/token", "oauth/userinfo"],
            ),
            "keycloak" => (
                domain(default("keycloakDomain")?)?,
                &["realms", segment(default("keycloakRealm")?)?, "protocol", "openid-connect"],
                ["auth", "token", "userinfo"],
            ),
            "okta" => (
                domain(default("oktaDomain")?)?,
                &["oauth2", segment(default("authorizationServerId").unwrap_or("default"))?, "v1"],
                ["authorize", "token", "userinfo"],
            ),
            _ => return None,
        };
        let [authorization, token, userinfo] = paths.map(|path| append(&base, prefix, path));
        let fallback_userinfo = (provider == "gitlab").then(|| append(&base, &[], "api/v4/user")).flatten();
        Some(Self { authorization: authorization?, token: token?, userinfo: userinfo?, fallback_userinfo })
    }
}

fn segment(value: &str) -> Option<&str> {
    (value.len() <= 256 && !matches!(value, "." | "..") && !value.chars().any(char::is_control)).then_some(value)
}

fn domain(value: &str) -> Option<Url> {
    if value.contains("://") {
        return None;
    }
    base_url(&format!("https://{value}"))
}

fn base_url(value: &str) -> Option<Url> {
    let url = https_url(value.trim_end_matches('/'))?;
    url.query().is_none().then_some(url)
}

pub(super) fn https_url(value: &str) -> Option<Url> {
    if value.len() > 2048 || !value.starts_with("https://") || value.chars().any(|ch| ch.is_control() || ch == '\\') {
        return None;
    }
    let url = Url::parse(value).ok()?;
    let Host::Domain(host) = url.host()? else { return None };
    if !url.username().is_empty()
        || url.password().is_some()
        || url.port() == Some(0)
        || url.fragment().is_some()
        || !host.contains('.')
        || host.ends_with('.')
        || matches!(host.rsplit('.').next(), Some("internal" | "local" | "localhost" | "onion"))
        || !host.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
    {
        return None;
    }
    Some(url)
}

fn append(base: &Url, prefix: &[&str], path: &str) -> Option<Url> {
    let mut url = base.clone();
    url.path_segments_mut().ok()?.pop_if_empty().extend(prefix.iter().copied().chain(path.split('/')));
    Some(url)
}
