use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Date, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{
    access::Denial,
    account::{authenticate::valid_email, input_named_fields, invalid_parameter, iso, users::valid_phone},
    databases::valid_id,
    http,
};

use super::{Route, target_missing, user_missing};
use crate::messaging::{Grant, Stored, create_id, json_response};

mod registration;

const FIELDS: &[&str] = &["targetId", "providerType", "providerId", "identifier", "name", "bundleId", "environment"];
const VALID_TYPES: &[&str] = &["email", "sms", "push"];

#[derive(Deserialize)]
struct Snapshot {
    targets: String,
    session_targets: String,
    device_brand: String,
    device_model: String,
}

struct Change {
    id: String,
    requested_id: Option<String>,
    identifier: Option<String>,
    targets: Vec<Value>,
    session_binding: bool,
}

struct Fields {
    identifier: Option<String>,
    provider_type: Option<String>,
    provider_id: Option<String>,
    name: Option<String>,
    bundle: String,
    environment: String,
}

#[derive(Clone, Copy)]
enum Failure {
    Target,
    Exists,
    InvalidEmail,
    InvalidPhone,
    Provider,
    ProviderType,
}

impl Failure {
    fn response(self) -> Result<Response> {
        match self {
            Self::Target => target_missing(),
            Self::Exists => http::error(409, "user_target_already_exists", "A target with the same ID already exists."),
            Self::InvalidEmail => http::error(400, "general_invalid_email", "Value must be a valid email address."),
            Self::InvalidPhone => http::error(
                400,
                "general_invalid_phone",
                "Value must be a valid phone number. Format this number with a leading '+' and a country code, e.g., +16175551212.",
            ),
            Self::Provider => {
                http::error(404, "provider_not_found", "Provider with the requested ID could not be found.")
            }
            Self::ProviderType => {
                http::error(400, "provider_incorrect_type", "Provider with the requested ID is of the incorrect type.")
            }
        }
    }
}

pub(super) async fn write(
    route: Route<'_>,
    request: &mut Request,
    db: &D1Database,
    grant: &Grant,
    user: &str,
    target: Option<&str>,
) -> Result<Response> {
    let create = matches!(route, Route::Create(_) | Route::RegisterPush);
    let remove = matches!(route, Route::Delete(..) | Route::DeletePush(_));
    let push = matches!(route, Route::RegisterPush | Route::UpdatePush(_) | Route::DeletePush(_));
    let fields = if remove {
        Map::new()
    } else {
        match input_named_fields(request, FIELDS, 16_384).await? {
            Ok(fields) => fields,
            Err(response) => return Ok(response),
        }
    };
    let id = if create {
        let Some(id) = create_id(&fields, "targetId")? else {
            return invalid_parameter("targetId", "Value must be a valid UID");
        };
        id
    } else {
        target.expect("resource route has a target ID").to_owned()
    };
    let parsed = match parse(&fields, create, push && !remove) {
        Ok(fields) => fields,
        Err((field, message)) => return invalid_parameter(field, message),
    };
    let now = iso(Date::now().as_millis() as i64)?;
    let session = if push {
        let proof: Value = serde_json::from_str(&grant.proof)?;
        proof["memberSession"].as_str().unwrap_or_default().to_owned()
    } else {
        String::new()
    };
    let operation = Mutation { db, grant, user, session: &session, stamp: &now };
    for _ in 0..3 {
        let Some(snapshot) = operation.snapshot().await? else {
            return if grant.current(db).await? { user_missing() } else { Denial::Unauthorized.response() };
        };
        let targets = serde_json::from_str::<Vec<Value>>(&snapshot.targets)?;
        let next = if matches!(route, Route::RegisterPush) {
            registration::register(&operation, &snapshot, targets, &id, &parsed).await?
        } else if create {
            operation.create(targets, &id, &parsed).await?
        } else {
            operation.modify(&snapshot, targets, &id, &parsed, push, remove).await?
        };
        let change = match next {
            Ok(change) => change,
            Err(error) => return error.response(),
        };
        if let Some(response) = operation.apply(&snapshot, change, create, remove).await? {
            return Ok(response);
        }
    }
    http::error(409, "general_conflict", "The targets changed during the request. Retry the request.")
}

struct Mutation<'a> {
    db: &'a D1Database,
    grant: &'a Grant,
    user: &'a str,
    session: &'a str,
    stamp: &'a str,
}

impl Mutation<'_> {
    async fn snapshot(&self) -> Result<Option<Snapshot>> {
        let gate = self.grant.gate();
        self.db
            .prepare(format!(
                "SELECT coalesce(json_extract(u.account_profile,'$.targets'),'[]') AS targets,
                (SELECT json_group_array(target_id) FROM platform_messaging_target_sessions
                    WHERE (project_id,user_id,session_id)=(?1,?4,?5)) AS session_targets,
                coalesce(json_extract(s.response,'$.deviceBrand'),'') AS device_brand,
                coalesce(json_extract(s.response,'$.deviceModel'),'') AS device_model
             FROM platform_users u LEFT JOIN platform_sessions s
               ON (u.project_id,u.id,s.id)=(s.project_id,s.user_id,?5)
             WHERE u.project_id=?1 AND u.id=?4 AND ?3 IS NOT NULL AND ({gate})"
            ))
            .bind_refs(self.grant.bindings().iter().chain([self.user, self.session].map(D1Type::Text).iter()))?
            .first(None)
            .await
    }

    async fn create(
        &self,
        mut targets: Vec<Value>,
        id: &str,
        fields: &Fields,
    ) -> Result<std::result::Result<Change, Failure>> {
        let provider_type = fields.provider_type.as_deref().expect("validated provider type");
        let identifier = fields.identifier.as_deref().expect("validated identifier");
        if let Err(error) = validate_identifier(provider_type, identifier) {
            return Ok(Err(error));
        }
        let provider = match &fields.provider_id {
            Some(id) => self.provider(id).await?.map(|_| id.as_str()),
            None => None,
        };
        targets.push(self.model(id, provider_type, identifier, provider, fields.name.as_deref().unwrap_or_default()));
        Ok(Ok(Change {
            id: id.into(),
            requested_id: Some(id.into()),
            identifier: Some(identifier.into()),
            targets,
            session_binding: false,
        }))
    }

    async fn modify(
        &self,
        snapshot: &Snapshot,
        mut targets: Vec<Value>,
        id: &str,
        fields: &Fields,
        push: bool,
        remove: bool,
    ) -> Result<std::result::Result<Change, Failure>> {
        let Some(index) =
            targets.iter().position(|target| target["$id"] == id && (!push || target["providerType"] == "push"))
        else {
            return Ok(Err(Failure::Target));
        };
        if remove {
            targets.remove(index);
            return Ok(Ok(Change {
                id: id.into(),
                requested_id: None,
                identifier: None,
                targets,
                session_binding: false,
            }));
        }
        let target = &mut targets[index];
        if let Some(identifier) = &fields.identifier {
            let kind = target["providerType"].as_str().unwrap_or_default();
            if let Err(error) = validate_identifier(kind, identifier) {
                return Ok(Err(error));
            }
            target["identifier"] = json!(identifier);
            target["expired"] = json!(false);
        }
        if push {
            target["name"] = json!(snapshot.device_name());
            if !fields.bundle.is_empty() {
                let provider = target["providerId"].as_str().unwrap_or_default();
                let existing = if provider.is_empty() { None } else { self.provider(provider).await? };
                if existing.is_none_or(|row| row.provider == "apns")
                    && let Some(provider) = registration::apns(self, fields).await?
                {
                    target["providerId"] = json!(provider);
                }
            }
        } else {
            if let Some(provider) = &fields.provider_id {
                let Some(metadata) = self.provider(provider).await? else { return Ok(Err(Failure::Provider)) };
                if target["providerType"] != metadata.channel {
                    return Ok(Err(Failure::ProviderType));
                }
                target["providerId"] = json!(provider);
            }
            if let Some(name) = &fields.name {
                target["name"] = json!(name);
            }
        }
        target["$updatedAt"] = json!(self.stamp);
        Ok(Ok(Change {
            id: id.into(),
            requested_id: None,
            identifier: fields.identifier.clone(),
            targets,
            session_binding: false,
        }))
    }

    fn model(&self, id: &str, kind: &str, identifier: &str, provider: Option<&str>, name: &str) -> Value {
        json!({
            "$id":id,"$createdAt":self.stamp,"$updatedAt":self.stamp,"name":name,"userId":self.user,
            "providerId":provider,"providerType":kind,"identifier":identifier,"expired":false,
        })
    }

    async fn provider(&self, id: &str) -> Result<Option<Provider>> {
        self.db
            .prepare("SELECT provider,channel FROM platform_messaging_provider_catalog WHERE project_id=?1 AND id=?2")
            .bind_refs([D1Type::Text(&self.grant.project), D1Type::Text(id)].iter())?
            .first(None)
            .await
    }

    async fn apply(&self, snapshot: &Snapshot, change: Change, create: bool, remove: bool) -> Result<Option<Response>> {
        let db = self.db;
        let gate = self.grant.gate();
        let id = &change.id;
        let targets = serde_json::to_string(&change.targets)?;
        let same_project = "SELECT 1 FROM platform_messaging_targets t WHERE t.project_id=?1";
        let exists = format!(
            "(?7 IS NOT NULL AND EXISTS ({same_project} AND t.id=?7))
             OR (?8 IS NOT NULL AND EXISTS ({same_project} AND t.identifier=?8 AND (t.user_id,t.id)<>(?4,?9)))"
        );
        let args = self.grant.bindings();
        let rest = [
            D1Type::Text(self.user),
            D1Type::Text(&snapshot.targets),
            D1Type::Text(&targets),
            change.requested_id.as_deref().map_or(D1Type::Null, D1Type::Text),
            change.identifier.as_deref().map_or(D1Type::Null, D1Type::Text),
            D1Type::Text(id),
        ];
        let write = db
            .prepare(format!(
                "UPDATE platform_users SET account_profile=json_set(account_profile,'$.targets',json(?6))
             WHERE (project_id,id)=(?1,?4) AND coalesce(json_extract(account_profile,'$.targets'),'[]')=?5
               AND ?3 IS NOT NULL AND ({gate}) AND NOT ({exists}) RETURNING id"
            ))
            .bind_refs(args.iter().chain(rest.iter()))?;
        let action = if remove {
            "delete"
        } else if create {
            "create"
        } else {
            "update"
        };
        let payload = if remove {
            "json_object('$id',?6)"
        } else {
            "SELECT json_remove(response,'$.identifier') FROM platform_messaging_targets WHERE project_id=?1 AND id=?6"
        };
        let audit = self.grant.audit(
            db,
            &format!("users.{}.targets.{id}.{action}", self.user),
            &format!("target.{action}"),
            &format!("target/{id}"),
            payload,
            id,
            self.stamp,
        )?;
        let read = db
            .prepare("SELECT response FROM platform_messaging_targets WHERE (project_id,user_id,id)=(?1,?2,?3)")
            .bind_refs([self.grant.project.as_str(), self.user, id].map(D1Type::Text).iter())?;
        let collision = db.prepare(format!(
            "SELECT 1 AS duplicate WHERE ?2 IS NOT NULL AND ?3 IS NOT NULL AND ?5 IS NOT NULL AND ?6 IS NOT NULL AND ({exists})"
        )).bind_refs(args.iter().chain(rest.iter()))?;
        let mut batch = vec![write, audit];
        if change.session_binding {
            batch.push(
                db.prepare(
                    "INSERT INTO platform_messaging_target_sessions(project_id,user_id,target_id,session_id)
                 SELECT ?1,?2,?3,?4 WHERE changes()=1
                 ON CONFLICT(project_id,user_id,target_id) DO UPDATE SET session_id=excluded.session_id",
                )
                .bind_refs([self.grant.project.as_str(), self.user, id, self.session].map(D1Type::Text).iter())?,
            );
        }
        let read_index = batch.len();
        batch.extend([read, collision]);
        let result = db.batch(batch).await?;
        if result[0].results::<Value>()?.is_empty() {
            if !self.grant.current(db).await? {
                return Ok(Some(Denial::Unauthorized.response()?));
            }
            if !result[read_index + 1].results::<Value>()?.is_empty() {
                return Ok(Some(Failure::Exists.response()?));
            }
            return Ok(None);
        }
        if remove {
            return Ok(Some(Response::empty()?.with_status(204)));
        }
        let stored = result[read_index]
            .results::<Stored>()?
            .into_iter()
            .next()
            .ok_or_else(|| worker::Error::RustError("missing target after write".into()))?;
        Ok(Some(json_response(&serde_json::from_str(&stored.response)?, if create { 201 } else { 200 })?))
    }
}

#[derive(Deserialize)]
struct Provider {
    provider: String,
    channel: String,
}

impl Snapshot {
    fn device_name(&self) -> String {
        format!("{} {}", self.device_brand, self.device_model)
    }
}

fn parse(
    input: &Map<String, Value>,
    create: bool,
    push: bool,
) -> std::result::Result<Fields, (&'static str, &'static str)> {
    let text = |field, max| match input.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if value.chars().count() <= max => Ok((!value.is_empty()).then(|| value.clone())),
        _ => Err((field, "Value must be a string within the allowed length")),
    };
    let mut identifier = text("identifier", 255)?;
    if (create || push) && identifier.is_none() {
        return Err(("identifier", "Value must be a non-empty string"));
    }
    if !create && identifier.as_deref() == Some("0") {
        identifier = None;
    }
    let provider_type = if create && !push {
        let value = text("providerType", 5)?;
        if !value.as_deref().is_some_and(|kind| VALID_TYPES.contains(&kind)) {
            return Err(("providerType", "Value must be one of (email, sms, push)"));
        }
        value
    } else {
        None
    };
    let provider_id = text("providerId", 36)?;
    if provider_id.as_deref().is_some_and(|value| !valid_id(value)) {
        return Err(("providerId", "Value must be a valid UID"));
    }
    let name = text("name", 128)?;
    let bundle = text("bundleId", 256)?.unwrap_or_default();
    let environment = text("environment", 10)?.unwrap_or_default();
    if push && !matches!(environment.as_str(), "" | "sandbox" | "production") {
        return Err(("environment", "Value must be one of (sandbox, production)"));
    }
    Ok(Fields { identifier, provider_type, provider_id, name, bundle, environment })
}

fn validate_identifier(channel: &str, identifier: &str) -> std::result::Result<(), Failure> {
    match channel {
        "email" if valid_email(identifier).is_none() => Err(Failure::InvalidEmail),
        "sms" if !valid_phone(identifier) => Err(Failure::InvalidPhone),
        "email" | "sms" | "push" => Ok(()),
        _ => Err(Failure::ProviderType),
    }
}
