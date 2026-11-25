pub(super) mod delivery;
mod settings;
mod smtp;

use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{
    access::{Denial, Scope},
    account::{input_named_fields, invalid_parameter, iso},
    auth_secrets, catalog_page,
    collections::decode_id,
    database_queries::Catalog,
    http,
};

use self::settings::{ApplyError, Kind, Settings};
use super::{Grant, create_id, json_response, page};

const ROW: &str = "json_object(
    '$id',id,'$createdAt',created_at,'$updatedAt',updated_at,'name',name,'provider',provider,'type',channel,
    'enabled',json(CASE WHEN enabled=1 THEN 'true' ELSE 'false' END),'options',json(options),
    'sealed',sealed_credentials,'sequence',sequence,'revision',revision
)";

#[derive(Clone, Copy)]
pub(crate) enum Route<'a> {
    List,
    Get(&'a str),
    Delete(&'a str),
    Create(Kind),
    Update(Kind, &'a str),
    /// Development-only probe that sends one message through the provider adapter.
    Test(&'a str),
}

impl<'a> Route<'a> {
    pub fn lookup(method: &Method, path: &'a str) -> Option<Self> {
        let path = path.strip_prefix("/v1/messaging/providers")?;
        if path.is_empty() {
            return (*method == Method::Get).then_some(Self::List);
        }
        let path = path.strip_prefix('/')?;
        let (first, rest) = path.split_once('/').map_or((path, None), |(first, rest)| (first, Some(rest)));
        match (method, rest) {
            (Method::Get, None) => Some(Self::Get(first)),
            (Method::Delete, None) => Some(Self::Delete(first)),
            (Method::Post, None) => Kind::resolve(first).map(Self::Create),
            // `POST /v1/messaging/providers/:providerId/test` stays out of the reference
            // route table; the handler refuses it outside development.
            (Method::Post, Some("test")) => Some(Self::Test(first)),
            (Method::Patch, Some(id)) if !id.contains('/') => Some(Self::Update(Kind::resolve(first)?, id)),
            _ => None,
        }
    }

    pub async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        let db = env.d1("PLATFORM")?;
        let scope =
            if matches!(self, Self::List | Self::Get(_)) { Scope::ProvidersRead } else { Scope::ProvidersWrite };
        let grant = match Grant::authenticate(request, env, &db, scope).await? {
            Ok(grant) => grant,
            Err(denial) => return denial.response(),
        };
        let gate = grant.gate();
        match self {
            Self::List => {
                let source = format!(
                    "SELECT id AS cursor_key, rowid AS provider_rowid, sequence, {ROW} AS response, 1 AS eligible
                     FROM platform_messaging_provider_catalog WHERE project_id=?1 AND ({gate})"
                );
                let result = catalog_page::read_mapped(
                    request,
                    &db,
                    Catalog::Providers,
                    &source,
                    &grant.bindings(),
                    "Provider",
                    |response| {
                        let provider: Provider = serde_json::from_str(response)?;
                        Ok(provider.model(provider.credentials(env, &grant.project)?))
                    },
                )
                .await?;
                page(result, "providers")
            }
            Self::Get(id) | Self::Delete(id) => {
                let Some(id) = decode_id(id) else {
                    return invalid_parameter("providerId", "Value must be a valid UID");
                };
                if matches!(self, Self::Delete(_)) {
                    return delete(&db, &grant, &id).await;
                }
                let Some(provider) = read(&db, &grant, &id).await? else {
                    return missing(&db, &grant).await;
                };
                let credentials = provider.credentials(env, &grant.project)?;
                json_response(&Value::Object(provider.model(credentials)), 200)
            }
            Self::Test(id) => test(request, env, &db, &grant, id).await,
            Self::Create(kind) | Self::Update(kind, _) => {
                let input = match input_named_fields(request, &kind.fields(), 65_536).await? {
                    Ok(input) => input,
                    Err(response) => return Ok(response),
                };
                let (id, insert) = if let Self::Update(_, raw) = self {
                    let Some(id) = decode_id(raw) else {
                        return invalid_parameter("providerId", "Value must be a valid UID");
                    };
                    (id.into_owned(), false)
                } else {
                    let Some(id) = create_id(&input, "providerId")? else {
                        return invalid_parameter("providerId", "Value must be a valid UID");
                    };
                    (id, true)
                };
                let settings = match Settings::parse(kind, &input, insert) {
                    Ok(settings) => settings,
                    Err((field, message)) => return invalid_parameter(field, &message),
                };
                if let Some(host) = settings.smtp_host(kind)
                    && let Err(refusal) = smtp::validate(env, host).await?
                {
                    return http::error(400, "general_argument_invalid", &refusal);
                }
                let write = Write { grant: &grant, env, db: &db, kind, id: &id };
                if insert { write.create(&settings).await } else { write.update(&settings).await }
            }
        }
    }
}

#[derive(Deserialize)]
struct Provider {
    #[serde(rename = "$id")]
    id: String,
    #[serde(rename = "$createdAt")]
    created_at: String,
    #[serde(rename = "$updatedAt")]
    updated_at: String,
    name: String,
    provider: String,
    #[serde(rename = "type")]
    channel: String,
    enabled: bool,
    options: Map<String, Value>,
    sealed: Option<String>,
    sequence: i64,
    revision: i64,
}

impl Provider {
    fn credentials(&self, env: &Env, project: &str) -> Result<Map<String, Value>> {
        credentials(env, project, &self.id, self.sealed.as_deref())
    }

    fn model(&self, mut credentials: Map<String, Value>) -> Map<String, Value> {
        settings::promote_bundle(&mut credentials);
        for field in ["apiKey", "apiSecret", "authKey", "authToken", "password", "secretKey", "serviceAccountJSON"] {
            credentials.remove(field);
        }
        json!({
            "$id":self.id, "$createdAt":self.created_at, "$updatedAt":self.updated_at,
            "provider":self.provider, "type":self.channel, "name":self.name, "enabled":self.enabled,
            "options":self.options, "credentials":credentials,
        })
        .as_object()
        .expect("provider response is an object")
        .clone()
    }
}

/// The provider row a queued delivery resolves to.
///
/// Planning stores the provider a recipient was addressed through and the
/// message's default provider. The dispatcher re-reads that row because the
/// credentials and options can change between planning and the send, and
/// because a provider disabled after planning must not keep delivering.
pub(super) struct Selection {
    pub(super) id: String,
    pub(super) provider: String,
    pub(super) channel: String,
    pub(super) options: Map<String, Value>,
    sealed: Option<String>,
}

impl Selection {
    pub(super) fn parse(
        id: String,
        provider: String,
        channel: String,
        options: &str,
        sealed: Option<String>,
    ) -> Result<Self> {
        Ok(Self { id, provider, channel, options: serde_json::from_str(options)?, sealed })
    }

    pub(super) fn credentials(&self, env: &Env, project: &str) -> Result<Map<String, Value>> {
        credentials(env, project, &self.id, self.sealed.as_deref())
    }

    /// Reply-to precedence matches the reference: the message wins, then the provider option.
    pub(super) fn reply_to(&self, email: Option<&str>, name: Option<&str>) -> Option<String> {
        let email = nonempty(email).or_else(|| {
            self.options.get("replyToEmail").and_then(Value::as_str).filter(|value| !value.is_empty() && *value != "0")
        })?;
        let name = nonempty(name).or_else(|| {
            self.options.get("replyToName").and_then(Value::as_str).filter(|value| !value.is_empty() && *value != "0")
        });
        Some(match name {
            Some(name) => format!("{name} <{email}>"),
            None => email.to_owned(),
        })
    }
}

fn nonempty(value: Option<&str>) -> Option<&str> {
    value.filter(|value| !value.is_empty() && *value != "0")
}

fn credentials(env: &Env, project: &str, id: &str, sealed: Option<&str>) -> Result<Map<String, Value>> {
    let Some(sealed) = sealed else { return Ok(Map::new()) };
    let value = auth_secrets::open(env, project, "", "messaging-provider", id, sealed)?;
    Ok(serde_json::from_str(&value)?)
}

async fn read(db: &D1Database, grant: &Grant, id: &str) -> Result<Option<Provider>> {
    let gate = grant.gate();
    db.prepare(format!(
        "SELECT {ROW} AS response FROM platform_messaging_provider_catalog WHERE project_id=?1 AND id=?4 AND ({gate})"
    ))
    .bind_refs(grant.bindings().iter().chain([&D1Type::Text(id)]))?
    .first::<String>(Some("response"))
    .await?
    .map(|raw| serde_json::from_str(&raw).map_err(Into::into))
    .transpose()
}

async fn test(request: &mut Request, env: &Env, db: &D1Database, grant: &Grant, raw: &str) -> Result<Response> {
    // The reference has no provider test route. This probe exists for the local
    // delivery proof and stays absent unless an operator opts in.
    if crate::origin::variable(env, "_APP_ENV").as_deref() != Some("development")
        || crate::origin::variable(env, "_APP_MESSAGING_PROVIDER_TEST").as_deref() != Some("enabled")
    {
        return http::route_not_found();
    }
    let Some(id) = decode_id(raw) else {
        return invalid_parameter("providerId", "Value must be a valid UID");
    };
    let Some(provider) = read(db, grant, &id).await? else {
        return missing(db, grant).await;
    };
    if !provider.enabled {
        return http::error(400, "general_provider_failure", "Provider with the requested ID is disabled.");
    }
    let input = match input_named_fields(request, &["to", "subject", "content"], 131_072).await? {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    let Some(to) =
        input.get("to").and_then(Value::as_str).filter(|value| !value.is_empty() && value.chars().count() <= 256)
    else {
        return invalid_parameter("to", "Value must be a string between 1 and 256 chars");
    };
    let subject = match input.get("subject").filter(|value| !value.is_null()) {
        Some(value) => {
            let Some(value) = value.as_str().filter(|value| value.chars().count() <= 256) else {
                return invalid_parameter("subject", "Value must be a string no longer than 256 chars");
            };
            value.to_owned()
        }
        None => delivery::defaults(&input).0.to_owned(),
    };
    let content = match input.get("content").filter(|value| !value.is_null()) {
        Some(value) => {
            let Some(value) = value.as_str().filter(|value| value.chars().count() <= 65_536) else {
                return invalid_parameter("content", "Value must be a string no longer than 65536 chars");
            };
            value.to_owned()
        }
        None => delivery::defaults(&input).1.to_owned(),
    };
    let credentials = provider.credentials(env, &grant.project)?;
    let message = delivery::Message::simple(to, &subject, &content);
    let selection = Selection {
        id: provider.id.clone(),
        provider: provider.provider.clone(),
        channel: provider.channel.clone(),
        options: provider.options.clone(),
        sealed: None,
    };
    match delivery::send(env, &selection, &credentials, &message).await {
        Ok(_) => Ok(Response::empty()?.with_status(204)),
        Err(failure @ delivery::Failure::Unsupported(_)) => {
            http::error(501, "general_not_implemented", failure.message())
        }
        Err(failure @ delivery::Failure::Permanent(_)) => {
            http::error(400, "general_provider_failure", failure.message())
        }
        Err(failure @ delivery::Failure::Transient(_)) => {
            http::error(502, "general_provider_failure", failure.message())
        }
    }
}

async fn missing(db: &D1Database, grant: &Grant) -> Result<Response> {
    if !grant.current(db).await? {
        return Denial::Unauthorized.response();
    }
    http::error(404, "provider_not_found", "Provider with the requested ID could not be found.")
}

async fn delete(db: &D1Database, grant: &Grant, id: &str) -> Result<Response> {
    let gate = grant.gate();
    let change = db
        .prepare(format!(
            "DELETE FROM platform_messaging_provider_catalog WHERE project_id=?1 AND id=?4 AND ({gate}) RETURNING id"
        ))
        .bind_refs(grant.bindings().iter().chain([&D1Type::Text(id)]))?;
    let audit = grant.audit(
        db,
        &format!("providers.{id}.delete"),
        "provider.delete",
        &format!("provider/{id}"),
        "json_object('$id',?6)",
        id,
        &iso(Date::now().as_millis() as i64)?,
    )?;
    let result = db.batch(vec![change, audit]).await?;
    if result[0].results::<Value>()?.is_empty() {
        return missing(db, grant).await;
    }
    Ok(Response::empty()?.with_status(204))
}

struct Write<'a> {
    grant: &'a Grant,
    env: &'a Env,
    db: &'a D1Database,
    kind: Kind,
    id: &'a str,
}

impl Write<'_> {
    async fn create(&self, settings: &Settings) -> Result<Response> {
        let stamp = iso(Date::now().as_millis() as i64)?;
        let mut provider = Provider {
            id: self.id.into(),
            created_at: stamp.clone(),
            updated_at: stamp,
            name: String::new(),
            provider: self.kind.provider().into(),
            channel: self.kind.channel().into(),
            enabled: self.kind.enabled_by_default(),
            options: Map::new(),
            sealed: None,
            sequence: 0,
            revision: 0,
        };
        let mut credentials = Map::new();
        settings
            .apply(self.kind, &mut provider, &mut credentials, true)
            .map_err(|_| worker::Error::RustError("invalid initial provider settings".into()))?;
        let model = provider.model(credentials.clone());
        if self.save(&provider, credentials, &model, true).await? {
            return json_response(&Value::Object(model), 201);
        }
        if !self.grant.current(self.db).await? {
            return Denial::Unauthorized.response();
        }
        http::error(409, "provider_already_exists", "Provider with the requested ID already exists.")
    }

    async fn update(&self, settings: &Settings) -> Result<Response> {
        for _ in 0..4 {
            let Some(mut provider) = read(self.db, self.grant, self.id).await? else {
                return missing(self.db, self.grant).await;
            };
            if !self.kind.matches(&provider) {
                return http::error(
                    400,
                    "provider_incorrect_type",
                    "Provider with the requested ID is of the incorrect type.",
                );
            }
            let mut credentials = provider.credentials(self.env, &self.grant.project)?;
            match settings.apply(self.kind, &mut provider, &mut credentials, false) {
                Ok(()) => (),
                Err(ApplyError::MissingCredentials) => {
                    return http::error(
                        400,
                        "provider_missing_credentials",
                        "Provider with the requested ID is missing credentials.",
                    );
                }
                Err(ApplyError::InvalidServiceAccount(message)) => {
                    return http::error(400, "general_argument_invalid", &message);
                }
            }
            provider.updated_at = iso(Date::now().as_millis() as i64)?;
            let model = provider.model(credentials.clone());
            if self.save(&provider, credentials, &model, false).await? {
                return json_response(&Value::Object(model), 200);
            }
        }
        if !self.grant.current(self.db).await? {
            return Denial::Unauthorized.response();
        }
        http::error(409, "general_conflict", "The provider changed concurrently. Retry the request.")
    }

    async fn save(
        &self,
        provider: &Provider,
        credentials: Map<String, Value>,
        model: &Map<String, Value>,
        insert: bool,
    ) -> Result<bool> {
        let bundle = if self.kind == Kind::Apns { credentials.get("bundleId").and_then(Value::as_str) } else { None };
        let sealed = if credentials.is_empty() {
            None
        } else {
            let credentials = serde_json::to_string(&credentials)?;
            Some(auth_secrets::seal(self.env, &self.grant.project, "", "messaging-provider", self.id, &credentials)?)
        };
        let data = json!({
            "provider":provider.provider, "channel":provider.channel, "name":provider.name, "enabled":provider.enabled,
            "updated":provider.updated_at, "options":provider.options, "sealed":sealed, "bundle":bundle,
            "sandbox":provider.options.get("sandbox").is_some_and(|value| *value == true || *value == 1),
            "sequence":provider.sequence, "revision":provider.revision,
        })
        .to_string();
        let gate = self.grant.gate();
        let action = if insert { "create" } else { "update" };
        let sql = if insert {
            format!(
                "INSERT INTO platform_messaging_provider_catalog
                  (project_id,id,sequence,provider,channel,name,created_at,updated_at,enabled,options,sealed_credentials,apns_bundle,sandbox)
                 SELECT ?1, ?4, coalesce((SELECT high_water FROM platform_messaging_provider_sequences WHERE project_id=?1),0)+1,
                  json_extract(?5,'$.provider'), json_extract(?5,'$.channel'), json_extract(?5,'$.name'),
                  json_extract(?5,'$.updated'), json_extract(?5,'$.updated'), json_extract(?5,'$.enabled'),
                  json_extract(?5,'$.options'), json_extract(?5,'$.sealed'), json_extract(?5,'$.bundle'), json_extract(?5,'$.sandbox')
                 WHERE ({gate}) ON CONFLICT(project_id,id) DO NOTHING RETURNING id"
            )
        } else {
            format!(
                "UPDATE platform_messaging_provider_catalog SET name=json_extract(?5,'$.name'),
                   enabled=json_extract(?5,'$.enabled'), options=json_extract(?5,'$.options'),
                   sealed_credentials=json_extract(?5,'$.sealed'), apns_bundle=json_extract(?5,'$.bundle'),
                   sandbox=json_extract(?5,'$.sandbox'), updated_at=json_extract(?5,'$.updated'), revision=revision+1
                 WHERE project_id=?1 AND id=?4 AND ({gate})
                   AND sequence=json_extract(?5,'$.sequence') AND revision=json_extract(?5,'$.revision') RETURNING id"
            )
        };
        let change = self
            .db
            .prepare(sql)
            .bind_refs(self.grant.bindings().iter().chain([&D1Type::Text(self.id), &D1Type::Text(&data)]))?;
        let audit = self.grant.audit(
            self.db,
            &format!("providers.{}.{action}", self.id),
            &format!("provider.{action}"),
            &format!("provider/{}", self.id),
            "json(?6)",
            &serde_json::to_string(model)?,
            &provider.updated_at,
        )?;
        let result = self.db.batch(vec![change, audit]).await?;
        Ok(!result[0].results::<Value>()?.is_empty())
    }
}
