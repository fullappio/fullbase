//! Provider delivery adapters.
//!
//! These follow the reference adapters' request shapes and map their answers the
//! same way: a 2xx is a delivery, a client refusal is permanent, and a timeout,
//! rate limit or 5xx is worth retrying. Nothing is reported as sent without a
//! provider answer.
//!
//! The reference reaches SMTP over raw sockets and APNs/FCM over their signed
//! APIs; those are not ported here. They answer `Unsupported` instead of
//! pretending to deliver.
//!
//! A successful send returns the provider's own message identifier when the
//! provider exposes one. The queued dispatcher stores it on the recipient row
//! so a provider-side trace can be recovered later; the provider test route
//! ignores it.

use std::net::IpAddr;

use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::StreamExt;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use worker::{
    AbortSignal, Env, Error, Fetch, Headers, Method, Request, RequestInit, RequestRedirect, Result, Url,
    url::form_urlencoded,
};

use crate::origin;

use super::Selection;

const TIMEOUT_MS: u32 = 10_000;
const MAX_RESPONSE_BYTES: usize = 65_536;
const MAX_RECEIPT_CHARS: usize = 256;
const DEFAULT_SUBJECT: &str = "Test message";
const DEFAULT_CONTENT: &str = "This is a test message from Appwrite.";

pub(crate) struct Message<'a> {
    pub(crate) to: &'a str,
    pub(crate) subject: &'a str,
    pub(crate) content: &'a str,
    pub(crate) html: bool,
    pub(crate) cc: Vec<String>,
    pub(crate) bcc: Vec<String>,
    pub(crate) reply_to: Option<&'a str>,
    /// The push payload. Email and SMS adapters ignore it.
    pub(crate) push: Option<&'a Map<String, Value>>,
    /// Stable provider-side deduplication key for adapters that support one.
    pub(crate) idempotency_key: Option<&'a str>,
}

impl<'a> Message<'a> {
    pub(crate) fn simple(to: &'a str, subject: &'a str, content: &'a str) -> Self {
        Self {
            to,
            subject,
            content,
            html: false,
            cc: Vec::new(),
            bcc: Vec::new(),
            reply_to: None,
            push: None,
            idempotency_key: None,
        }
    }
}

pub(crate) enum Failure {
    /// The provider refused the request; repeating it gets the same answer.
    Permanent(String),
    /// The provider or the network did not answer; the request may succeed later.
    Transient(String),
    /// This worker has no adapter for the provider.
    Unsupported(String),
}

impl Failure {
    pub(crate) fn message(&self) -> &str {
        match self {
            Self::Permanent(message) | Self::Transient(message) | Self::Unsupported(message) => message,
        }
    }
}

pub(crate) async fn send(
    env: &Env,
    provider: &Selection,
    credentials: &Map<String, Value>,
    message: &Message<'_>,
) -> std::result::Result<Option<String>, Failure> {
    match (provider.provider.as_str(), provider.channel.as_str()) {
        ("mock", "email" | "sms") => mock(env, provider, message).await,
        ("mock", "push") => mock_push(env, provider, message).await,
        ("mock", _) => Err(Failure::Unsupported(format!(
            "Delivery through the mock {} provider is not implemented in this worker.",
            provider.channel
        ))),
        ("resend", "email") => resend(env, credentials, &provider.options, message).await,
        ("mailgun", "email") => mailgun(env, credentials, &provider.options, message).await,
        ("sendgrid", "email") => sendgrid(env, credentials, &provider.options, message).await,
        ("twilio", "sms") => twilio(env, credentials, &provider.options, message).await,
        (name, channel) => Err(Failure::Unsupported(format!(
            "Delivery through the {name} {channel} provider is not implemented in this worker."
        ))),
    }
}

pub(super) fn defaults<'a>(input: &'a Map<String, Value>) -> (&'a str, &'a str) {
    let text = |name: &str| input.get(name).and_then(Value::as_str).filter(|value| !value.is_empty());
    (text("subject").unwrap_or(DEFAULT_SUBJECT), text("content").unwrap_or(DEFAULT_CONTENT))
}

/// Stable key for providers that deduplicate retries themselves (Resend's
/// `Idempotency-Key`). It is scoped by message and recipient so two messages
/// with the same destination never collapse into one delivery.
pub(crate) fn idempotency(message: &str, recipient: &str) -> String {
    format!("{:x}", Sha256::digest(format!("{message}:{recipient}").as_bytes()))
}

async fn mock(
    env: &Env,
    provider: &Selection,
    message: &Message<'_>,
) -> std::result::Result<Option<String>, Failure> {
    let url = mock_endpoint(env, provider)?;
    let body = if provider.channel == "sms" {
        json!({
            "to": message.to,
            "message": message.content,
            "from": text(&provider.options, "from").unwrap_or(""),
            "provider": provider.provider,
            "channel": provider.channel,
        })
    } else {
        json!({
            "to": message.to,
            "subject": message.subject,
            "content": message.content,
            "provider": provider.provider,
            "channel": provider.channel,
        })
    };
    let answer = post(&url, &json_headers(), &body.to_string()).await?;
    if (200..300).contains(&answer.status) {
        Ok(receipt(&answer.body, &["/id"]))
    } else {
        Err(classify(&provider.provider, &answer))
    }
}

async fn mock_push(
    env: &Env,
    provider: &Selection,
    message: &Message<'_>,
) -> std::result::Result<Option<String>, Failure> {
    let url = mock_endpoint(env, provider)?;
    let mut body = Map::new();
    body.insert("to".into(), json!([message.to]));
    for key in [
        "title",
        "body",
        "data",
        "action",
        "sound",
        "image",
        "icon",
        "color",
        "tag",
        "badge",
        "contentAvailable",
        "critical",
        "priority",
        "channelId",
        "mutableContent",
    ] {
        if let Some(value) = message.push.and_then(|data| data.get(key)).filter(|value| !value.is_null()) {
            body.insert(key.into(), value.clone());
        }
    }
    let answer = post(&url, &json_headers(), &Value::Object(body).to_string()).await?;
    if (200..300).contains(&answer.status) {
        Ok(receipt(&answer.body, &["/id"]))
    } else {
        Err(classify(&provider.provider, &answer))
    }
}

fn mock_endpoint(env: &Env, provider: &Selection) -> std::result::Result<Url, Failure> {
    if !development(env) {
        return Err(Failure::Unsupported("The mock provider is only available in development.".into()));
    }
    let endpoint = text(&provider.options, "endpoint")
        .ok_or_else(|| Failure::Permanent("The mock provider has no endpoint option.".into()))?;
    let url = Url::parse(endpoint)
        .map_err(|_| Failure::Permanent("The mock provider endpoint is not a valid URL.".into()))?;
    if !loopback(&url) || url.scheme() != "http" {
        return Err(Failure::Permanent("The mock provider endpoint must be a loopback HTTP URL.".into()));
    }
    Ok(url)
}

async fn resend(
    env: &Env,
    credentials: &Map<String, Value>,
    options: &Map<String, Value>,
    message: &Message<'_>,
) -> std::result::Result<Option<String>, Failure> {
    let api_key = required(credentials, "apiKey", "Resend API key")?;
    let from = sender(options, "Resend sender email")?;
    let mut body = Map::new();
    body.insert("from".into(), json!(from));
    body.insert("to".into(), json!([message.to]));
    body.insert("subject".into(), json!(message.subject));
    body.insert(if message.html { "html".into() } else { "text".into() }, json!(message.content));
    if !message.cc.is_empty() {
        body.insert("cc".into(), json!(message.cc));
    }
    if !message.bcc.is_empty() {
        body.insert("bcc".into(), json!(message.bcc));
    }
    if let Some(reply) = message.reply_to.filter(|value| !value.is_empty() && *value != "0") {
        body.insert("reply_to".into(), json!([reply]));
    }
    let mut headers = json_headers();
    headers.push(("Authorization".into(), format!("Bearer {api_key}")));
    if let Some(key) = message.idempotency_key {
        headers.push(("Idempotency-Key".into(), key.to_owned()));
    }
    let url = endpoint(env, Url::parse("https://api.resend.com/emails").map_err(Error::from))?;
    let answer = post(&url, &headers, &Value::Object(body).to_string()).await?;
    if (200..300).contains(&answer.status) {
        Ok(receipt(&answer.body, &["/id", "/data/0/id"]))
    } else {
        Err(classify("Resend", &answer))
    }
}

async fn mailgun(
    env: &Env,
    credentials: &Map<String, Value>,
    options: &Map<String, Value>,
    message: &Message<'_>,
) -> std::result::Result<Option<String>, Failure> {
    let api_key = required(credentials, "apiKey", "Mailgun API key")?;
    let domain = required(credentials, "domain", "Mailgun domain")?;
    let from = sender(options, "Mailgun sender email")?;
    let host = if boolean(credentials, "isEuRegion") { "api.eu.mailgun.net" } else { "api.mailgun.net" };
    let url = endpoint(env, Url::parse(&format!("https://{host}/v3/{domain}/messages")).map_err(Error::from))?;
    let mut form = form_urlencoded::Serializer::new(String::new());
    form.append_pair("from", &from);
    form.append_pair("to", message.to);
    form.append_pair("subject", message.subject);
    form.append_pair(if message.html { "html" } else { "text" }, message.content);
    if !message.cc.is_empty() {
        form.append_pair("cc", &message.cc.join(","));
    }
    if !message.bcc.is_empty() {
        form.append_pair("bcc", &message.bcc.join(","));
    }
    if let Some(reply) = message.reply_to.filter(|value| !value.is_empty() && *value != "0") {
        form.append_pair("h:Reply-To", reply);
    }
    let headers = vec![
        ("Authorization".into(), format!("Basic {}", STANDARD.encode(format!("api:{api_key}")))),
        ("Content-Type".into(), "application/x-www-form-urlencoded".into()),
    ];
    let answer = post(&url, &headers, &form.finish()).await?;
    if (200..300).contains(&answer.status) {
        Ok(receipt(&answer.body, &["/id"]))
    } else {
        Err(classify("Mailgun", &answer))
    }
}

async fn sendgrid(
    env: &Env,
    credentials: &Map<String, Value>,
    options: &Map<String, Value>,
    message: &Message<'_>,
) -> std::result::Result<Option<String>, Failure> {
    let api_key = required(credentials, "apiKey", "Sendgrid API key")?;
    let email = required(options, "fromEmail", "Sendgrid sender email")?;
    let mut from = json!({"email": email});
    if let Some(name) = text(options, "fromName") {
        from["name"] = json!(name);
    }
    let mut personalization = json!({"to": [{"email": message.to}], "subject": message.subject});
    if !message.cc.is_empty() {
        personalization["cc"] = json!(message.cc.iter().map(|email| json!({"email": email})).collect::<Vec<_>>());
    }
    if !message.bcc.is_empty() {
        personalization["bcc"] = json!(message.bcc.iter().map(|email| json!({"email": email})).collect::<Vec<_>>());
    }
    let mut body = json!({
        "personalizations": [personalization],
        "from": from,
        "subject": message.subject,
        "content": [{
            "type": if message.html { "text/html" } else { "text/plain" },
            "value": message.content,
        }],
    });
    if let Some(reply) = message.reply_to.filter(|value| !value.is_empty() && *value != "0") {
        body["reply_to"] = json!([{"email": reply}]);
    }
    let mut headers = json_headers();
    headers.push(("Authorization".into(), format!("Bearer {api_key}")));
    let url = endpoint(env, Url::parse("https://api.sendgrid.com/v3/mail/send").map_err(Error::from))?;
    let answer = post(&url, &headers, &body.to_string()).await?;
    // Sendgrid answers 202 Accepted; any other status is a refusal even when it is a 2xx.
    if answer.status == 202 {
        Ok(answer.message_id)
    } else if (200..300).contains(&answer.status) {
        Err(Failure::Permanent(format!("Sendgrid returned HTTP {}.", answer.status)))
    } else {
        Err(classify("Sendgrid", &answer))
    }
}

async fn twilio(
    env: &Env,
    credentials: &Map<String, Value>,
    options: &Map<String, Value>,
    message: &Message<'_>,
) -> std::result::Result<Option<String>, Failure> {
    let account_sid = required(credentials, "accountSid", "Twilio account SID")?;
    let auth_token = required(credentials, "authToken", "Twilio auth token")?;
    let from = text(options, "from");
    let service = text(credentials, "messagingServiceSid");
    if from.is_none() && service.is_none() {
        return Err(Failure::Permanent("The provider is missing its Twilio sender.".into()));
    }
    let url = endpoint(
        env,
        Url::parse(&format!("https://api.twilio.com/2010-04-01/Accounts/{account_sid}/Messages.json"))
            .map_err(Error::from),
    )?;
    let mut form = form_urlencoded::Serializer::new(String::new());
    form.append_pair("Body", message.content);
    if let Some(from) = from {
        form.append_pair("From", from);
    }
    if let Some(service) = service {
        form.append_pair("MessagingServiceSid", service);
    }
    form.append_pair("To", message.to);
    let headers = vec![
        ("Authorization".into(), format!("Basic {}", STANDARD.encode(format!("{account_sid}:{auth_token}")))),
        ("Content-Type".into(), "application/x-www-form-urlencoded".into()),
    ];
    let answer = post(&url, &headers, &form.finish()).await?;
    if (200..300).contains(&answer.status) {
        Ok(receipt(&answer.body, &["/sid"]))
    } else {
        Err(classify("Twilio", &answer))
    }
}

struct Answer {
    status: u16,
    body: String,
    message_id: Option<String>,
}

async fn post(url: &Url, headers: &[(String, String)], body: &str) -> std::result::Result<Answer, Failure> {
    let values = Headers::new();
    for (name, value) in headers {
        values.set(name, value).map_err(|_| Failure::Transient("Could not build the provider request.".into()))?;
    }
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_headers(values)
        .with_redirect(RequestRedirect::Manual)
        .with_body(Some(body.to_owned().into()));
    let request = Request::new_with_init(url.as_str(), &init)
        .map_err(|error| Failure::Transient(format!("Could not build the provider request: {error}")))?;
    let signal: AbortSignal = web_sys::AbortSignal::timeout_with_u32(TIMEOUT_MS).into();
    let mut response = Fetch::Request(request)
        .send_with_signal(&signal)
        .await
        .map_err(|_| Failure::Transient(format!("The provider did not answer within {}s.", TIMEOUT_MS / 1000)))?;
    let status = response.status_code();
    // Sendgrid reports its identifier in a header instead of the body.
    let message_id = response
        .headers()
        .get("x-message-id")
        .ok()
        .flatten()
        .filter(|value| !value.is_empty())
        .map(|value| truncate(&value));
    let mut bytes = Vec::new();
    let mut stream = response.stream().map_err(|error| Failure::Transient(error.to_string()))?;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| Failure::Transient(error.to_string()))?;
        if chunk.len() > MAX_RESPONSE_BYTES - bytes.len() {
            return Err(Failure::Transient("The provider answer is too large.".into()));
        }
        bytes.extend(chunk);
    }
    Ok(Answer { status, body: String::from_utf8_lossy(&bytes).into_owned(), message_id })
}

fn receipt(body: &str, pointers: &[&str]) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    pointers
        .iter()
        .find_map(|pointer| value.pointer(pointer).and_then(Value::as_str).filter(|id| !id.is_empty()))
        .map(truncate)
}

fn classify(provider: &str, answer: &Answer) -> Failure {
    let message =
        provider_error(&answer.body).unwrap_or_else(|| format!("{provider} returned HTTP {}.", answer.status));
    // The reference worker retries only a narrow set of provider phrasings, because the
    // agnostic adapter exposes no structured retry hint. A 4xx that names throttling, a
    // rate limit, a quota, an unavailable service or a timeout is therefore retryable even
    // when the provider used a 4xx status for it.
    if (400..500).contains(&answer.status)
        && !matches!(answer.status, 408 | 429)
        && !retryable(&message)
    {
        Failure::Permanent(message)
    } else {
        Failure::Transient(message)
    }
}

fn retryable(error: &str) -> bool {
    let error = error.to_lowercase();
    [
        "throttl",
        "rate exceeded",
        "rate limit",
        "too many requests",
        "429",
        "quota",
        "service unavailable",
        "503",
        "timed out",
        "timeout",
        "temporarily",
    ]
    .iter()
    .any(|pattern| error.contains(pattern))
}

fn provider_error(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    for pointer in ["/message", "/error", "/error/message", "/errors/0/message", "/errors/0"] {
        if let Some(message) = value.pointer(pointer).and_then(Value::as_str).filter(|value| !value.is_empty()) {
            return Some(truncate(message));
        }
    }
    None
}

fn truncate(value: &str) -> String {
    value.chars().take(MAX_RECEIPT_CHARS).collect()
}

fn json_headers() -> Vec<(String, String)> {
    vec![("Content-Type".into(), "application/json".into())]
}

fn required<'a>(values: &'a Map<String, Value>, key: &str, label: &str) -> std::result::Result<&'a str, Failure> {
    text(values, key).ok_or_else(|| Failure::Permanent(format!("The provider is missing its {label}.")))
}

fn text<'a>(values: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    values.get(key).and_then(Value::as_str).filter(|value| !value.is_empty() && *value != "0")
}

fn boolean(values: &Map<String, Value>, key: &str) -> bool {
    matches!(values.get(key), Some(Value::Bool(true)))
}

fn address(values: &Map<String, Value>, email: &str, name: &str) -> Option<String> {
    let email = text(values, email)?;
    Some(match text(values, name) {
        Some(name) => format!("{name} <{email}>"),
        None => email.to_owned(),
    })
}

fn sender(values: &Map<String, Value>, label: &str) -> std::result::Result<String, Failure> {
    address(values, "fromEmail", "fromName")
        .ok_or_else(|| Failure::Permanent(format!("The provider is missing its {label}.")))
}

fn endpoint(env: &Env, default: Result<Url>) -> std::result::Result<Url, Failure> {
    let default = default.map_err(|error| Failure::Permanent(error.to_string()))?;
    let Some(value) = origin::variable(env, "APP_MESSAGING_DELIVERY_FIXTURE_ORIGIN") else {
        return Ok(default);
    };
    let fixture =
        Url::parse(&value).map_err(|_| Failure::Permanent("The delivery fixture origin is not a valid URL.".into()))?;
    if !development(env)
        || fixture.scheme() != "http"
        || !loopback(&fixture)
        || fixture.port().is_none()
        || !fixture.username().is_empty()
        || fixture.password().is_some()
        || fixture.path() != "/"
        || fixture.query().is_some()
        || fixture.fragment().is_some()
    {
        return Err(Failure::Permanent(
            "The delivery fixture origin must be a development loopback HTTP origin.".into(),
        ));
    }
    let mut local = fixture;
    local.set_path(&format!("/{}{}", default.host_str().unwrap_or_default(), default.path()));
    local.set_query(default.query());
    Ok(local)
}

fn loopback(url: &Url) -> bool {
    match url.host_str() {
        Some("localhost" | "127.0.0.1" | "[::1]") => true,
        Some(host) => host.parse::<IpAddr>().is_ok_and(|address| address.is_loopback()),
        None => false,
    }
}

fn development(env: &Env) -> bool {
    origin::variable(env, "_APP_ENV").as_deref() == Some("development")
}