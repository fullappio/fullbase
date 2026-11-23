use worker::{Env, Result, Url, d1::D1Database};

pub(crate) struct Origin<'a> {
    raw: &'a str,
    scheme: &'a str,
    authority: Option<&'a str>,
    host: Option<String>,
}

impl<'a> Origin<'a> {
    pub(crate) fn parse(raw: &'a str) -> Self {
        let raw = raw.trim();
        let (scheme, tail) = raw
            .split_once(':')
            .filter(|(scheme, _)| {
                scheme.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
                    && scheme.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
            })
            .unwrap_or(("", raw));
        let authority =
            tail.strip_prefix("//").and_then(|url| url.split(['/', '?', '#']).next()).filter(|text| !text.is_empty());
        let host = authority.and_then(authority_host).map(str::to_ascii_lowercase);
        Self { raw, scheme, authority, host }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.raw.is_empty()
    }

    pub(crate) fn host(&self) -> Option<&str> {
        self.host.as_deref().filter(|_| self.normalized_authority())
    }

    pub(crate) fn can_reflect(&self, allowed: &[String], preflight: bool) -> bool {
        !self.is_empty()
            && self.normalized_authority()
            && self.host.as_deref().is_some_and(|host| preflight || matches_host(allowed, host))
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
        if matches!(
            self.scheme,
            "http"
                | "https"
                | "chrome-extension"
                | "moz-extension"
                | "safari-web-extension"
                | "ms-browser-extension"
                | "tauri"
                | "capacitor"
        ) {
            return Ok(
                self.normalized_authority() && self.host.as_deref().is_some_and(|host| matches_host(hosts, host))
            );
        }
        if self.scheme.is_empty() {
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
        let name = match self.scheme {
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
            "" if self.host.is_none() => return "Invalid Origin.".to_owned(),
            scheme => {
                return format!(
                    "Invalid Scheme. The scheme used ({scheme}) in the Origin ({}) is not supported. If you are using a custom scheme, please change it to `appwrite-callback-<PROJECT_ID>`",
                    self.raw
                );
            }
        };
        let host = self.host.as_ref().map_or_else(String::new, |host| format!("({host})"));
        format!(
            "Invalid Origin. Register your new client {host} as a new {name} platform on your project console dashboard"
        )
    }

    fn normalized_authority(&self) -> bool {
        self.authority
            .is_some_and(|value| value.bytes().all(|byte| !byte.is_ascii_control() && !matches!(byte, b'\\' | b'@')))
    }
}

fn authority_host(authority: &str) -> Option<&str> {
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    let (host, tail) = if host_port.starts_with('[') {
        let end = host_port.find(']')?;
        host_port[1..end].parse::<std::net::Ipv6Addr>().ok()?;
        (&host_port[..=end], &host_port[end + 1..])
    } else {
        let end = host_port.find(':').unwrap_or(host_port.len());
        host_port.split_at(end)
    };
    if !tail.is_empty() {
        let port = tail.strip_prefix(':')?;
        if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) || port.parse::<u16>().is_err() {
            return None;
        }
    }
    (!host.is_empty() && host != "0" && !host.bytes().any(|byte| byte.is_ascii_whitespace())).then_some(host)
}

fn matches_host(allowed: &[String], host: &str) -> bool {
    allowed.iter().any(|known| {
        known == "*"
            || known.eq_ignore_ascii_case(host)
            || (known.eq_ignore_ascii_case("localhost") && matches!(host, "127.0.0.1" | "[::1]"))
            || known.strip_prefix('*').is_some_and(|suffix| host.ends_with(suffix))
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
            .filter_map(|authority| authority_host(&authority).map(str::to_owned)),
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
