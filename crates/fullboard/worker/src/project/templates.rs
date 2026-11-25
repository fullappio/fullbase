use serde_json::{Map, Value, json};
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{GRANTED, Grant, authorize_named, model::Format, private_json};
use crate::{
    access::Scope,
    account::{input_named_fields, invalid_parameter, iso},
    compat,
    database_queries::pagination,
    http,
};

pub(super) const READ: &[&str] = &["templates.read"];
pub(super) const WRITE: &[&str] = &["templates.write"];

pub(super) const TEMPLATES: &[&str] = &[
    "verification",
    "magicSession",
    "recovery",
    "invitation",
    "mfaChallenge",
    "sessionAlert",
    "otpSession",
    "otpVerification",
    "otpRecovery",
];

#[derive(Clone, Copy)]
pub enum Route<'a> {
    List,
    Get { template: Option<&'a str>, locale: Option<&'a str> },
    Update { template: Option<&'a str>, locale: Option<&'a str> },
    Delete { template: Option<&'a str>, locale: Option<&'a str> },
}

impl<'a> Route<'a> {
    pub(super) fn lookup(method: &Method, action: &'a str) -> Option<Self> {
        let tail = action.strip_prefix("templates/email")?;
        if tail.is_empty() {
            return match method {
                Method::Get => Some(Self::List),
                Method::Patch | Method::Put => Some(Self::Update { template: None, locale: None }),
                Method::Delete => Some(Self::Delete { template: None, locale: None }),
                _ => None,
            };
        }
        let mut parts = tail.strip_prefix('/')?.split('/');
        let template = parts.next().filter(|part| !part.is_empty());
        let locale = parts.next().filter(|part| !part.is_empty());
        if parts.next().is_some() {
            return None;
        }
        match (method, template) {
            (Method::Get, Some(_)) => Some(Self::Get { template, locale }),
            (Method::Patch | Method::Put, _) => Some(Self::Update { template, locale }),
            (Method::Delete, _) => Some(Self::Delete { template, locale }),
            _ => None,
        }
    }

    pub(super) fn scope(self) -> Scope {
        match self {
            Self::List | Self::Get { .. } => Scope::ProjectRead,
            _ => Scope::ProjectWrite,
        }
    }

    pub(super) async fn respond(
        self,
        request: &mut Request,
        env: &Env,
        db: &D1Database,
        target: &str,
    ) -> Result<Response> {
        let names: &'static [&'static str] = match self {
            Self::List | Self::Get { .. } => READ,
            _ => WRITE,
        };
        let (proof, actor) = match authorize_named(request, env, db, target, names).await? {
            Ok(identity) => identity,
            Err(response) => return Ok(response),
        };
        let scope = self.scope();
        let grant = Grant {
            project: target,
            proof: &proof,
            actor: &actor,
            scope,
            has_jwt: false,
            names: Some(names),
            trusted: false,
        };
        let format = Format::read(request, env)?;
        match self {
            Self::List => list(request, db, &grant).await,
            Self::Get { template, locale } => get(request, env, db, &grant, template, locale, format).await,
            Self::Update { template, locale } => update(request, env, db, &grant, template, locale, format).await,
            Self::Delete { template, locale } => delete(request, env, db, &grant, template, locale).await,
        }
    }
}

/// A private (uncached) JSON response with the selected legacy response filters.
fn private_shaped(format: Format, model: &str, data: &Value) -> Result<Response> {
    let mut response = http::json_response_shaped(format.selection(), model, &compat::Context::default(), data)?;
    response.headers_mut().set("Cache-Control", "private, no-store")?;
    Ok(response)
}

fn error_response(status: u16, kind: &str, message: &str) -> Response {
    http::error(status, kind, message)
        .unwrap_or_else(|_| Response::error("An internal server error occurred.", 500).unwrap())
}

fn parse_template(raw: &str) -> std::result::Result<&str, Response> {
    if TEMPLATES.contains(&raw) {
        Ok(raw)
    } else {
        Err(error_response(
            400,
            "general_argument_invalid",
            &format!("Value must be one of ({})", TEMPLATES.join(", ")),
        ))
    }
}

fn locale_of(
    request: &Request,
    env: Option<&Env>,
    provided: Option<&str>,
) -> Result<std::result::Result<String, Response>> {
    if let Some(locale) = provided.filter(|locale| valid_locale(locale)) {
        return Ok(Ok(locale.to_owned()));
    }
    if provided.is_some() {
        return Ok(Err(http::error(400, "general_argument_invalid", "Value must be a valid locale")?));
    }
    let queried = request
        .url()?
        .query_pairs()
        .filter(|(name, _)| name == "locale")
        .last()
        .map(|(_, value)| value.into_owned());
    if let Some(locale) = queried {
        if !valid_locale(&locale) {
            return Ok(Err(http::error(400, "general_argument_invalid", "Value must be a valid locale")?));
        }
        return Ok(Ok(locale));
    }
    Ok(Ok(env
        .and_then(|env| env.var("_APP_LOCALE").ok())
        .map(|value| value.to_string())
        .filter(|locale| valid_locale(locale))
        .unwrap_or_else(|| "en".to_owned())))
}

fn valid_locale(locale: &str) -> bool {
    !locale.is_empty()
        && locale.len() <= 16
        && locale.chars().all(|character| character.is_ascii_alphanumeric() || character == '-')
}

fn key(template: &str, locale: &str) -> String {
    format!("email.{template}-{locale}")
}

async fn list(request: &Request, db: &D1Database, grant: &Grant<'_>) -> Result<Response> {
    let (offset, limit, include_total) = match pagination(request, 25) {
        Ok(page) => page,
        Err(_) => return http::error(400, "general_query_invalid", "Invalid query"),
    };
    let Some(project) = grant.read(db).await? else {
        return grant.denied(db).await;
    };
    let metadata: Value = serde_json::from_str(&project.project_metadata)?;
    let mut templates = Vec::new();
    if let Some(stored) = metadata["templates"].as_object() {
        for (name, template) in stored {
            let Some(suffix) = name.strip_prefix("email.") else { continue };
            let Some((template_id, locale)) = suffix.split_once('-') else { continue };
            templates.push(view(template_id, locale, template));
        }
    }
    let total = if include_total { templates.len() } else { 0 };
    let documents = templates.into_iter().skip(offset).take(limit).collect::<Vec<_>>();
    private_json(&json!({"total": total, "templates": documents}))
}

async fn get(
    request: &Request,
    env: &Env,
    db: &D1Database,
    grant: &Grant<'_>,
    template: Option<&str>,
    locale: Option<&str>,
    format: Format,
) -> Result<Response> {
    let template = match template {
        Some(template) => match parse_template(template) {
            Ok(template) => template,
            Err(response) => return Ok(response),
        },
        None => return invalid_parameter("templateId", "Value is not optional."),
    };
    let locale = match locale_of(request, Some(env), locale)? {
        Ok(locale) => locale,
        Err(response) => return Ok(response),
    };
    let Some(project) = grant.read(db).await? else {
        return grant.denied(db).await;
    };
    let metadata: Value = serde_json::from_str(&project.project_metadata)?;
    let stored = metadata["templates"][key(template, &locale)].clone();
    private_shaped(format, "emailTemplate", &view(template, &locale, &stored))
}

async fn update(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    grant: &Grant<'_>,
    route_template: Option<&str>,
    route_locale: Option<&str>,
    format: Format,
) -> Result<Response> {
    let input = match input_named_fields(
        request,
        &[
            "templateId",
            "locale",
            "subject",
            "message",
            "senderName",
            "senderEmail",
            "replyToEmail",
            "replyToName",
            "type",
            "replyTo",
        ],
        10 * 1024 * 1024 + 16_384,
    )
    .await?
    {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    let mut input = input;
    if let Err(error) = compat::shape_request(
        &http::format_plan(request, env)?,
        "project.updateEmailTemplate",
        &mut input,
        &compat::Context::default(),
    ) {
        return http::request_error(error);
    }
    let template = match route_template.or_else(|| input.get("templateId").and_then(Value::as_str)) {
        Some(template) => match parse_template(template) {
            Ok(template) => template,
            Err(response) => return Ok(response),
        },
        None => {
            return http::error(400, "general_argument_invalid", "Param \"templateId\" is not optional.");
        }
    };
    let locale = match route_locale.or_else(|| input.get("locale").and_then(Value::as_str)) {
        Some(locale) => match locale_of(request, Some(env), Some(locale))? {
            Ok(locale) => locale,
            Err(response) => return Ok(response),
        },
        None => match locale_of(request, Some(env), None)? {
            Ok(locale) => locale,
            Err(response) => return Ok(response),
        },
    };
    let changes = match changes(&input)? {
        Ok(changes) => changes,
        Err(response) => return Ok(response),
    };
    for _ in 0..4 {
        let Some(project) = grant.read(db).await? else {
            return grant.denied(db).await;
        };
        let mut metadata: Value = serde_json::from_str(&project.project_metadata)?;
        if metadata["smtp"]["enabled"].as_bool() != Some(true) {
            return http::error(
                400,
                "general_argument_invalid",
                "SMTP must be enabled on the project to configure custom email templates.",
            );
        }
        let name = key(template, &locale);
        let stored = metadata["templates"][&name].clone();
        let mut template_config = stored.as_object().cloned().unwrap_or_default();
        for (field, value) in &changes {
            template_config.insert((*field).to_owned(), value.clone());
        }
        if let Some(reply_to) = template_config.get("replyTo").and_then(Value::as_str).map(str::to_owned) {
            template_config.entry("replyToEmail").or_insert_with(|| json!(reply_to));
        }
        for required in ["subject", "message"] {
            if template_config.get(required).and_then(Value::as_str).is_none_or(str::is_empty) {
                return http::error(400, "general_argument_invalid", &format!("Param \"{required}\" is not optional."));
            }
        }
        if metadata["templates"].is_null() {
            metadata["templates"] = json!({});
        }
        metadata["templates"][&name] = Value::Object(template_config);
        let stamp = iso(Date::now().as_millis() as i64)?;
        metadata["$updatedAt"] = json!(stamp);
        let encoded = metadata.to_string();
        let names = grant.scopes()?;
        let update = db
            .prepare(format!(
                "UPDATE platform_projects SET project_metadata=?5
                 WHERE id=?1 AND {GRANTED} AND project_metadata=?4 RETURNING id"
            ))
            .bind_refs(
                [grant.project, grant.proof, &names, &project.project_metadata, &encoded].map(D1Type::Text).iter(),
            )?;
        let event = format!("templates.{template}.update");
        let resource = format!("project.template/{template}");
        let payload = view(template, &locale, &metadata["templates"][&name]).to_string();
        let outbox = db
            .prepare(
                "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
                 SELECT ?1,?2,?3,'project.template.update',?4,?5,?6 WHERE changes()=1",
            )
            .bind_refs([grant.project, grant.actor, &event, &resource, &payload, &stamp].map(D1Type::Text).iter())?;
        let results = db.batch(vec![update, outbox]).await?;
        if !results
            .first()
            .ok_or_else(|| worker::Error::RustError("missing template mutation result".into()))?
            .results::<Value>()?
            .is_empty()
        {
            return private_shaped(format, "emailTemplate", &view(template, &locale, &metadata["templates"][&name]));
        }
    }
    http::error(409, "general_conflict", "The project settings changed concurrently. Retry the request.")
}

async fn delete(
    request: &Request,
    env: &Env,
    db: &D1Database,
    grant: &Grant<'_>,
    template: Option<&str>,
    locale: Option<&str>,
) -> Result<Response> {
    let template: String = match template {
        Some(template) => match parse_template(template) {
            Ok(template) => template.to_owned(),
            Err(response) => return Ok(response),
        },
        None => match request
            .url()?
            .query_pairs()
            .filter(|(name, _)| name == "type")
            .last()
            .map(|(_, value)| value.into_owned())
        {
            Some(template) => match parse_template(&template) {
                Ok(template) => template.to_owned(),
                Err(response) => return Ok(response),
            },
            None => {
                return http::error(400, "general_argument_invalid", "Param \"type\" is not optional.");
            }
        },
    };
    let locale = match locale_of(request, Some(env), locale)? {
        Ok(locale) => locale,
        Err(response) => return Ok(response),
    };
    for _ in 0..4 {
        let Some(project) = grant.read(db).await? else {
            return grant.denied(db).await;
        };
        let mut metadata: Value = serde_json::from_str(&project.project_metadata)?;
        if let Some(templates) = metadata["templates"].as_object_mut() {
            templates.remove(&key(&template, &locale));
        }
        let encoded = metadata.to_string();
        let names = grant.scopes()?;
        let update = db
            .prepare(format!(
                "UPDATE platform_projects SET project_metadata=?5
                 WHERE id=?1 AND {GRANTED} AND project_metadata=?4 RETURNING id"
            ))
            .bind_refs(
                [grant.project, grant.proof, &names, &project.project_metadata, &encoded].map(D1Type::Text).iter(),
            )?;
        let results = db.batch(vec![update]).await?;
        if !results
            .first()
            .ok_or_else(|| worker::Error::RustError("missing template deletion result".into()))?
            .results::<Value>()?
            .is_empty()
        {
            return Ok(Response::empty()?.with_status(204));
        }
    }
    http::error(409, "general_conflict", "The project settings changed concurrently. Retry the request.")
}

fn changes(input: &Map<String, Value>) -> Result<std::result::Result<Vec<(&'static str, Value)>, Response>> {
    let mut changes = Vec::new();
    for (field, max) in
        [("subject", 255usize), ("message", 10 * 1024 * 1024), ("senderName", 255), ("replyToName", 255)]
    {
        let Some(value) = input.get(field) else { continue };
        if value.is_null() {
            continue;
        }
        let Some(text) = value.as_str() else {
            return Ok(Err(invalid_parameter(field, "Value must be a valid string")?));
        };
        if text.chars().count() > max {
            return Ok(Err(invalid_parameter(field, &format!("Value must be at most {max} characters"))?));
        }
        changes.push((field, json!(text)));
    }
    for field in ["senderEmail", "replyToEmail"] {
        let Some(value) = input.get(field) else { continue };
        if value.is_null() {
            continue;
        }
        let Some(text) = value.as_str() else {
            return Ok(Err(invalid_parameter(field, "Value must be a valid email address")?));
        };
        if !text.is_empty() && !valid_email(text) {
            return Ok(Err(invalid_parameter(field, "Value must be a valid email address")?));
        }
        changes.push((field, json!(text)));
    }
    Ok(Ok(changes))
}

fn valid_email(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 320
        && !value.chars().any(char::is_whitespace)
        && value.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty() && domain.contains('.') && !domain.starts_with('.') && !domain.ends_with('.')
        })
}

fn view(template: &str, locale: &str, stored: &Value) -> Value {
    json!({
        "templateId": template,
        "locale": locale,
        "subject": stored["subject"].as_str().unwrap_or_default(),
        "message": stored["message"].as_str().unwrap_or_default(),
        "senderName": stored["senderName"].as_str().unwrap_or_default(),
        "senderEmail": stored["senderEmail"].as_str().unwrap_or_default(),
        "replyToEmail": stored["replyToEmail"].as_str()
            .or_else(|| stored["replyTo"].as_str()).unwrap_or_default(),
        "replyToName": stored["replyToName"].as_str().unwrap_or_default(),
    })
}
