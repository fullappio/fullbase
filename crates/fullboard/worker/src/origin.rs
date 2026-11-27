use worker::{Env, Result, Url, d1::D1Database};

const WEB_SCHEMES: [&str; 8] = [
    "http",
    "https",
    "chrome-extension",
    "moz-extension",
    "safari-web-extension",
    "ms-browser-extension",
    "tauri",
    "capacitor",
];

/// `Appwrite\Network\Platform::getNameByScheme()`.
fn platform_name(scheme: &str) -> Option<&'static str> {
    Some(match scheme {
        "http" | "https" => "Web",
        "chrome-extension" => "Web (Chrome Extension)",
        "moz-extension" => "Web (Firefox Extension)",
        "safari-web-extension" => "Web (Safari Extension)",
        "ms-browser-extension" => "Web (Edge Extension)",
        "tauri" => "Web (Tauri)",
        "capacitor" => "Web (Capacitor)",
        "appwrite-ios" => "iOS",
        "appwrite-macos" => "macOS",
        "appwrite-watchos" => "watchOS",
        "appwrite-tvos" => "tvOS",
        "appwrite-android" => "Android",
        "appwrite-windows" => "Windows",
        "appwrite-linux" => "Linux",
        _ => return None,
    })
}

pub(crate) struct Origin<'a> {
    raw: &'a str,
    scheme: &'a str,
    authority: Option<&'a str>,
    host: Option<String>,
}

impl<'a> Origin<'a> {
    pub(crate) fn parse(raw: &'a str) -> Self {
        let (scheme, tail) = raw.split_once(':').filter(|(scheme, _)| is_scheme(scheme)).unwrap_or(("", raw));
        let authority =
            tail.strip_prefix("//").and_then(|url| url.split(['/', '?', '#']).next()).filter(|text| !text.is_empty());
        let host = authority.and_then(authority_host).map(str::to_ascii_lowercase);
        Self { raw, scheme, authority, host }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.raw.is_empty()
    }

    pub(crate) fn host(&self) -> Option<&str> {
        self.host.as_deref().filter(|_| self.well_formed())
    }

    pub(crate) fn can_reflect(&self, allowed: &[String], preflight: bool) -> bool {
        self.well_formed() && self.host.as_deref().is_some_and(|host| preflight || matches_host(allowed, host))
    }

    pub(crate) fn header_value(&self) -> String {
        self.raw.to_ascii_lowercase()
    }

    pub(crate) async fn allowed(
        &self,
        env: &Env,
        db: &D1Database,
        hosts: &[String],
        client_project: Option<&str>,
    ) -> Result<bool> {
        if self.is_empty() {
            return Ok(true);
        }
        if is_web_scheme(self.scheme) {
            return Ok(self.well_formed() && self.host.as_deref().is_some_and(|host| matches_host(hosts, host)));
        }
        if self.scheme.is_empty() || !self.custom_authority() {
            return Ok(false);
        }
        if variable(env, "_APP_CONSOLE_SCHEMA")
            .as_deref()
            .unwrap_or_default()
            .split(',')
            .any(|scheme| scheme == self.scheme)
        {
            return Ok(true);
        }
        match client_project {
            Some(project) => crate::project::allows_origin_scheme(db, project, self.scheme).await,
            None => Ok(false),
        }
    }

    pub(crate) fn denial(&self) -> String {
        let name = match platform_name(self.scheme) {
            Some(name) => name,
            None if self.scheme.is_empty() && self.host.is_none() => return "Invalid Origin.".to_owned(),
            None => {
                return format!(
                    "Invalid Scheme. The scheme used ({}) in the Origin ({}) is not supported. If you are using a custom scheme, please change it to `appwrite-callback-<PROJECT_ID>`",
                    self.scheme, self.raw
                );
            }
        };
        let host = self.host.as_ref().map_or_else(String::new, |host| format!("({host})"));
        format!(
            "Invalid Origin. Register your new client {host} as a new {name} platform on your project console dashboard"
        )
    }

    /// `Appwrite\Network\Validator\Redirect::getDescription()`: the refusal of a
    /// redirect URL names the URL's host and the platform its scheme belongs to.
    pub(crate) fn redirect_denial(&self) -> String {
        if self.scheme.is_empty() && self.host.is_none() {
            return "Invalid URI.".to_owned();
        }
        let name = platform_name(self.scheme).unwrap_or_default();
        let host = self.host.as_ref().map_or_else(String::new, |host| format!("({host})"));
        format!(
            "Invalid URI. Register your new client {host} as a new {name} platform on your project console dashboard"
        )
    }

    /// A browser origin this Worker may echo in `Access-Control-Allow-Origin`: it must name a
    /// plain `host[:port]`, with no userinfo, backslash or control character to smuggle past a
    /// URL parser, and no trailing dot or bare wildcard in the host.
    fn well_formed(&self) -> bool {
        !self.raw.is_empty()
            && !self.scheme.is_empty()
            && !self.raw.contains('\\')
            && !self.raw.chars().any(char::is_control)
            && self.authority.is_some()
            && self.host.is_some()
    }

    /// Custom schemes may omit an authority (`exp://`), but one that is present still has to be
    /// a plain `host[:port]`: a scheme allow list must not smuggle credentials or a port.
    fn custom_authority(&self) -> bool {
        !self.raw.chars().any(char::is_control)
            && self.authority.is_none_or(|authority| authority_host(authority).is_some())
    }
}

fn is_scheme(value: &str) -> bool {
    value.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
}

fn is_web_scheme(scheme: &str) -> bool {
    WEB_SCHEMES.contains(&scheme)
}

/// The host of a `host[:port]` authority, matching what a browser URL parser accepts.
///
/// Rejects userinfo (`@`), backslashes, whitespace/control characters, an empty or ambiguous
/// port, an invalid IPv6 literal, a bare `0`, a trailing or empty label, and hosts longer than
/// the 253 characters `Utopia\Validator\Hostname` allows.
fn authority_host(authority: &str) -> Option<&str> {
    if authority.contains('@')
        || authority.contains('\\')
        || authority.chars().any(|character| character.is_control() || character.is_whitespace())
    {
        return None;
    }
    let (host, tail) = if let Some(rest) = authority.strip_prefix('[') {
        let end = rest.find(']')?;
        rest[..end].parse::<std::net::Ipv6Addr>().ok()?;
        (&authority[..end + 2], &authority[end + 2..])
    } else {
        let end = authority.find(':').unwrap_or(authority.len());
        authority.split_at(end)
    };
    if !tail.is_empty() {
        let port = tail.strip_prefix(':')?;
        if port.is_empty()
            || port.len() > 5
            || !port.bytes().all(|byte| byte.is_ascii_digit())
            || port.parse::<u16>().is_err()
        {
            return None;
        }
    }
    if host.is_empty() || host == "0" {
        return None;
    }
    if host.starts_with('[') {
        return Some(host);
    }
    if host.chars().count() > 253
        || host.starts_with('.')
        || host.ends_with('.')
        || host.contains("..")
        || host.contains(['[', ']', '*', ',', '/', '?', '#'])
    {
        return None;
    }
    Some(host)
}

/// A host configured through the environment. Unlike a request authority it may be a
/// `Hostname` wildcard (`*` or `*.example.com`), and a port is dropped so `_APP_DOMAIN`
/// set to `api.example.com:443` still names the host.
fn configured_host(authority: &str) -> Option<&str> {
    if authority == "*" {
        return Some(authority);
    }
    if let Some(suffix) = authority.strip_prefix("*.") {
        if suffix.contains(':') {
            return None;
        }
        return authority_host(suffix).map(|_| authority);
    }
    authority_host(authority)
}

/// Host allow-list matching, following `Utopia\Validator\Hostname`: an exact entry, `*`, or an
/// entry beginning with `*` whose remainder the host ends with. A deployment that trusts
/// `localhost` also trusts its exact loopback spellings, and no other spelling.
fn matches_host(allowed: &[String], host: &str) -> bool {
    allowed.iter().any(|known| {
        if known == "*" {
            return true;
        }
        if known.eq_ignore_ascii_case(host) {
            return true;
        }
        if known.eq_ignore_ascii_case("localhost") && matches!(host, "127.0.0.1" | "[::1]") {
            return true;
        }
        let known = known.to_ascii_lowercase();
        known.strip_prefix('*').is_some_and(|suffix| host.ends_with(suffix))
    })
}

pub(crate) fn deployment_hosts(env: &Env, url: &Url) -> Vec<String> {
    let domain = variable(env, "_APP_DOMAIN");
    let console = variable(env, "_APP_CONSOLE_DOMAIN");
    let mut hosts = Vec::new();
    if domain.is_none()
        && console.is_none()
        && let Some(host @ ("localhost" | "127.0.0.1" | "[::1]")) = url.host_str()
    {
        hosts.push(host.to_owned());
        if matches!(host, "127.0.0.1" | "[::1]") {
            hosts.push("localhost".to_owned());
        }
    }
    hosts.extend(
        [domain, console, variable(env, "_APP_MIGRATION_HOST")]
            .into_iter()
            .flatten()
            .filter_map(|authority| configured_host(&authority).map(str::to_owned)),
    );
    if let Some(host) = variable(env, "_APP_CONSOLE_URL").and_then(|value| Origin::parse(&value).host) {
        hosts.push(host);
    }
    hosts.iter_mut().for_each(|host| host.make_ascii_lowercase());
    hosts
}

pub(crate) fn variable(env: &Env, name: &str) -> Option<String> {
    env.var(name).ok().map(|value| value.to_string()).filter(|value| !value.is_empty())
}

pub(crate) fn default_console_url(env: &Env) -> String {
    let protocol =
        if variable(env, "_APP_OPTIONS_FORCE_HTTPS").as_deref() == Some("disabled") { "http" } else { "https" };
    let domain = env
        .var("_APP_CONSOLE_DOMAIN")
        .or_else(|_| env.var("_APP_DOMAIN"))
        .map_or_else(|_| "localhost".to_owned(), |value| value.to_string());
    format!("{protocol}://{domain}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allowed(hosts: &[&str], host: &str) -> bool {
        matches_host(&hosts.iter().map(|host| (*host).to_owned()).collect::<Vec<_>>(), host)
    }

    fn origin(raw: &str) -> Origin<'_> {
        Origin::parse(raw)
    }

    #[test]
    fn web_origins_are_matched_by_host_only() {
        let hosts = ["appwrite.io".to_owned(), "localhost".to_owned(), "*.apps.example".to_owned()];
        for raw in [
            "https://appwrite.io",
            "http://appwrite.io",
            "http://appwrite.io:80",
            "https://appwrite.io:443/reset?next=1#ok",
            "https://appwrite.io/@account/reset",
        ] {
            assert!(origin(raw).can_reflect(&hosts, false), "{raw}");
        }
        assert_eq!(origin("https://APPWRITE.IO").header_value(), "https://appwrite.io");
        assert!(origin("https://APPWRITE.IO").can_reflect(&hosts, false));
        assert!(origin("https://pr1.apps.example").can_reflect(&hosts, false));
        assert!(!origin("https://apps.example").can_reflect(&hosts, false));
        assert!(!origin("https://appwrite.io.evil.example").can_reflect(&hosts, false));
        assert!(!origin("https://evil.example").can_reflect(&hosts, false));
    }

    #[test]
    fn loopback_aliases_follow_the_allow_list() {
        let local = ["localhost".to_owned()];
        let literal = ["127.0.0.1".to_owned()];
        for raw in ["http://localhost", "http://localhost:3000", "http://127.0.0.1", "https://[::1]:5173"] {
            assert!(origin(raw).can_reflect(&local, false), "{raw}");
        }
        for raw in ["http://127.0.0.2", "http://localhost."] {
            assert!(!origin(raw).can_reflect(&local, false), "{raw}");
        }
        assert!(origin("http://127.0.0.1:5173").can_reflect(&literal, false));
        assert!(!origin("http://localhost:5173").can_reflect(&literal, false));
        assert!(!origin("http://[::1]:5173").can_reflect(&literal, false));
        for raw in ["http://127.0.0.1.example.com", "http://localhost.example.com", "http://xlocalhost"] {
            assert!(!origin(raw).can_reflect(&local, false), "{raw}");
        }
    }

    #[test]
    fn malformed_authorities_are_never_reflected() {
        let hosts = ["appwrite.io".to_owned(), "localhost".to_owned(), "*".to_owned()];
        for raw in [
            "https://user@appwrite.io",
            "https://user:pass@appwrite.io/reset",
            "https://appwrite.io@evil.example",
            "https://appwrite.io\\@evil.example",
            "https://appwrite.io\\evil.example",
            "https://appwrite.io\t.evil.example",
            "https://appwrite.io\n.evil.example",
            "https://appwrite.io\r.evil.example",
            "https://appwrite.io.",
            "https://appwrite.io:",
            "https://appwrite.io:65536",
            "https://appwrite.io:0000080",
            "https://appwrite.io:80:90",
            "https://appwrite.io:http",
            "https://appwrite.io: 80",
            " https://appwrite.io",
            "https://appwrite.io ",
            "https://*",
            "https://[::1",
            "https://[fe80::1%25eth0]",
            "https://appwrite.io,evil.example",
        ] {
            assert!(!origin(raw).can_reflect(&hosts, false), "{raw}");
        }
    }

    #[test]
    fn a_comma_cannot_join_two_hosts_through_a_wildcard() {
        let hosts = ["*.example.com".to_owned()];
        assert!(origin("https://preview.example.com").can_reflect(&hosts, false));
        assert!(!origin("https://evil.example,preview.example.com").can_reflect(&hosts, false));
    }

    #[test]
    fn malformed_authorities_are_not_preflight_reflected() {
        for raw in [
            "https://user@appwrite.io",
            "https://appwrite.io\\evil.example",
            "https://appwrite.io.",
            "https://appwrite.io:",
            "https://appwrite.io:99999",
            "https://appwrite.io/\t",
        ] {
            assert!(!origin(raw).can_reflect(&[], true), "{raw}");
        }
        assert!(origin("https://Unregistered.INVALID").can_reflect(&[], true));
    }

    #[test]
    fn custom_schemes_need_a_plain_authority() {
        for raw in [
            "exp://",
            "exp:///",
            "exp://index",
            "appwrite-callback-123://",
            "appwrite-callback-123://com.company.appname",
            "appwrite-ios://com.company.appname",
            "appwrite-ios://com.company.appname:8080",
        ] {
            assert!(origin(raw).custom_authority(), "{raw}");
        }
        for raw in [
            "exp://user@index",
            "exp://index\\evil",
            "exp://index:",
            "exp://index:port",
            "exp://index\t",
            "appwrite-callback-123://index.",
        ] {
            assert!(!origin(raw).custom_authority(), "{raw}");
        }
    }

    #[test]
    fn allow_list_wildcards_are_portable() {
        assert!(allowed(&["*.Example.COM"], "preview.example.com"));
        assert!(!allowed(&["*.Example.COM"], "example.com"));
        assert!(allowed(&["*"], "anything.example"));
        assert!(allowed(&["APPWRITE.IO"], "appwrite.io"));
        assert!(allowed(&["localhost"], "127.0.0.1"));
        assert!(!allowed(&["127.0.0.1"], "[::1]"));
        assert_eq!(configured_host("*.example.com"), Some("*.example.com"));
        assert_eq!(configured_host("*"), Some("*"));
        assert_eq!(configured_host("api.example.com:443"), Some("api.example.com"));
        assert_eq!(configured_host("*.example.com:443"), None);
        assert_eq!(configured_host("*.example.com."), None);
        assert_eq!(configured_host("api.example.com."), None);
        assert_eq!(configured_host("api.example.com/path"), None);
    }

    #[test]
    fn empty_and_opaque_origins_are_not_reflected() {
        assert!(origin("").is_empty());
        assert!(!origin("   ").is_empty());
        assert!(!origin("").can_reflect(&[], true));
        assert!(!origin("null").can_reflect(&[], true));
        assert!(!origin("   ").can_reflect(&[], true));
        assert!(!origin("//appwrite.io").well_formed());
    }
}
