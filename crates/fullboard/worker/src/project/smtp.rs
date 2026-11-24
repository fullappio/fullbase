use serde_json::{Map, Value, json};
use worker::{
    Date, Env, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{COLUMNS, Grant, Project, model::Format};
use crate::{
    account::{input_named_fields, invalid_parameter, iso},
    http,
};

#[derive(Clone, Copy)]
pub(super) enum Route {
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
            return grant.denied(db).await;
        };
        let mut metadata: Value = serde_json::from_str(&project.project_metadata)?;
        let mut smtp = metadata["smtp"].as_object().cloned().unwrap_or_default();
        let server_changed = ["host", "port", "secure"].iter().any(|field| {
            changes.get(*field).is_some_and(|value| smtp.get(*field).map(Value::to_string) != Some(value.to_string()))
        });
        if server_changed
            && !changes.contains_key("password")
            && smtp.get("password").and_then(Value::as_str).is_some_and(|password| !password.is_empty())
        {
            return http::error(
                400,
                "general_argument_invalid",
                "Param \"password\" is required when changing host, port or secure.",
            );
        }
        for (field, value) in &changes {
            smtp.insert((*field).to_owned(), value.clone());
        }
        let reply_to_email =
            smtp.get("replyToEmail").cloned().or_else(|| smtp.get("replyTo").cloned()).unwrap_or_else(|| json!(""));
        smtp.insert("replyToEmail".to_owned(), reply_to_email);
        if smtp.get("enabled").and_then(Value::as_bool) == Some(true) {
            for field in ["host", "port", "senderEmail"] {
                if smtp.get(field).is_none_or(|value| match value {
                    Value::String(text) => text.is_empty(),
                    Value::Number(number) => number.as_i64().unwrap_or(0) == 0,
                    _ => true,
                }) {
                    return http::error(
                        400,
                        "general_argument_invalid",
                        &format!("Param \"{field}\" is not optional."),
                    );
                }
            }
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
        if !(1..=65535).contains(&port) {
            return Err("Param \"port\" must be between 1 and 65535".to_owned());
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
        return grant.denied(db).await;
    };
    let metadata: Value = serde_json::from_str(&project.project_metadata)?;
    let smtp = &metadata["smtp"];
    let inline_host = input.get("host").and_then(Value::as_str).unwrap_or_default();
    let (host, port, sender_email) = if !inline_host.is_empty() {
        (
            inline_host.to_owned(),
            input
                .get("port")
                .and_then(|value| value.as_i64().or_else(|| value.as_str().and_then(|value| value.parse().ok())))
                .unwrap_or(0),
            input.get("senderEmail").and_then(Value::as_str).unwrap_or_default().to_owned(),
        )
    } else {
        if smtp["enabled"].as_bool() != Some(true) {
            return http::error(
                400,
                "general_argument_invalid",
                "SMTP must be enabled on the project to send a test email.",
            );
        }
        (
            smtp["host"].as_str().unwrap_or_default().to_owned(),
            smtp["port"].as_i64().or_else(|| smtp["port"].as_str().and_then(|value| value.parse().ok())).unwrap_or(0),
            smtp["senderEmail"].as_str().unwrap_or_default().to_owned(),
        )
    };
    if sender_email.is_empty() {
        return http::error(
            400,
            "general_argument_invalid",
            "SMTP sender email must be configured on the project to send a test email.",
        );
    }
    if host.is_empty() || !valid_host(&host) {
        return http::error(
            400,
            "general_argument_invalid",
            "SMTP host must be configured on the project to send a test email.",
        );
    }
    if port <= 0 {
        return http::error(
            400,
            "general_argument_invalid",
            "SMTP port must be configured on the project to send a test email.",
        );
    }
    // The Worker runtime has no raw TCP socket or SMTP client, so a test that
    // cannot reach the configured server must not report success. The default
    // `AUTH_EMAIL` binding is a platform transport, not the project's SMTP server,
    // so it would be a different send and is not used here.
    let _ = (env, recipients);
    worker::console_warn!(
        "project SMTP test for {} cannot dial {}:{}; the Worker runtime has no SMTP transport",
        grant.project,
        host,
        port
    );
    http::error(
        501,
        "general_service_unsupported",
        "Sending a test email through the project's SMTP server requires an SMTP transport, which this Worker runtime does not provide.",
    )
}

fn valid_host(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 253
        && !value.starts_with('-')
        && !value.ends_with('-')
        && value
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | ':' | '[' | ']'))
        && !value.contains("..")
}

fn valid_email(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 320
        && !value.chars().any(char::is_whitespace)
        && value.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty() && domain.contains('.') && !domain.starts_with('.') && !domain.ends_with('.')
        })
}

const GRANTED: &str = super::GRANTED;
