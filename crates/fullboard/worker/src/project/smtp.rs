use std::net::IpAddr;

use serde_json::{Map, Value, json};
use worker::{
    Date, Env, Request, Response, Result,
    d1::{D1Database, D1Type},
    js_sys::{Function, JSON, Promise, Reflect},
    wasm_bindgen::{JsCast, JsValue},
    wasm_bindgen_futures::JsFuture,
};

use super::{COLUMNS, Grant, Project, model::Format};
use crate::{
    account::{input_named_fields, invalid_parameter, iso},
    auth_secrets, http,
};

/// The project password is sealed under the project and the server it belongs
/// to, so a sealed value cannot be replayed against a different server.
const PURPOSE: &str = "project-smtp-password";

#[derive(Clone, Copy)]
pub(crate) enum Route {
    Update,
    Test,
}

impl Route {
    pub(super) fn lookup(method: &worker::Method, action: &str) -> Option<Self> {
        match (method, action) {
            (worker::Method::Patch, "smtp") => Some(Self::Update),
            (worker::Method::Post, "smtp/tests") => Some(Self::Test),
            _ => None,
        }
    }

    pub(super) async fn respond(
        self,
        request: &mut Request,
        env: &Env,
        db: &D1Database,
        grant: &Grant<'_>,
        format: Format,
    ) -> Result<Response> {
        match self {
            Self::Update => update(request, env, db, grant, format).await,
            Self::Test => test(request, env, db, grant).await,
        }
    }
}

async fn update(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    grant: &Grant<'_>,
    format: Format,
) -> Result<Response> {
    let input = match input_named_fields(
        request,
        &[
            "host",
            "port",
            "username",
            "password",
            "senderEmail",
            "senderName",
            "replyToEmail",
            "replyToName",
            "secure",
            "enabled",
        ],
        16_384,
    )
    .await?
    {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    let changes = match validate(&input) {
        Ok(changes) => changes,
        Err(message) => return http::error(400, "general_argument_invalid", &message),
    };
    for _ in 0..4 {
        let Some(project) = grant.read(db).await? else {
            return grant.scope_denied(db).await;
        };
        let mut metadata: Value = serde_json::from_str(&project.project_metadata)?;
        let mut smtp = metadata["smtp"].as_object().cloned().unwrap_or_default();
        let server_changed = ["host", "port", "secure"]
            .iter()
            .any(|field| changes.get(*field).is_some_and(|value| !same(field, smtp.get(*field), value)));
        let stored_password = smtp.get("password").and_then(Value::as_str).unwrap_or_default().to_owned();
        if server_changed && !changes.contains_key("password") && !stored_password.is_empty() {
            return http::error(
                400,
                "general_argument_invalid",
                "Param \"password\" is required when changing host, port or secure.",
            );
        }
        for (field, value) in &changes {
            if field != "password" {
                smtp.insert((*field).to_owned(), value.clone());
            }
        }
        // The password is write-only: it is sealed for the server it was set
        // for and never returned by the project model. A legacy plaintext
        // value written before sealing is upgraded on the next write.
        match changes.get("password").and_then(Value::as_str) {
            Some("") => {
                smtp.insert("password".to_owned(), json!(""));
            }
            Some(password) => {
                let sealed = auth_secrets::seal(env, grant.project, "", PURPOSE, &server(&smtp), password)?;
                smtp.insert("password".to_owned(), json!(sealed));
            }
            None => {
                if !stored_password.is_empty() && !is_sealed(&stored_password) {
                    let sealed = auth_secrets::seal(env, grant.project, "", PURPOSE, &server(&smtp), &stored_password)?;
                    smtp.insert("password".to_owned(), json!(sealed));
                }
            }
        }
        let reply_to_email =
            smtp.get("replyToEmail").cloned().or_else(|| smtp.get("replyTo").cloned()).unwrap_or_else(|| json!(""));
        smtp.insert("replyToEmail".to_owned(), reply_to_email);
        // The reference dials the server here and auto-enables when it accepts
        // the configuration. This runtime has no SMTP transport and cannot
        // verify a custom server, so `enabled` is only changed explicitly.
        if let Err(message) = configured(&smtp) {
            return http::error(400, "general_argument_invalid", &message);
        }
        if metadata["smtp"].is_null() {
            metadata["smtp"] = json!({});
        }
        metadata["smtp"] = Value::Object(smtp);
        let stamp = iso(Date::now().as_millis() as i64)?;
        metadata["$updatedAt"] = json!(stamp);
        let encoded = metadata.to_string();
        let names = grant.scopes()?;
        let update = db
            .prepare(format!(
                "UPDATE platform_projects SET project_metadata=?5
                 WHERE id=?1 AND {GRANTED} AND project_metadata=?4 RETURNING {COLUMNS}"
            ))
            .bind_refs(
                [grant.project, grant.proof, &names, &project.project_metadata, &encoded].map(D1Type::Text).iter(),
            )?;
        let resource = format!("project.smtp/{}", grant.project);
        let payload = json!({"$id": grant.project}).to_string();
        let outbox = db
            .prepare(
                "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
                 SELECT ?1,?2,'project.smtp.update','project.smtp.update',?3,?4,?5 WHERE changes()=1",
            )
            .bind_refs([grant.project, grant.actor, &resource, &payload, &stamp].map(D1Type::Text).iter())?;
        let results = db.batch(vec![update, outbox]).await?;
        if let Some(project) = results[0].results::<Project>()?.into_iter().next() {
            let auth = serde_json::from_str(&project.auth_policy)?;
            return project.response(env, db, grant, &auth, format).await;
        }
    }
    http::error(409, "general_conflict", "The project settings changed concurrently. Retry the request.")
}

fn validate(input: &Map<String, Value>) -> std::result::Result<Map<String, Value>, String> {
    let mut changes = Map::new();
    for (field, max) in
        [("username", 256usize), ("password", 256), ("senderName", 256), ("replyToName", 256), ("host", 253)]
    {
        let Some(value) = input.get(field) else { continue };
        if value.is_null() {
            continue;
        }
        let Some(text) = value.as_str() else {
            return Err(format!("Param \"{field}\" must be a string"));
        };
        if text.chars().count() > max {
            return Err(format!("Param \"{field}\" must be at most {max} characters"));
        }
        // Values that reach a mail header or an SMTP command must not be able
        // to inject a second line. Passwords are base64 encoded by SMTP auth
        // and keep their bytes.
        if field != "password" && text.chars().any(|character| character.is_control()) {
            return Err(format!("Param \"{field}\" must not contain control characters"));
        }
        if field == "host" && !text.is_empty() && !valid_host(text) {
            return Err("Param \"host\" must be a valid hostname".to_owned());
        }
        changes.insert(field.to_owned(), json!(text));
    }
    for field in ["senderEmail", "replyToEmail"] {
        let Some(value) = input.get(field) else { continue };
        if value.is_null() {
            continue;
        }
        let Some(text) = value.as_str() else {
            return Err(format!("Param \"{field}\" must be a valid email address"));
        };
        if !text.is_empty() && !valid_email(text) {
            return Err(format!("Param \"{field}\" must be a valid email address"));
        }
        changes.insert(field.to_owned(), json!(text));
    }
    if let Some(value) = input.get("port").filter(|value| !value.is_null()) {
        let Some(port) = value.as_i64().or_else(|| value.as_str().and_then(|value| value.parse().ok())) else {
            return Err("Param \"port\" must be a valid integer".to_owned());
        };
        // Zero means "no port configured"; a custom server needs a real one.
        if !(0..=65535).contains(&port) {
            return Err("Param \"port\" must be between 0 and 65535".to_owned());
        }
        changes.insert("port".to_owned(), json!(port));
    }
    if let Some(value) = input.get("secure").filter(|value| !value.is_null()) {
        let Some(secure) = value.as_str() else {
            return Err("Param \"secure\" must be a string".to_owned());
        };
        if !matches!(secure, "" | "tls" | "ssl") {
            return Err("Param \"secure\" must be one of (tls, ssl)".to_owned());
        }
        changes.insert("secure".to_owned(), json!(secure));
    }
    if let Some(value) = input.get("enabled").filter(|value| !value.is_null()) {
        let Some(enabled) = value.as_bool() else {
            return Err("Param \"enabled\" must be a boolean".to_owned());
        };
        changes.insert("enabled".to_owned(), json!(enabled));
    }
    Ok(changes)
}

/// Checks a merged configuration. The reference requires a host and port to
/// enable SMTP because its transport dials that server. The platform email
/// binding is a relay, so a project may enable SMTP with only a sender
/// identity; a configured host selects a custom server the binding cannot
/// reach, which delivery reports instead of silently ignoring.
fn configured(smtp: &Map<String, Value>) -> std::result::Result<(), String> {
    if smtp.get("enabled").and_then(Value::as_bool) != Some(true) {
        return Ok(());
    }
    let host = smtp.get("host").and_then(Value::as_str).unwrap_or_default();
    let port = port(smtp.get("port")).unwrap_or(0);
    let sender = smtp.get("senderEmail").and_then(Value::as_str).unwrap_or_default();
    let username = smtp.get("username").and_then(Value::as_str).unwrap_or_default();
    let password = smtp.get("password").and_then(Value::as_str).unwrap_or_default();
    let secure = smtp.get("secure").and_then(Value::as_str).unwrap_or_default();
    if sender.is_empty() {
        return Err("Param \"senderEmail\" is not optional.".to_owned());
    }
    if host.is_empty() {
        if port != 0 {
            return Err("Param \"host\" is not optional.".to_owned());
        }
        if !username.is_empty() || !password.is_empty() || !secure.is_empty() {
            return Err("Param \"host\" is not optional.".to_owned());
        }
        return Ok(());
    }
    if !valid_host(host) {
        return Err("Param \"host\" must be a valid hostname".to_owned());
    }
    if port == 0 {
        return Err("Param \"port\" is not optional.".to_owned());
    }
    if !matches!(secure, "" | "tls" | "ssl") {
        return Err("Param \"secure\" must be one of (tls, ssl)".to_owned());
    }
    Ok(())
}

async fn test(request: &mut Request, env: &Env, db: &D1Database, grant: &Grant<'_>) -> Result<Response> {
    let input = match input_named_fields(
        request,
        &["emails", "senderName", "senderEmail", "replyTo", "host", "port", "username", "password", "secure"],
        16_384,
    )
    .await?
    {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    let emails = match input.get("emails") {
        Some(Value::Array(emails)) if !emails.is_empty() && emails.len() <= 10 => emails,
        _ => {
            return invalid_parameter("emails", "Value must be an array of at most 10 email addresses");
        }
    };
    let mut recipients = Vec::new();
    for email in emails {
        let Some(email) = email.as_str().filter(|email| valid_email(email)) else {
            return invalid_parameter("emails", "Value must be an array of valid email addresses");
        };
        recipients.push(email.to_owned());
    }
    let Some(project) = grant.read(db).await? else {
        return grant.scope_denied(db).await;
    };
    let metadata: Value = serde_json::from_str(&project.project_metadata)?;
    let smtp = &metadata["smtp"];
    let inline_host = input.get("host").and_then(Value::as_str).unwrap_or_default().trim();
    let settings = if inline_host.is_empty() {
        if smtp["enabled"].as_bool() != Some(true) {
            return http::error(
                400,
                "general_argument_invalid",
                "SMTP must be enabled on the project to send a test email.",
            );
        }
        let sender = smtp["senderEmail"].as_str().unwrap_or_default();
        if sender.is_empty() {
            return http::error(
                400,
                "general_argument_invalid",
                "SMTP sender email must be configured on the project to send a test email.",
            );
        }
        for field in ["host", "username", "password", "secure"] {
            if !smtp[field].is_null() && !smtp[field].is_string() {
                return http::error(400, "general_argument_invalid", &format!("Param \"{field}\" must be a string"));
            }
        }
        let host = smtp["host"].as_str().unwrap_or_default();
        let port = port(smtp.get("port")).unwrap_or(0);
        if !host.is_empty() && !valid_host(host) {
            return http::error(400, "general_argument_invalid", "Param \"host\" must be a valid hostname");
        }
        if !matches!(smtp["secure"].as_str().unwrap_or_default(), "" | "tls" | "ssl") {
            return http::error(400, "general_argument_invalid", "Param \"secure\" must be one of (tls, ssl)");
        }
        if !host.is_empty() && port == 0 {
            return http::error(
                400,
                "general_argument_invalid",
                "SMTP port must be configured on the project to send a test email.",
            );
        }
        if host.is_empty() && port != 0 {
            return http::error(
                400,
                "general_argument_invalid",
                "SMTP host must be configured on the project to send a test email.",
            );
        }
        if !host.is_empty() {
            // A custom server cannot be dialled, but a stored password that
            // cannot be opened is a configuration error and is reported before
            // the transport refusal.
            if password(env, grant.project, smtp).is_err() {
                return http::error(
                    500,
                    "general_server_error",
                    "The stored SMTP password could not be read. Set it again.",
                );
            }
        }
        let Some(settings) = Settings::read(env, &project.project_metadata)? else {
            return http::error(
                400,
                "general_argument_invalid",
                "SMTP sender email must be configured on the project to send a test email.",
            );
        };
        settings
    } else {
        match inline_settings(&input) {
            Ok(settings) => settings,
            Err(message) => return http::error(400, "general_argument_invalid", &message),
        }
    };
    if let Some(refusal) = settings.refusal() {
        worker::console_warn!("project SMTP test for {} cannot use the configured server: {refusal}", grant.project);
        return http::error(
            501,
            "general_service_unsupported",
            &format!(
                "Sending a test email through the project's SMTP server requires an SMTP transport, which this Worker runtime does not provide. {refusal}"
            ),
        );
    }
    for recipient in &recipients {
        match deliver(env, recipient, &settings).await? {
            Ok(()) => (),
            Err(refusal) => return http::error(refusal.status, refusal.kind, &refusal.message),
        }
    }
    Ok(Response::empty()?.with_status(204))
}

/// The project settings that can reach the platform email binding. Delivery is
/// only possible for the sender identity: a custom SMTP server requires a raw
/// TCP client this runtime does not have, so `refusal` names it instead of
/// falling back to the platform sender.
pub(crate) struct Settings {
    pub(crate) from_email: String,
    pub(crate) from_name: String,
    pub(crate) reply_to_email: String,
    pub(crate) reply_to_name: String,
    transport: Transport,
}

enum Transport {
    Platform,
    Custom { host: String, port: u16 },
}

impl Settings {
    /// Reads the effective identity for a project. Returns `None` when neither
    /// the project nor the platform configures a sender.
    pub(crate) fn read(env: &Env, project_metadata: &str) -> Result<Option<Self>> {
        let metadata: Value = serde_json::from_str(project_metadata)?;
        let smtp = &metadata["smtp"];
        let enabled = smtp["enabled"].as_bool() == Some(true);
        let sender = smtp["senderEmail"].as_str().unwrap_or_default();
        if !enabled || sender.is_empty() {
            let Some(platform) =
                env.var("AUTH_EMAIL_FROM").ok().map(|value| value.to_string()).filter(|value| !value.is_empty())
            else {
                return Ok(None);
            };
            return Ok(Some(Self {
                from_email: platform,
                from_name: String::new(),
                reply_to_email: String::new(),
                reply_to_name: String::new(),
                transport: Transport::Platform,
            }));
        }
        let host = smtp["host"].as_str().unwrap_or_default();
        let reply_to_email = smtp["replyToEmail"]
            .as_str()
            .filter(|value| !value.is_empty())
            .or_else(|| smtp["replyTo"].as_str().filter(|value| !value.is_empty()))
            .unwrap_or(sender);
        let sender_name = smtp["senderName"].as_str().unwrap_or_default();
        let reply_to_name = smtp["replyToName"].as_str().filter(|value| !value.is_empty()).unwrap_or(sender_name);
        Ok(Some(Self {
            from_email: sender.to_owned(),
            from_name: sender_name.to_owned(),
            reply_to_email: reply_to_email.to_owned(),
            reply_to_name: reply_to_name.to_owned(),
            transport: if host.is_empty() {
                Transport::Platform
            } else {
                Transport::Custom {
                    host: host.to_owned(),
                    port: port(smtp.get("port")).and_then(|port| u16::try_from(port).ok()).unwrap_or(0),
                }
            },
        }))
    }

    pub(crate) fn refusal(&self) -> Option<String> {
        match &self.transport {
            Transport::Platform => None,
            Transport::Custom { host, port } => Some(format!(
                "The project's SMTP server {host}:{port} cannot be used: the Worker runtime has no SMTP transport and the platform email binding cannot send through a custom SMTP server."
            )),
        }
    }
}

/// Opens a stored project password for a future transport. Sealed values are
/// bound to the project and server; a plaintext legacy value is returned as
/// stored until the next write seals it.
pub(crate) fn password(env: &Env, project: &str, smtp: &Value) -> Result<Option<String>> {
    let Some(stored) = smtp["password"].as_str().filter(|value| !value.is_empty()) else { return Ok(None) };
    if !is_sealed(stored) {
        return Ok(Some(stored.to_owned()));
    }
    let smtp = smtp.as_object().cloned().unwrap_or_default();
    auth_secrets::open(env, project, "", PURPOSE, &server(&smtp), stored).map(Some)
}

struct Refusal {
    status: u16,
    kind: &'static str,
    message: String,
}

async fn deliver(env: &Env, to: &str, settings: &Settings) -> Result<std::result::Result<(), Refusal>> {
    let Some(binding) = Reflect::get(env, &JsValue::from_str("AUTH_EMAIL")).ok() else {
        return Ok(Err(Refusal {
            status: 503,
            kind: "general_smtp_disabled",
            message: "The platform email transport is not configured (binding `AUTH_EMAIL`).".to_owned(),
        }));
    };
    let Some(send) =
        Reflect::get(&binding, &JsValue::from_str("send")).ok().and_then(|value| value.dyn_into::<Function>().ok())
    else {
        return Ok(Err(Refusal {
            status: 503,
            kind: "general_smtp_disabled",
            message: "The platform email transport cannot send (binding `AUTH_EMAIL` has no send function).".to_owned(),
        }));
    };
    let mut message = json!({
        "to": to,
        "from": address(&settings.from_email, &settings.from_name),
        "subject": "Custom SMTP email sample",
        "text": format!(
            "This is a test email sent from {from}.\n\nFrom: {from}\nReply-To: {reply}\n",
            from = display(&settings.from_name, &settings.from_email),
            reply = display(&settings.reply_to_name, &settings.reply_to_email),
        ),
    });
    if !settings.reply_to_email.is_empty() {
        message["replyTo"] = address(&settings.reply_to_email, &settings.reply_to_name);
    }
    let message = match JSON::parse(&message.to_string()) {
        Ok(message) => message,
        Err(_) => {
            return Ok(Err(Refusal {
                status: 500,
                kind: "general_server_error",
                message: "The test email could not be encoded.".to_owned(),
            }));
        }
    };
    let response = match send.call1(&binding, &message) {
        Ok(promise) => JsFuture::from(Promise::resolve(&promise)).await,
        Err(error) => Err(error),
    };
    Ok(match response {
        Ok(receipt) => {
            let id = Reflect::get(&receipt, &JsValue::from_str("messageId")).ok().and_then(|id| id.as_string());
            if id.is_some_and(|id| !id.is_empty()) {
                Ok(())
            } else {
                Err(Refusal {
                    status: 503,
                    kind: "general_smtp_disabled",
                    message: "The platform email transport did not confirm the test email.".to_owned(),
                })
            }
        }
        Err(error) => Err(binding_refusal(&error)),
    })
}

fn binding_refusal(error: &JsValue) -> Refusal {
    let code = Reflect::get(error, &JsValue::from_str("code")).ok().and_then(|code| code.as_string());
    let detail: String = Reflect::get(error, &JsValue::from_str("message"))
        .ok()
        .and_then(|message| message.as_string())
        .unwrap_or_else(|| "the platform email transport refused the message".to_owned())
        .chars()
        .take(300)
        .collect();
    match code.as_deref() {
        Some(
            "E_SENDER_NOT_VERIFIED"
            | "E_SENDER_DOMAIN_NOT_AVAILABLE"
            | "E_SENDER_DOMAIN_NOT_CONFIGURED"
            | "E_VALIDATION_ERROR"
            | "E_FIELD_MISSING"
            | "E_CONTENT_TOO_LARGE"
            | "E_HEADER_NOT_ALLOWED"
            | "E_HEADER_USE_API_FIELD"
            | "E_HEADER_VALUE_INVALID"
            | "E_HEADER_VALUE_TOO_LONG"
            | "E_HEADER_NAME_INVALID"
            | "E_HEADERS_TOO_LARGE"
            | "E_HEADERS_TOO_MANY"
            | "E_TOO_MANY_ATTACHMENTS",
        ) => Refusal {
            status: 400,
            kind: "project_smtp_config_invalid",
            message: format!("The platform email transport rejected the sender configuration: {detail}"),
        },
        Some(
            "E_RECIPIENT_NOT_ALLOWED"
            | "E_RECIPIENT_PLAN_RESTRICTED"
            | "E_RECIPIENT_SUPPRESSED"
            | "E_TOO_MANY_RECIPIENTS",
        ) => Refusal {
            status: 400,
            kind: "general_argument_invalid",
            message: format!("The platform email transport rejected a test recipient: {detail}"),
        },
        _ => Refusal {
            status: 503,
            kind: "general_smtp_disabled",
            message: format!("The platform email transport could not send the test email: {detail}"),
        },
    }
}

fn inline_settings(input: &Map<String, Value>) -> std::result::Result<Settings, String> {
    let host = input.get("host").and_then(Value::as_str).unwrap_or_default().trim();
    if !valid_host(host) {
        return Err("Param \"host\" must be a valid hostname".to_owned());
    }
    let port = port(input.get("port")).unwrap_or(0);
    if !(1..=65535).contains(&port) {
        return Err("SMTP port must be configured on the project to send a test email.".to_owned());
    }
    let sender_email = input.get("senderEmail").and_then(Value::as_str).unwrap_or_default();
    if !valid_email(sender_email) {
        return Err("Param \"senderEmail\" must be a valid email address".to_owned());
    }
    if input.get("replyTo").and_then(Value::as_str).is_some_and(|reply| !reply.is_empty() && !valid_email(reply)) {
        return Err("Param \"replyTo\" must be a valid email address".to_owned());
    }
    for (field, max) in [("senderName", 256usize), ("username", 256), ("password", 256)] {
        if let Some(text) = input.get(field).and_then(Value::as_str) {
            if text.chars().count() > max {
                return Err(format!("Param \"{field}\" must be at most {max} characters"));
            }
            if field != "password" && text.chars().any(|character| character.is_control()) {
                return Err(format!("Param \"{field}\" must not contain control characters"));
            }
        }
    }
    let secure = input.get("secure").and_then(Value::as_str).unwrap_or_default();
    if !matches!(secure, "" | "tls" | "ssl") {
        return Err("Param \"secure\" must be one of (tls, ssl)".to_owned());
    }
    let sender_name = input.get("senderName").and_then(Value::as_str).unwrap_or_default();
    let reply_to_email =
        input.get("replyTo").and_then(Value::as_str).filter(|value| !value.is_empty()).unwrap_or(sender_email);
    Ok(Settings {
        from_email: sender_email.to_owned(),
        from_name: sender_name.to_owned(),
        reply_to_email: reply_to_email.to_owned(),
        reply_to_name: String::new(),
        transport: Transport::Custom { host: host.to_owned(), port: port as u16 },
    })
}

fn address(email: &str, name: &str) -> Value {
    if name.is_empty() { json!(email) } else { json!({"email": email, "name": name}) }
}

fn display(name: &str, email: &str) -> String {
    if name.is_empty() { email.to_owned() } else { format!("{name} ({email})") }
}

fn same(field: &str, current: Option<&Value>, next: &Value) -> bool {
    match field {
        "port" => port(current) == port(Some(next)),
        _ => current.and_then(Value::as_str) == next.as_str(),
    }
}

fn port(value: Option<&Value>) -> Option<i64> {
    value.and_then(|value| value.as_i64().or_else(|| value.as_str().and_then(|value| value.parse().ok())))
}

fn server(smtp: &Map<String, Value>) -> String {
    format!(
        "{}:{}:{}",
        smtp.get("host").and_then(Value::as_str).unwrap_or_default().to_ascii_lowercase(),
        port(smtp.get("port")).unwrap_or(0),
        smtp.get("secure").and_then(Value::as_str).unwrap_or_default()
    )
}

fn is_sealed(value: &str) -> bool {
    let Ok(Value::Object(envelope)) = serde_json::from_str::<Value>(value) else { return false };
    envelope.get("version").and_then(Value::as_u64).is_some_and(|version| version > 0)
        && envelope.get("nonce").and_then(Value::as_str).is_some_and(|nonce| !nonce.is_empty())
        && envelope.get("data").and_then(Value::as_str).is_some_and(|data| !data.is_empty())
}

fn valid_host(value: &str) -> bool {
    if value.is_empty() || value.len() > 253 {
        return false;
    }
    if value.chars().any(|character| {
        character.is_whitespace() || character.is_control() || matches!(character, '@' | '/' | '?' | '#' | '\\')
    }) {
        return false;
    }
    let literal = value.strip_prefix('[').and_then(|value| value.strip_suffix(']')).unwrap_or(value);
    if let Ok(address) = literal.parse::<IpAddr>() {
        return public(address);
    }
    if value.contains("://") || value.contains('[') || value.contains(']') || value.contains(':') {
        return false;
    }
    let value = value.strip_suffix('.').unwrap_or(value);
    !value.is_empty()
        && value.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.chars().all(|character| character.is_ascii_alphanumeric() || character == '-')
        })
        && !value.eq_ignore_ascii_case("localhost")
        && !value.to_ascii_lowercase().ends_with(".localhost")
}

/// SMTP is never dialled from a Worker, so resolution cannot happen here. A
/// literal address is still refused when it names a private or reserved range,
/// matching the reference host validator.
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

fn valid_email(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 320
        && !value.chars().any(|character| character.is_whitespace() || character.is_control())
        && value.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty() && domain.contains('.') && !domain.starts_with('.') && !domain.ends_with('.')
        })
}

const GRANTED: &str = super::GRANTED;
