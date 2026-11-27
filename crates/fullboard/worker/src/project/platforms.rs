use std::collections::HashSet;

use icu_properties::{CodePointMapData, props::GeneralCategory};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Date, Method, Request, Response, Result,
    d1::{D1Database, D1PreparedStatement, D1Result, D1Type},
};

use super::{GRANTED, Grant, model::Format, private_json};
use crate::{
    access::Scope,
    account::{input_with_limit, invalid_parameter, iso},
    catalog_page::{self, Page},
    collections::decode_id,
    database_queries::Catalog,
    databases::valid_id,
    http, identifiers,
};

const DEPRECATED: &[(&str, &str)] = &[
    ("web", "web"),
    ("flutter-web", "web"),
    ("unity", "web"),
    ("flutter-macos", "apple"),
    ("flutter-ios", "apple"),
    ("react-native-ios", "apple"),
    ("apple-ios", "apple"),
    ("apple-macos", "apple"),
    ("apple-watchos", "apple"),
    ("apple-tvos", "apple"),
    ("flutter-android", "android"),
    ("android", "android"),
    ("react-native-android", "android"),
    ("flutter-linux", "linux"),
    ("flutter-windows", "windows"),
];

#[derive(Clone, Copy)]
pub enum Route<'a> {
    List,
    Get(&'a str),
    Delete(&'a str),
    Write(Kind, Option<&'a str>),
}

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Web,
    Android,
    Apple,
    Linux,
    Windows,
}

impl Kind {
    fn parse(segment: &str) -> Option<Self> {
        match segment {
            "web" => Some(Self::Web),
            "android" => Some(Self::Android),
            "apple" => Some(Self::Apple),
            "linux" => Some(Self::Linux),
            "windows" => Some(Self::Windows),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::Android => "android",
            Self::Apple => "apple",
            Self::Linux => "linux",
            Self::Windows => "windows",
        }
    }

    fn key_field(self) -> &'static str {
        match self {
            Self::Web => "key",
            Self::Android => "applicationId",
            Self::Apple => "bundleIdentifier",
            Self::Linux => "packageName",
            Self::Windows => "packageIdentifierName",
        }
    }
}

impl<'a> Route<'a> {
    pub(super) fn lookup(method: &Method, path: &'a str, legacy: bool) -> Option<Self> {
        let mut path = path.split('/');
        if path.next()? != "platforms" {
            return None;
        }
        match (method, path.next(), path.next()) {
            (Method::Get, None, None) => Some(Self::List),
            (Method::Post, None, None) if legacy => Some(Self::Write(Kind::Web, None)),
            (Method::Get, Some(id), None) if !id.is_empty() => Some(Self::Get(id)),
            (Method::Delete, Some(id), None) if !id.is_empty() => Some(Self::Delete(id)),
            (Method::Put, Some(id), None) if legacy && !id.is_empty() => Some(Self::Write(Kind::Web, Some(id))),
            (Method::Post, Some(kind), None) if !legacy => Some(Self::Write(Kind::parse(kind)?, None)),
            (Method::Put, Some(kind), Some(id)) if !legacy && !id.is_empty() && path.next().is_none() => {
                Some(Self::Write(Kind::parse(kind)?, Some(id)))
            }
            _ => None,
        }
    }

    pub(super) fn scope(self) -> Scope {
        match self {
            Self::Get(_) | Self::List => Scope::PlatformsRead,
            _ => Scope::PlatformsWrite,
        }
    }

    pub(super) async fn respond(
        self,
        request: &mut Request,
        db: &D1Database,
        grant: &Grant<'_>,
        format: Format,
    ) -> Result<Response> {
        if grant.read(db).await?.is_none() {
            return grant.denied(db).await;
        }
        match self {
            Self::List => {
                let args = grant.scopes()?;
                let source = format!("SELECT sequence,id AS cursor_key,document AS response,1 AS eligible FROM platform_client_registrations
                    WHERE project_id=?1 AND id IS NOT NULL AND {GRANTED}");
                match catalog_page::read(
                    request,
                    db,
                    Catalog::ProjectPlatforms,
                    &source,
                    &[grant.project, grant.proof, &args],
                    "Platform",
                )
                .await?
                {
                    Page::Rejected(response) => Ok(response),
                    Page::Rows { total, documents } => {
                        let platforms = documents
                            .into_iter()
                            .map(|doc| view(&Value::Object(doc), None, format))
                            .collect::<Vec<_>>();
                        private_json(&json!({"total":total,"platforms":platforms}))
                    }
                }
            }
            Self::Write(kind, raw) => {
                let id = match raw {
                    Some(raw) => match decode_id(raw) {
                        Some(id) => Some(id),
                        None => return invalid_id(),
                    },
                    None => None,
                };
                write(request, db, grant, kind, id.as_deref(), format).await
            }
            Self::Get(raw) | Self::Delete(raw) => {
                let Some(id) = decode_id(raw) else {
                    return invalid_id();
                };
                let scopes = grant.scopes()?;
                if matches!(self, Self::Delete(_)) {
                    return remove(db, grant, &scopes, &id).await;
                }
                let Some(row) = load(db, grant, &scopes, &id).await? else {
                    return absent(db, grant).await;
                };
                private_json(&view(&serde_json::from_str(&row.document)?, None, format))
            }
        }
    }
}

struct Changes<'a> {
    name: &'a str,
    kind: &'a str,
    key: Option<&'a str>,
    hostname: Option<&'a str>,
    fingerprints: Option<Vec<String>>,
}

impl<'a> Changes<'a> {
    fn read(body: &'a Map<String, Value>, kind: Kind, create: bool) -> std::result::Result<Self, Result<Response>> {
        let name = text_field(body, "name", 128, true)?.expect("required name");
        let mut changes = Self { name, kind: kind.name(), key: None, hostname: None, fingerprints: None };
        if kind == Kind::Web {
            changes.hostname = match body.get("hostname") {
                None | Some(Value::Null) => None,
                Some(Value::String(host)) if valid_hostname(host) => {
                    if !non_blank(host) {
                        return Err(http::error(
                            400,
                            "general_bad_request",
                            "Param \"hostname\" is invalid: Value must be a valid string and at least 1 chars and no longer than 253 chars and not be blank",
                        ));
                    }
                    Some(host.as_str())
                }
                _ => {
                    return Err(invalid_parameter(
                        "hostname",
                        "Value must be a valid hostname without path, port and protocol.",
                    ));
                }
            };
            changes.key = text_field(body, "key", 256, false)?.filter(|key| *key != "0");
            if create {
                if let Some(old) = text_field(body, "type", 256, false)?.filter(|kind| *kind != "0") {
                    changes.kind = DEPRECATED
                        .iter()
                        .find_map(|(label, kind)| (*label == old).then_some(*kind))
                        .ok_or_else(|| {
                            let labels = DEPRECATED.iter().map(|(label, _)| *label).collect::<Vec<_>>().join(", ");
                            http::error(
                                400,
                                "general_bad_request",
                                &format!("Param \"type\" is invalid: Value must be one of ({labels})"),
                            )
                        })?;
                } else if changes.hostname.is_none() && changes.key.is_none() {
                    return Err(missing("hostname"));
                }
            }
        } else {
            changes.key = text_field(body, kind.key_field(), 256, true)?;
            if kind == Kind::Android {
                changes.fingerprints = match body.get("fingerprints") {
                    None | Some(Value::Null) if create => Some(Vec::new()),
                    None | Some(Value::Null) => None,
                    Some(value) => Some(parse_fingerprints(value).ok_or_else(|| invalid_parameter(
                        "fingerprints",
                        "Value must a valid array no longer than 100 items and Value must be a SHA-256 certificate fingerprint of 32 colon-separated hex bytes, such as \"14:6D:E9:...:2B:6A\".",
                    ))?),
                };
            }
        }
        Ok(changes)
    }

    fn apply(&self, document: &mut Value, stamp: &str) {
        document["name"] = json!(self.name);
        document["$updatedAt"] = json!(stamp);
        if let Some(key) = self.key {
            document["key"] = json!(key);
        }
        if let Some(hostname) = self.hostname {
            document["hostname"] = json!(hostname);
        }
        if let Some(fingerprints) = &self.fingerprints {
            document["fingerprints"] = json!(fingerprints);
        }
    }
}

async fn write(
    request: &mut Request,
    db: &D1Database,
    grant: &Grant<'_>,
    kind: Kind,
    update: Option<&str>,
    format: Format,
) -> Result<Response> {
    let body: Map<String, Value> = match input_with_limit(request, 128 * 1024).await? {
        Ok(body) => body,
        Err(response) => return Ok(response),
    };
    let id = match update {
        Some(id) => id.to_owned(),
        None => match body.get("platformId") {
            None => return missing("platformId"),
            Some(id) if id.as_str() == Some("unique()") => identifiers::unique()?,
            Some(id) if id.as_str().is_some_and(valid_id) => id.as_str().unwrap_or_default().to_owned(),
            _ => return invalid_id(),
        },
    };
    let changes = match Changes::read(&body, kind, update.is_none()) {
        Ok(changes) => changes,
        Err(response) => return response,
    };
    let scopes = grant.scopes()?;
    for _ in 0..4 {
        let stamp = iso(Date::now().as_millis() as i64)?;
        let previous = if update.is_some() {
            let Some(row) = load(db, grant, &scopes, &id).await? else {
                return absent(db, grant).await;
            };
            Some(row.document)
        } else {
            None
        };
        let mut document = if let Some(previous) = &previous {
            let document: Value = serde_json::from_str(previous)?;
            let stored_type = text(&document["type"]);
            let compatible = if kind == Kind::Web {
                changes.hostname.is_none()
                    || (stored_type != "android" && DEPRECATED.iter().any(|(label, _)| *label == stored_type))
            } else {
                stored_type == kind.name()
            };
            if !compatible {
                return http::error(
                    400,
                    "platform_method_unsupported",
                    "The requested platform has invalid type. Please use corresponding update method for the platform type.",
                );
            }
            document
        } else {
            json!({"$id":id,"$createdAt":stamp,"type":changes.kind,"key":"","hostname":"","fingerprints":[]})
        };
        changes.apply(&mut document, &stamp);
        let encoded = document.to_string();
        let args = [grant.project, grant.proof, &scopes, &id, &encoded].map(D1Type::Text);
        let (action, write) = match previous.as_deref() {
            Some(previous) => {
                let statement = db
                    .prepare(format!(
                        "UPDATE platform_client_registrations SET document=?5
                    WHERE project_id=?1 AND id=?4 AND document=?6 AND {GRANTED} RETURNING id"
                    ))
                    .bind_refs(args.iter().chain([&D1Type::Text(previous)]))?;
                ("update", statement)
            }
            None => {
                let statement = db
                    .prepare(format!(
                        "INSERT INTO platform_client_registrations(project_id,id,document)
                    SELECT ?1,?4,?5 WHERE {GRANTED} ON CONFLICT(project_id,id) DO NOTHING RETURNING id"
                    ))
                    .bind_refs(args.iter())?;
                ("create", statement)
            }
        };
        let payload = view(&document, Some(kind), Format::default()).to_string();
        let result = db.batch(vec![write, event(db, grant, &id, action, &stamp, &payload)?]).await?;
        if changed(&result)? {
            let response = private_json(&view(&document, Some(kind), format))?;
            if update.is_some() {
                return Ok(response);
            }
            let stage = match kind {
                Kind::Web => "project.createWebPlatform",
                Kind::Android => "project.createAndroidPlatform",
                Kind::Apple => "project.createApplePlatform",
                Kind::Linux => "project.createLinuxPlatform",
                Kind::Windows => "project.createWindowsPlatform",
            };
            super::directory::complete_onboarding(request, db, grant.project, stage).await;
            return Ok(response.with_status(201));
        }
        if update.is_none() {
            if grant.read(db).await?.is_none() {
                return grant.denied(db).await;
            }
            return http::error(
                409,
                "platform_already_exists",
                "Platform with the same ID already exists in this project. Try again with a different ID.",
            );
        }
    }
    http::error(409, "general_conflict", "The platform changed concurrently. Retry the request.")
}

async fn remove(db: &D1Database, grant: &Grant<'_>, scopes: &str, id: &str) -> Result<Response> {
    let stamp = iso(Date::now().as_millis() as i64)?;
    let delete = db
        .prepare(format!(
            "DELETE FROM platform_client_registrations WHERE project_id=?1 AND id=?4 AND {GRANTED} RETURNING id"
        ))
        .bind_refs([grant.project, grant.proof, scopes, id].map(D1Type::Text).iter())?;
    let result =
        db.batch(vec![delete, event(db, grant, id, "delete", &stamp, &json!({"$id":id}).to_string())?]).await?;
    if changed(&result)? { Ok(Response::empty()?.with_status(204)) } else { absent(db, grant).await }
}

fn changed(result: &[D1Result]) -> Result<bool> {
    let row = result.first().ok_or_else(|| worker::Error::RustError("missing platform transaction result".into()))?;
    Ok(!row.results::<Value>()?.is_empty())
}

fn event(
    db: &D1Database,
    grant: &Grant<'_>,
    id: &str,
    action: &str,
    stamp: &str,
    payload: &str,
) -> Result<D1PreparedStatement> {
    let event = format!("platforms.{id}.{action}");
    let audit = format!("project.platform.{action}");
    let resource = format!("project.platform/{id}");
    db.prepare(
        "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
        SELECT ?1,?2,?3,?4,?5,?6,?7 WHERE changes()=1",
    )
    .bind_refs([grant.project, grant.actor, &event, &audit, &resource, payload, stamp].map(D1Type::Text).iter())
}

#[derive(Deserialize)]
struct Row {
    document: String,
}

async fn load(db: &D1Database, grant: &Grant<'_>, scopes: &str, id: &str) -> Result<Option<Row>> {
    db.prepare(format!(
        "SELECT document FROM platform_client_registrations WHERE project_id=?1 AND id=?4 AND {GRANTED}"
    ))
    .bind_refs([grant.project, grant.proof, scopes, id].map(D1Type::Text).iter())?
    .first(None)
    .await
}

pub(super) fn snapshot(db: &D1Database, project: &str) -> Result<D1PreparedStatement> {
    db.prepare("SELECT document FROM platform_client_registrations WHERE project_id=?1 ORDER BY sequence LIMIT 1000")
        .bind_refs([&D1Type::Text(project)])
}

pub(super) fn decode_documents(result: &D1Result) -> Result<Vec<Value>> {
    result.results::<Row>()?.into_iter().map(|row| Ok(serde_json::from_str(&row.document)?)).collect()
}

pub(super) async fn documents(db: &D1Database, project: &str) -> Result<Vec<Value>> {
    decode_documents(&snapshot(db, project)?.all().await?)
}

pub(crate) async fn allows_origin_scheme(db: &D1Database, project: &str, scheme: &str) -> Result<bool> {
    if project == "console" {
        return Ok(false);
    }
    if scheme == "exp" || scheme.strip_prefix("appwrite-callback-") == Some(project) {
        return Ok(true);
    }
    #[derive(Deserialize)]
    struct OriginKind {
        kind: String,
        scheme: String,
    }
    let rows = db
        .prepare(
            r#"SELECT DISTINCT lower(coalesce(json_extract(document,'$.type'),'')) AS kind,
        CASE WHEN lower(json_extract(document,'$.type'))='scheme'
         THEN lower(coalesce(json_extract(document,'$.key'),'')) ELSE '' END AS scheme
         FROM (SELECT document FROM platform_client_registrations WHERE project_id=?1 ORDER BY sequence LIMIT 1000)"#,
        )
        .bind_refs([&D1Type::Text(project)])?
        .all()
        .await?
        .results::<OriginKind>()?;
    Ok(rows.iter().any(|row| match canonical(&row.kind) {
        "scheme" => scheme == row.scheme,
        "android" => scheme == "appwrite-android",
        "apple" => matches!(scheme, "appwrite-ios" | "appwrite-macos" | "appwrite-watchos" | "appwrite-tvos"),
        "linux" => scheme == "appwrite-linux",
        "windows" => scheme == "appwrite-windows",
        _ => false,
    }))
}

fn view(document: &Value, model: Option<Kind>, format: Format) -> Value {
    let stored_type = text(&document["type"]);
    let kind = if model.is_some() { stored_type } else { canonical(stored_type) };
    let mut result = json!({"$id":text(&document["$id"]),"$createdAt":text(&document["$createdAt"]),
        "$updatedAt":text(&document["$updatedAt"]),"name":text(&document["name"]),"type":kind});
    let model = model.or_else(|| Kind::parse(kind)).unwrap_or(Kind::Web);
    let key = text(&document["key"]);
    if model == Kind::Web || format.before((1, 9, 0)) {
        result["key"] = json!(key);
        result["hostname"] = json!(if model == Kind::Web { text(&document["hostname"]) } else { "" });
    } else {
        result[model.key_field()] = json!(key);
    }
    if model == Kind::Android {
        result["fingerprints"] = json!(document["fingerprints"].as_array().map_or(&[][..], Vec::as_slice));
    }
    if format.before((1, 9, 0)) {
        result["store"] = json!("");
    }
    result
}

pub(super) fn canonical(value: &str) -> &str {
    DEPRECATED.iter().find_map(|(label, name)| (*label == value).then_some(*name)).unwrap_or(value)
}

fn valid_hostname(value: &str) -> bool {
    !value.is_empty() && value != "0" && value.chars().count() <= 253 && !value.contains(['/', ':'])
}

fn non_blank(value: &str) -> bool {
    let categories = CodePointMapData::<GeneralCategory>::new();
    value.chars().any(|character| {
        !matches!(character, '\t'..='\r')
            && !matches!(
                categories.get(character),
                GeneralCategory::SpaceSeparator
                    | GeneralCategory::LineSeparator
                    | GeneralCategory::ParagraphSeparator
                    | GeneralCategory::Format
            )
    })
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn text_field<'a>(
    body: &'a Map<String, Value>,
    field: &str,
    max: usize,
    required: bool,
) -> std::result::Result<Option<&'a str>, Result<Response>> {
    match body.get(field) {
        None if required => Err(missing(field)),
        None | Some(Value::Null) if !required => Ok(None),
        Some(Value::String(value)) if value.chars().count() <= max && non_blank(value) => Ok(Some(value)),
        _ => Err(invalid_parameter(
            field,
            &format!(
                "Value must be a valid string and at least 1 chars and no longer than {max} chars and not be blank"
            ),
        )),
    }
}

fn parse_fingerprints(input: &Value) -> Option<Vec<String>> {
    let fingerprints = input.as_array().filter(|items| items.len() <= 100)?;
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for item in fingerprints {
        let text = item.as_str()?;
        if text.len() != 95
            || text.split(':').any(|byte| byte.len() != 2 || !byte.bytes().all(|value| value.is_ascii_hexdigit()))
        {
            return None;
        }
        let text = text.to_ascii_uppercase();
        if seen.insert(text.clone()) {
            result.push(text);
        }
    }
    Some(result)
}

async fn absent(db: &D1Database, grant: &Grant<'_>) -> Result<Response> {
    if grant.read(db).await?.is_some() {
        http::error(404, "platform_not_found", "Platform with the requested ID could not be found.")
    } else {
        grant.denied(db).await
    }
}

fn missing(field: &str) -> Result<Response> {
    http::error(400, "general_argument_invalid", &format!("Param \"{field}\" is not optional."))
}

fn invalid_id() -> Result<Response> {
    invalid_parameter("platformId", "Value must be a valid UID")
}
