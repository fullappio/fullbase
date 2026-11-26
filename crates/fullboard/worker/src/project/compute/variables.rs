use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{GRANTED, Grant, private_json, resource_missing};
use crate::project::model::Format;
use crate::{
    access::{Denial, Scope},
    account::{input_with_limit, invalid_parameter, iso},
    auth_secrets,
    catalog_page::{self, Page},
    collections::decode_id,
    compat,
    compute_catalog::Kind,
    compute_runtime::Deployment,
    database_queries::Catalog,
    databases::valid_id,
    http, identifiers,
};

const PURPOSE: &str = "compute-variable";
const PARENT: &str = "((?4='project' AND EXISTS (SELECT 1 FROM platform_projects WHERE id=?1))
    OR EXISTS (SELECT 1 FROM platform_compute_resources WHERE (project_id,kind,id,source_sequence)=(?1,?4,?5,?6)))";
const OWNER: &str = "(project_id,resource_kind,resource_id,resource_sequence)=(?1,?4,?5,?6)";

#[derive(Clone, Copy)]
pub(crate) enum Route<'a> {
    List,
    Get(&'a str),
    Create,
    Update(&'a str),
    Delete(&'a str),
}

impl<'a> Route<'a> {
    pub fn lookup(method: &Method, path: &'a str) -> Option<Self> {
        if path == "variables" {
            return match method {
                Method::Get => Some(Self::List),
                Method::Post => Some(Self::Create),
                _ => None,
            };
        }
        let id = path.strip_prefix("variables/").filter(|id| !id.is_empty() && !id.contains('/'))?;
        match method {
            Method::Get => Some(Self::Get(id)),
            Method::Put => Some(Self::Update(id)),
            Method::Delete => Some(Self::Delete(id)),
            _ => None,
        }
    }

    pub fn scope(self, kind: Kind) -> Scope {
        match (kind, self) {
            (Kind::Function, Self::Get(_) | Self::List) => Scope::FunctionsRead,
            (Kind::Site, Self::Get(_) | Self::List) => Scope::SitesRead,
            (Kind::Function, _) => Scope::FunctionsWrite,
            (Kind::Site, _) => Scope::SitesWrite,
        }
    }

    pub(crate) fn project_scope(self) -> Scope {
        match self {
            Self::Get(_) | Self::List => Scope::ProjectRead,
            _ => Scope::ProjectWrite,
        }
    }

    pub(in crate::project) async fn respond_project(
        self,
        request: &mut Request,
        env: &Env,
        db: &D1Database,
        grant: &Grant<'_>,
    ) -> Result<Response> {
        let Some(project) = grant.read(db).await? else {
            return grant.denied(db).await;
        };
        if project.rest_enabled == 0 {
            return Denial::ApiDisabled.response();
        }
        if serde_json::from_str::<Value>(&project.services)?["project"] == false {
            return Denial::ServiceDisabled.response();
        }
        let scopes = grant.scopes()?;
        let owner = Owner { db, grant, kind: None, resource: "", scopes: &scopes, generation: "" };
        self.respond_to(request, env, &owner).await
    }

    pub(super) async fn respond(
        self,
        request: &mut Request,
        env: &Env,
        db: &D1Database,
        grant: &Grant<'_>,
        kind: Kind,
        resource: &str,
        scopes: &str,
    ) -> Result<Response> {
        let Some(generation) = db.prepare(format!(
            "SELECT source_sequence FROM platform_compute_resources WHERE project_id=?1 AND kind=?4 AND id=?5 AND {GRANTED}"
        )).bind_refs([grant.project,grant.proof,scopes,kind.name(),resource].map(D1Type::Text).iter())?
            .first::<String>(Some("source_sequence")).await?
        else {
            return if grant.read(db).await?.is_some() { resource_missing(kind) } else { grant.denied(db).await };
        };
        let owner = Owner { db, grant, kind: Some(kind), resource, scopes, generation: &generation };
        self.respond_to(request, env, &owner).await
    }

    async fn respond_to(self, request: &mut Request, env: &Env, owner: &Owner<'_>) -> Result<Response> {
        let Owner { db, grant, .. } = *owner;
        let format = Format::read(request, env)?;
        if let Self::List = self {
            let source = format!("SELECT * FROM platform_compute_variable_views WHERE {OWNER} AND {GRANTED}");
            return match catalog_page::read_bound(
                request,
                db,
                Catalog::ComputeVariables,
                &source,
                &owner.bindings(),
                "Variable",
            )
            .await?
            {
                Page::Rows { total, documents } => {
                    let variables = documents
                        .into_iter()
                        .map(|document| render(Value::Object(document), format))
                        .collect::<Vec<_>>();
                    private_json(&json!({"total":total,"variables":variables}))
                }
                Page::Rejected(response) => Ok(response),
            };
        }
        let updating = matches!(self, Self::Update(_));
        let creating = matches!(self, Self::Create);
        let input = if updating || creating {
            match input_with_limit::<Map<String, Value>>(request, 131_072).await? {
                Ok(input) => input,
                Err(response) => return Ok(response),
            }
        } else {
            Map::new()
        };
        let mut input = input;
        if updating || creating {
            // V19 unsets `secret` below 1.7.0; V21/V25 fill `variableId`.
            let action = match (owner.kind, creating) {
                (None, true) => "project.createVariable",
                (None, false) => "project.updateVariable",
                (Some(Kind::Function), true) => "functions.createVariable",
                (Some(Kind::Function), false) => "functions.updateVariable",
                (Some(Kind::Site), true) => "sites.createVariable",
                (Some(Kind::Site), false) => "sites.updateVariable",
            };
            if let Err(error) =
                compat::shape_request_selected(format.selection(), action, &mut input, &compat::Context::default())
            {
                return http::request_error(error);
            }
        }
        let id = match self {
            Self::List => unreachable!(),
            Self::Get(raw) | Self::Update(raw) | Self::Delete(raw) => decode_id(raw).map(|id| id.into_owned()),
            Self::Create => match input.get("variableId").and_then(Value::as_str) {
                Some("unique()") => Some(identifiers::unique()?),
                Some(id) if valid_id(id) => Some(id.to_owned()),
                _ => None,
            },
        };
        let Some(id) = id else {
            return invalid_parameter("variableId", "Value is not a valid identifier");
        };
        let row = if creating {
            None
        } else {
            let Some(row) = owner.read(&id).await? else {
                return if grant.read(db).await?.is_some() { missing() } else { grant.denied(db).await };
            };
            if matches!(self, Self::Get(_)) {
                return private_json(&render(serde_json::from_str(&row.response)?, format));
            }
            Some(row)
        };
        let stamp = iso(Date::now().as_millis() as i64)?;
        if matches!(self, Self::Delete(_)) {
            let row = row.expect("existing variable to delete");
            let bindings = owner.bindings();
            let delete = db.prepare(format!(
                "DELETE FROM platform_compute_variables WHERE {OWNER} AND id=?7 AND revision=?8 AND {GRANTED} RETURNING id"
            )).bind_refs(bindings.iter().chain([&D1Type::Text(&id), &D1Type::Text(&row.revision)]))?;
            let actions = db
                .batch(vec![delete, owner.audit(&id, "delete", &row.response, &stamp)?, owner.refresh(true, &stamp)?])
                .await?;
            if actions[0].results::<Value>()?.is_empty() {
                return owner.failed(&id, false).await;
            }
            return Ok(Response::empty()?.with_status(204));
        }
        owner.write(env, &id, row, &input, &stamp, format).await
    }
}

struct Owner<'a> {
    db: &'a D1Database,
    grant: &'a Grant<'a>,
    kind: Option<Kind>,
    resource: &'a str,
    scopes: &'a str,
    generation: &'a str,
}

#[derive(Deserialize)]
struct Variable {
    revision: String,
    sealed: Option<String>,
    response: String,
}

impl Owner<'_> {
    fn name(&self) -> &'static str {
        self.kind.map_or("project", Kind::name)
    }

    fn bindings(&self) -> [D1Type<'_>; 6] {
        [self.grant.project, self.grant.proof, self.scopes, self.name(), self.resource, self.generation]
            .map(D1Type::Text)
    }

    async fn read(&self, id: &str) -> Result<Option<Variable>> {
        self.db
            .prepare(format!(
                "SELECT v.revision,v.sealed,p.response FROM platform_compute_variable_views p
             JOIN platform_compute_variables v ON v.sequence=p.sequence
             WHERE (v.project_id,v.resource_kind,v.resource_id,v.resource_sequence)=(?1,?4,?5,?6)
               AND v.id=?7 AND {GRANTED}"
            ))
            .bind_refs(self.bindings().iter().chain([&D1Type::Text(id)]))?
            .first(None)
            .await
    }

    async fn failed(&self, id: &str, creating: bool) -> Result<Response> {
        if self.grant.read(self.db).await?.is_none() {
            return self.grant.denied(self.db).await;
        }
        let parent = self
            .db
            .prepare(format!("SELECT 1 AS present WHERE {PARENT} AND {GRANTED}"))
            .bind_refs(self.bindings().iter())?
            .first::<u8>(Some("present"))
            .await?;
        if parent.is_none() {
            return self.kind.map_or_else(|| Denial::ProjectNotFound.response(), resource_missing);
        }
        if creating {
            return duplicate();
        }
        if self.read(id).await?.is_none() {
            return missing();
        }
        http::error(409, "general_conflict", "The variable changed while applying the update.")
    }

    async fn write(
        &self,
        env: &Env,
        id: &str,
        current: Option<Variable>,
        input: &Map<String, Value>,
        stamp: &str,
        format: Format,
    ) -> Result<Response> {
        let creating = current.is_none();
        let prior: Value =
            current.as_ref().map(|row| serde_json::from_str(&row.response)).transpose()?.unwrap_or_default();
        let fields = match fields(input, &prior, creating) {
            Ok(fields) => fields,
            Err(response) => return response,
        };
        let make_stale = creating
            || input.get("key").is_some_and(|v| !v.is_null())
            || input.get("secret").is_some_and(|v| !v.is_null())
            || input.get("value").is_some_and(|v| !v.is_null());
        let context = secret_context(self.name(), self.resource, self.generation);
        let sealed = if fields.secret {
            match fields.value {
                Some(value) => Some(auth_secrets::seal(env, self.grant.project, &context, PURPOSE, id, value)?),
                None => current.as_ref().and_then(|row| row.sealed.clone()),
            }
        } else {
            None
        };
        let created = prior["$createdAt"].as_str().unwrap_or(stamp);
        let new_model = json!({
            "$id":id,"$createdAt":created,"$updatedAt":stamp,"key":fields.key,
            "description":fields.description,"secret":fields.secret,
            // `Variable::filter()` nulls a secret value and `Response::output()`
            // then writes the rule default, `''`.
            "value":if fields.secret {Some("")} else {fields.value},"resourceId":self.resource,"resourceType":self.name()
        });
        let payload = new_model.to_string();

        let base = self.bindings();
        let data = [
            D1Type::Text(id),
            D1Type::Text(fields.key),
            D1Type::Text(fields.description),
            D1Type::Integer(i32::from(fields.secret)),
            fields.value.filter(|_| !fields.secret).map_or(D1Type::Null, D1Type::Text),
            sealed.as_deref().map_or(D1Type::Null, D1Type::Text),
            D1Type::Text(stamp),
        ];
        let statement = if let Some(current) = current {
            self.db.prepare(format!(
                "UPDATE platform_compute_variables AS target
                   SET key=?8,description=?9,secret=?10,value=?11,sealed=?12,updated_at=?13,revision=lower(hex(randomblob(16)))
                 WHERE {OWNER} AND id=?7 AND revision=?14 AND {GRANTED}
                   AND NOT EXISTS (SELECT 1 FROM platform_compute_variables other
                     WHERE (other.project_id,other.resource_kind,other.resource_id,other.resource_sequence,other.key)=(?1,?4,?5,?6,?8)
                       AND other.id<>?7)
                 RETURNING id"
            )).bind_refs(base.iter().chain(&data).chain([&D1Type::Text(&current.revision)]))?
        } else {
            self.db
                .prepare(format!(
                "INSERT INTO platform_compute_variables(project_id,resource_kind,resource_id,resource_sequence,id,key,
                                                        description,secret,value,sealed,created_at,updated_at)
                 SELECT ?1,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?13
                 WHERE {PARENT} AND {GRANTED}
                 ON CONFLICT DO NOTHING RETURNING id"
            ))
                .bind_refs(base.iter().chain(&data))?
        };
        let event = if creating { "create" } else { "update" };
        let results = self
            .db
            .batch(vec![statement, self.audit(id, event, &payload, stamp)?, self.refresh(make_stale, stamp)?])
            .await?;
        if !results[0].results::<Value>()?.is_empty() {
            return Ok(private_json(&render(new_model, format))?.with_status(if creating { 201 } else { 200 }));
        }
        let colliding = self
            .db
            .prepare(format!(
                "SELECT 1 AS present FROM platform_compute_variables WHERE {OWNER} AND id<>?7 AND key=?8 AND {GRANTED}"
            ))
            .bind_refs(base.iter().chain(&data[..2]))?
            .first::<u8>(Some("present"))
            .await?;
        if colliding.is_some() {
            return duplicate();
        }
        self.failed(id, creating).await
    }

    fn audit(&self, id: &str, action: &str, payload: &str, stamp: &str) -> Result<worker::d1::D1PreparedStatement> {
        let event = format!("variables.{id}.{action}");
        let (audit, resource) = if self.kind.is_none() {
            (format!("project.variable.{action}"), format!("project.variable/{id}"))
        } else {
            (format!("variable.{action}"), format!("{}/{}", self.name(), self.resource))
        };
        self.db
            .prepare(
                "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
             SELECT ?1,?2,?3,?4,?5,?6,?7 WHERE changes()=1",
            )
            .bind_refs(
                [self.grant.project, self.grant.actor, &event, &audit, &resource, payload, stamp]
                    .map(D1Type::Text)
                    .iter(),
            )
    }

    fn refresh(&self, stale: bool, stamp: &str) -> Result<worker::d1::D1PreparedStatement> {
        if self.kind.is_none() {
            let function = serde_json::to_string(crate::compute_models::defaults("function"))?;
            let site = serde_json::to_string(crate::compute_models::defaults("site"))?;
            return self
                .db
                .prepare(
                    r#"UPDATE platform_compute_resources SET revision=lower(hex(randomblob(16))),
                   document=json_set(CASE WHEN document<>'{}' THEN document
                       WHEN kind='function' THEN json(?3) ELSE json(?4) END,
                       '$.live',json('false'),'$."$updatedAt"',?2)
                   WHERE project_id=?1 AND ?5=1 AND changes()=1"#,
                )
                .bind_refs(
                    [
                        D1Type::Text(self.grant.project),
                        D1Type::Text(stamp),
                        D1Type::Text(&function),
                        D1Type::Text(&site),
                        D1Type::Integer(i32::from(stale)),
                    ]
                    .iter(),
                );
        }
        let defaults = serde_json::to_string(crate::compute_models::defaults(self.name()))?;
        self.db.prepare(
            "UPDATE platform_compute_resources SET revision=lower(hex(randomblob(16))),
             document=json_set(CASE WHEN document='{}' THEN json(?7) ELSE document END,
                 '$.vars',json((SELECT json_group_array(json(response)) FROM (
                       SELECT response FROM platform_compute_variable_views
                       WHERE (project_id,resource_kind,resource_id,resource_sequence)=(?1,?2,?3,?4)
                       ORDER BY sequence
                 ))),'$.live',json(CASE WHEN ?5=1 OR coalesce(json_extract(document,'$.live'),1)=0 THEN 'false' ELSE 'true' END),
                 '$.\"$updatedAt\"',CASE WHEN ?5=1 THEN ?6 ELSE coalesce(json_extract(document,'$.\"$updatedAt\"'),'') END)
             WHERE (project_id,kind,id,source_sequence)=(?1,?2,?3,?4) AND changes()=1"
        ).bind_refs([
            D1Type::Text(self.grant.project),D1Type::Text(self.name()),D1Type::Text(self.resource),
            D1Type::Text(self.generation),D1Type::Integer(i32::from(stale)),D1Type::Text(stamp),D1Type::Text(&defaults)
        ].iter())
    }
}

struct Fields<'a> {
    key: &'a str,
    value: Option<&'a str>,
    description: &'a str,
    secret: bool,
}

fn fields<'a>(
    input: &'a Map<String, Value>,
    prior: &'a Value,
    creating: bool,
) -> std::result::Result<Fields<'a>, Result<Response>> {
    let provided = |name| input.get(name).filter(|value| !value.is_null());
    let key = match provided("key") {
        Some(value) => match value.as_str().filter(|key| valid_key(key)) {
            Some(key) => key,
            None => {
                return Err(invalid_parameter(
                    "key",
                    "Value must contain only letters, digits and underscores and must not start with a digit, and be at most 255 chars.",
                ));
            }
        },
        None => match prior["key"].as_str() {
            Some(key) => key,
            None => return Err(invalid_parameter("key", "A variable key is required")),
        },
    };
    let value = provided("value")
        .map(|value| {
            value
                .as_str()
                .filter(|value| value.chars().count() <= 8192)
                .ok_or_else(|| invalid_parameter("value", "Value must be a valid string and at most 8192 chars"))
        })
        .transpose()?;
    if creating && value.is_none() {
        return Err(invalid_parameter("value", "A variable value is required"));
    }
    let description = provided("description")
        .map(|value| {
            value
                .as_str()
                .filter(|value| value.chars().count() <= 1024)
                .ok_or_else(|| invalid_parameter("description", "Value must be a valid string and at most 1024 chars"))
        })
        .transpose()?;
    let secret = provided("secret")
        .map(|value| value.as_bool().ok_or_else(|| invalid_parameter("secret", "Value must be a valid boolean")))
        .transpose()?;
    if prior["secret"] == true && secret == Some(false) {
        return Err(http::error(
            400,
            "variable_cannot_unset_secret",
            "Secret variables cannot be marked as non-secret. Please re-create the variable if this is your intention.",
        ));
    }
    if !creating && provided("key").is_none() && value.is_none() && secret.is_none() && description.is_none() {
        return Err(http::error(400, "general_argument_invalid", "The request contains invalid arguments."));
    }
    Ok(Fields {
        key,
        description: description.or_else(|| prior["description"].as_str()).unwrap_or_default(),
        // A secret's rendered value is `''`, never the stored one: keep its seal.
        value: value.or_else(|| if prior["secret"] == true { None } else { prior["value"].as_str() }),
        secret: secret.or_else(|| prior["secret"].as_bool()).unwrap_or(true),
    })
}

fn valid_key(key: &str) -> bool {
    key.len() <= 255
        && key.as_bytes().first().is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
        && key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

fn render(mut document: Value, format: Format) -> Value {
    if let Some(fields) = document.as_object_mut() {
        if format.before((1, 7, 0)) {
            fields.remove("secret");
        }
        if format.before((1, 4, 0))
            && let Some(id) = fields.remove("resourceId")
        {
            fields.insert("functionId".to_owned(), id);
        }
    }
    document
}

fn missing() -> Result<Response> {
    http::error(404, "variable_not_found", "Variable with the requested ID could not be found.")
}

fn duplicate() -> Result<Response> {
    http::error(
        409,
        "variable_already_exists",
        "Variable with the same ID already exists in this project. Try again with a different ID.",
    )
}

fn secret_context(kind: &str, resource: &str, sequence: &str) -> String {
    format!("{kind}/{resource}/{sequence}")
}

#[derive(Deserialize)]
struct Binding {
    id: String,
    resource_kind: String,
    key: String,
    value: Option<String>,
    sealed: Option<String>,
}

pub(crate) async fn bindings(env: &Env, db: &D1Database, deployment: &Deployment<'_>) -> Result<Map<String, Value>> {
    let rows = db
        .prepare(
            "SELECT v.id,v.resource_kind,v.key,v.value,v.sealed FROM platform_compute_variables v
             WHERE v.project_id=?1 AND (
                 (v.resource_kind,v.resource_id,v.resource_sequence)=(?2,?3,?4)
                 OR (v.resource_kind='project' AND NOT EXISTS (
                     SELECT 1 FROM platform_compute_variables local
                     WHERE (local.project_id,local.resource_kind,local.resource_id,local.resource_sequence)=(?1,?2,?3,?4)
                       AND local.key COLLATE BINARY=v.key
                 ))
             ) AND EXISTS (
                 SELECT 1 FROM platform_compute_resources
                 WHERE (project_id,kind,id,source_sequence)=(?1,?2,?3,?4)
             )",
        )
        .bind_refs(
            [deployment.project, deployment.kind, deployment.resource, deployment.resource_sequence]
                .map(D1Type::Text)
                .iter(),
        )?
        .all()
        .await?
        .results::<Binding>()?;
    let context = secret_context(deployment.kind, deployment.resource, deployment.resource_sequence);
    rows.into_iter()
        .map(|row| {
            let value = match (row.value, row.sealed) {
                (Some(value), None) => value,
                (None, Some(sealed)) => {
                    let owner = if row.resource_kind == "project" { "project//" } else { &context };
                    auth_secrets::open(env, deployment.project, owner, PURPOSE, &row.id, &sealed)?
                }
                _ => return Err("An imported compute variable needs its value restored.".into()),
            };
            Ok((row.key, Value::String(value)))
        })
        .collect()
}
