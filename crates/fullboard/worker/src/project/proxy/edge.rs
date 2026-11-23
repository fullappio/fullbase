use std::net::IpAddr;

use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use worker::{AbortSignal, Env, Fetch, Headers, Method, Request, RequestInit, RequestRedirect, Result, Url};

use crate::origin::variable;

pub(super) struct Edge {
    api: Url,
    pub(super) dns: Url,
    token: Option<String>,
    pub(super) tagged: bool,
}

#[derive(Deserialize)]
struct Envelope<T> {
    success: bool,
    result: Option<T>,
}

#[derive(Deserialize)]
pub(super) struct Hostname {
    pub(super) id: String,
    pub(super) hostname: String,
    pub(super) status: Option<String>,
    pub(super) ssl: Option<Ssl>,
    pub(super) custom_metadata: Option<Value>,
    pub(super) verification_errors: Option<Vec<String>>,
}

#[derive(Deserialize)]
pub(super) struct Ssl {
    pub(super) status: Option<String>,
    pub(super) method: Option<String>,
    #[serde(rename = "type")]
    pub(super) kind: Option<String>,
    pub(super) settings: Option<Value>,
    pub(super) expires_on: Option<String>,
    pub(super) validation_errors: Option<Vec<ValidationError>>,
}

#[derive(Deserialize)]
pub(super) struct ValidationError {
    pub(super) message: Option<String>,
}

impl Edge {
    pub(super) fn from_env(env: &Env) -> Result<Option<Self>> {
        let fixture = variable(env, "APP_PROXY_FIXTURE_ORIGIN");
        let (base, dns, zone, token) = if let Some(origin) = fixture {
            if variable(env, "APP_PROXY_ZONE_ID").is_some() {
                return Err(failure("Proxy fixture and production zone are mutually exclusive"));
            }
            let origin = Url::parse(&origin)?;
            if origin.scheme() != "http"
                || !matches!(origin.host(), Some(worker::url::Host::Ipv4(ip)) if ip.is_loopback())
                    && !matches!(origin.host(), Some(worker::url::Host::Ipv6(ip)) if ip.is_loopback())
                || origin.port().is_none()
                || !origin.username().is_empty()
                || origin.password().is_some()
                || origin.path() != "/"
                || origin.query().is_some()
                || origin.fragment().is_some()
            {
                return Err(failure("Proxy fixture origin must be a numeric loopback HTTP origin"));
            }
            let dns = origin.join("dns-query")?;
            (origin, dns, "00000000000000000000000000000000".to_owned(), None)
        } else {
            let Some(zone) = variable(env, "APP_PROXY_ZONE_ID") else {
                return Ok(None);
            };
            if zone.len() != 32 || !zone.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(failure("Invalid Cloudflare SaaS zone identifier"));
            }
            let token = env.secret("APP_PROXY_API_TOKEN")?.to_string();
            if token.is_empty() {
                return Err(failure("Cloudflare SaaS API token is empty"));
            }
            (
                Url::parse("https://api.cloudflare.com/")?,
                Url::parse("https://cloudflare-dns.com/dns-query")?,
                zone,
                Some(token),
            )
        };
        let api = base.join(&format!("client/v4/zones/{zone}/custom_hostnames"))?;
        Ok(Some(Self {
            api,
            dns,
            token,
            tagged: variable(env, "APP_PROXY_CLAIM_METADATA").as_deref() == Some("enabled"),
        }))
    }

    pub(super) async fn find(&self, domain: &str) -> Result<Option<Hostname>> {
        let mut url = self.api.clone();
        url.query_pairs_mut().append_pair("hostname.exact", domain).append_pair("per_page", "5");
        let rows: Vec<Hostname> = self
            .call(Method::Get, url, None)
            .await?
            .ok_or_else(|| failure("Cloudflare Custom Hostnames list endpoint not found"))?;
        let mut matches = rows.into_iter().filter(|row| row.hostname.eq_ignore_ascii_case(domain));
        let entry = matches.next();
        if matches.next().is_some() {
            return Err(failure("Cloudflare returned multiple records for the same hostname"));
        }
        Ok(entry)
    }

    pub(super) async fn get(&self, id: &str) -> Result<Option<Hostname>> {
        self.call(Method::Get, self.resource(id)?, None).await
    }

    pub(super) async fn create(&self, domain: &str, claim: &str) -> Result<Hostname> {
        let mut body = json!({"hostname": domain, "ssl": {"method": "http", "type": "dv", "wildcard": false}});
        if self.tagged {
            body["custom_metadata"] = json!({"fullboard_claim": claim});
        }
        self.call(Method::Post, self.api.clone(), Some(body))
            .await?
            .ok_or_else(|| failure("Cloudflare Custom Hostnames create endpoint not found"))
    }

    pub(super) async fn refresh(&self, hostname: &Hostname) -> Result<()> {
        let settings = hostname.ssl.as_ref().ok_or_else(|| failure("Cloudflare did not return TLS settings"))?;
        let method = settings
            .method
            .as_deref()
            .filter(|value| matches!(*value, "http" | "txt" | "email"))
            .ok_or_else(|| failure("Cloudflare did not return the certificate validation method"))?;
        if settings.kind.as_deref() != Some("dv") {
            return Err(failure("Cloudflare did not return a domain-validated certificate"));
        }
        let mut ssl = json!({"method": method, "type": "dv"});
        if let Some(settings) = &settings.settings {
            if !settings.is_object() {
                return Err(failure("Cloudflare returned invalid TLS settings"));
            }
            ssl["settings"] = settings.clone();
        }
        self.call::<Hostname>(Method::Patch, self.resource(&hostname.id)?, Some(json!({"ssl": ssl})))
            .await?
            .ok_or_else(|| failure("Cloudflare hostname disappeared during validation"))?;
        Ok(())
    }

    pub(super) async fn delete(&self, id: &str) -> Result<()> {
        self.call::<Value>(Method::Delete, self.resource(id)?, None).await?;
        Ok(())
    }

    fn resource(&self, id: &str) -> Result<Url> {
        if !valid_id(id) {
            return Err(failure("Invalid Cloudflare custom hostname identifier"));
        }
        let mut url = self.api.clone();
        url.path_segments_mut().map_err(|_| failure("Invalid Cloudflare API URL"))?.push(id);
        Ok(url)
    }

    async fn call<T: DeserializeOwned>(&self, method: Method, url: Url, body: Option<Value>) -> Result<Option<T>> {
        let (status, bytes) = fetch(method.clone(), &url, "application/json", self.token.as_deref(), body).await?;
        if status == 404 && matches!(method, Method::Get | Method::Delete) {
            return Ok(None);
        }
        if !(200..300).contains(&status) {
            return Err(failure(format!("Cloudflare Custom Hostnames returned HTTP {status}")));
        }
        let Envelope { success, result } = serde_json::from_slice::<Envelope<T>>(&bytes)?;
        if !success || result.is_none() {
            return Err(failure("Cloudflare rejected a custom hostname operation"));
        }
        Ok(result)
    }
}

pub(super) fn valid_id(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

pub(crate) async fn fetch(
    method: Method,
    url: &Url,
    accept: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> Result<(u16, Vec<u8>)> {
    let headers = Headers::new();
    headers.set("Accept", accept)?;
    if let Some(token) = token {
        headers.set("Authorization", &format!("Bearer {token}"))?;
    }
    if body.is_some() {
        headers.set("Content-Type", "application/json")?;
    }
    let mut init = RequestInit::new();
    init.with_method(method).with_headers(headers).with_redirect(RequestRedirect::Error);
    if let Some(body) = body {
        init.with_body(Some(body.to_string().into()));
    }
    let signal: AbortSignal = web_sys::AbortSignal::timeout_with_u32(5_000).into();
    let mut response = Fetch::Request(Request::new_with_init(url.as_str(), &init)?).send_with_signal(&signal).await?;
    let status = response.status_code();
    let body = response.bytes().await?;
    if body.len() > 1024 * 1024 {
        return Err(failure("Cloudflare response exceeds the size limit"));
    }
    Ok((status, body))
}

pub(super) fn failure(message: impl Into<String>) -> worker::Error {
    worker::Error::RustError(message.into())
}

pub(super) fn address_matches(actual: &str, expected: &str) -> bool {
    actual.parse::<IpAddr>().ok().is_some_and(|actual| expected.parse::<IpAddr>().ok() == Some(actual))
}
