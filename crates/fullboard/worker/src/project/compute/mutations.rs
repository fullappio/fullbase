use serde::Deserialize;
use serde_json::{Map, Value};
use worker::{
    Date, Env, Request, Response, Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
};

use super::{GRANTED, Grant, private_json, resource_missing};
use crate::{
    account::{input_with_limit, invalid_parameter, iso},
    collections::decode_id,
    compute_catalog::Kind,
    compute_models, databases, http, identifiers,
};

mod fields;

const CURRENT: &str = "SELECT document FROM platform_compute_resources WHERE project_id=?1 AND kind=?4 AND id=?5";
// A scoped key can leave existing grants in place after its own permissions have changed.
const MAY_ASSIGN: &str = r#"(json_extract(?2,'$.key') IS NULL OR NOT EXISTS (
    SELECT value FROM json_each(?6,'$.scopes')
    EXCEPT SELECT s.value FROM platform_project_keys k JOIN json_each(k.scopes) s
        WHERE k.project_id=?1 AND k.secret_digest=json_extract(?2,'$.key')
    EXCEPT SELECT value FROM json_each((
        SELECT document FROM platform_compute_resources WHERE project_id=?1 AND kind=?4 AND id=?5
    ),'$.scopes')
))"#;

#[derive(Deserialize)]
struct Resource {
    revision: String,
    document: String,
    active_deployment_id: String,
    enabled: u8,
    execute_roles: String,
    request_timeout_seconds: u32,
}

impl Resource {
    fn model(&self, kind: Kind, id: &str) -> Result<Map<String, Value>> {
        let mut model = compute_models::defaults(kind.name()).clone();
        model.extend(serde_json::from_str::<Map<String, Value>>(&self.document)?);
        model.insert("$id".to_owned(), id.into());
        model.insert("deploymentId".to_owned(), self.active_deployment_id.as_str().into());
        model.insert("enabled".to_owned(), (self.enabled == 1).into());
        if kind == Kind::Function {
            model.insert("execute".to_owned(), serde_json::from_str(&self.execute_roles)?);
        }
        if self.document == "{}" {
            model.insert("timeout".to_owned(), self.request_timeout_seconds.into());
        }
        Ok(model)
    }
}

struct Mutation<'a> {
    db: &'a D1Database,
    grant: &'a Grant<'a>,
    kind: Kind,
    id: &'a str,
    scopes: &'a str,
}

impl Mutation<'_> {
    fn bindings(&self) -> [D1Type<'_>; 5] {
        [self.grant.project, self.grant.proof, self.scopes, self.kind.name(), self.id].map(D1Type::Text)
    }

    async fn load(&self) -> Result<Option<Resource>> {
        self.db
            .prepare(format!(
                "SELECT revision,document,active_deployment_id,enabled,execute_roles,request_timeout_seconds
             FROM platform_compute_resources WHERE project_id=?1 AND kind=?4 AND id=?5 AND {GRANTED}"
            ))
            .bind_refs(self.bindings().iter())?
            .first(None)
            .await
    }

    fn audit(&self, action: &str, payload: &str, stamp: &str) -> Result<D1PreparedStatement> {
        let kind = self.kind.name();
        let id = self.id;
        let event = format!("{kind}s.{id}.{action}");
        let audit_kind = if self.kind == Kind::Site && action == "update" { "sites" } else { kind };
        let audit = format!("{audit_kind}.{action}");
        let resource = format!("{kind}/{id}");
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

    async fn missing(&self) -> Result<Response> {
        if self.grant.read(self.db).await?.is_none() {
            return self.grant.denied(self.db).await;
        }
        resource_missing(self.kind)
    }
}

pub(super) async fn write(
    request: &mut Request,
    env: &Env,
    db: &D1Database,
    grant: &Grant<'_>,
    kind: Kind,
    parameter: &str,
    raw: Option<&str>,
    scopes: &str,
) -> Result<Response> {
    let input = match input_with_limit::<Map<String, Value>>(request, 262_144).await? {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    let creating = raw.is_none();
    let id = match raw {
        Some(raw) => decode_id(raw).map(|id| id.into_owned()),
        None => match input.get(parameter).and_then(Value::as_str) {
            Some("unique()") => Some(identifiers::unique()?),
            Some(id) if databases::valid_id(id) => Some(id.to_owned()),
            _ => None,
        },
    };
    let Some(id) = id else {
        return invalid_parameter(parameter, "Value is not a valid identifier");
    };

    let mutation = Mutation { db, grant, kind, id: &id, scopes };
    let current = if creating {
        None
    } else {
        let Some(resource) = mutation.load().await? else {
            return mutation.missing().await;
        };
        Some(resource)
    };
    let previous = current.as_ref().map(|row| row.model(kind, &id)).transpose()?;
    let plan = project_plan(env, db, grant).await?;
    let mut document = match fields::apply(env, kind, &input, previous.as_ref(), &plan) {
        Ok(document) => document,
        Err(error) => return error.response(),
    };
    let stamp = iso(Date::now().as_millis() as i64)?;
    document.insert("$id".to_owned(), id.as_str().into());
    document.insert("$updatedAt".to_owned(), stamp.as_str().into());
    if creating {
        document.insert("$createdAt".to_owned(), stamp.as_str().into());
    }
    let stored = serde_json::to_string(&document)?;
    let response = public_model(document);
    let payload = response.to_string();
    let base = mutation.bindings();
    let stored_value = D1Type::Text(&stored);
    let args = || base.iter().chain([&stored_value]);
    let statements;
    let write_index;
    if let Some(current) = current {
        let update = db
            .prepare(format!(
                r#"UPDATE platform_compute_resources SET document=?6,
               enabled=json_extract(?6,'$.enabled'),request_timeout_seconds=json_extract(?6,'$.timeout'),
               execute_roles=coalesce(json_extract(?6,'$.execute'),'[]'),revision=lower(hex(randomblob(16)))
               WHERE project_id=?1 AND kind=?4 AND id=?5 AND revision=?7 AND {GRANTED} AND {MAY_ASSIGN}
               RETURNING id"#
            ))
            .bind_refs(args().chain([&D1Type::Text(&current.revision)]))?;
        statements = vec![update, mutation.audit("update", &payload, &stamp)?];
        write_index = 0;
    } else {
        let allocate = db
            .prepare(format!(
                r#"INSERT INTO platform_compute_sequences(project_id,kind,last_sequence)
               SELECT ?1,?4,coalesce((SELECT max(CAST(source_sequence AS INTEGER))
                   FROM platform_compute_resources WHERE project_id=?1 AND kind=?4
                   AND source_sequence NOT GLOB '*[^0-9]*'),0)+1
               WHERE {GRANTED} AND {MAY_ASSIGN} AND NOT EXISTS ({CURRENT})
               ON CONFLICT(project_id,kind) DO UPDATE SET
                   last_sequence=max(platform_compute_sequences.last_sequence+1,excluded.last_sequence)"#
            ))
            .bind_refs(args())?;
        let insert = db
            .prepare(format!(
                r#"INSERT INTO platform_compute_resources(
                project_id,kind,id,source_sequence,enabled,request_timeout_seconds,execute_roles,document)
               SELECT ?1,?4,?5,CAST(last_sequence AS TEXT),json_extract(?6,'$.enabled'),
                   json_extract(?6,'$.timeout'),coalesce(json_extract(?6,'$.execute'),'[]'),?6
               FROM platform_compute_sequences WHERE project_id=?1 AND kind=?4 AND changes()=1
               ON CONFLICT(project_id,kind,id) DO NOTHING RETURNING id"#
            ))
            .bind_refs(args())?;
        statements = vec![allocate, insert, mutation.audit("create", &payload, &stamp)?];
        write_index = 1;
    }
    let result = db.batch(statements).await?;
    if !result[write_index].results::<Value>()?.is_empty() {
        return Ok(private_json(&response)?.with_status(if creating { 201 } else { 200 }));
    }
    if grant.read(db).await?.is_none() {
        return grant.denied(db).await;
    }
    let allowed = db
        .prepare(format!("SELECT 1 AS allowed WHERE {GRANTED} AND {MAY_ASSIGN}"))
        .bind_refs(args())?
        .first::<u8>(Some("allowed"))
        .await?;
    if allowed.is_none() {
        return http::error(401, "general_unauthorized_scope", "An API key cannot grant scopes it does not hold.");
    }
    if creating {
        let (ty, label) = match kind {
            Kind::Function => ("function_already_exists", "Function"),
            Kind::Site => ("site_already_exists", "Site"),
        };
        return http::error(
            409,
            ty,
            &format!(
                "{label} with the requested ID already exists. Try again with a different ID or use ID.unique() to generate a unique ID."
            ),
        );
    }
    if mutation.load().await?.is_none() {
        return mutation.missing().await;
    }
    http::error(409, "general_conflict", "The resource changed while applying the update.")
}

async fn project_plan(env: &Env, db: &D1Database, grant: &Grant<'_>) -> Result<Value> {
    let metadata = db
        .prepare("SELECT project_metadata FROM platform_projects WHERE id=?1")
        .bind_refs([&D1Type::Text(grant.project)])?
        .first::<String>(Some("project_metadata"))
        .await?
        .unwrap_or_default();
    Ok(super::descriptors::plan(env, &metadata))
}

pub(super) async fn delete(db: &D1Database, grant: &Grant<'_>, kind: Kind, id: &str, scopes: &str) -> Result<Response> {
    let mutation = Mutation { db, grant, kind, id, scopes };
    let Some(resource) = mutation.load().await? else {
        return mutation.missing().await;
    };
    let payload = public_model(resource.model(kind, id)?).to_string();
    let stamp = iso(Date::now().as_millis() as i64)?;
    let delete = db
        .prepare(format!(
            "DELETE FROM platform_compute_resources WHERE project_id=?1 AND kind=?4 AND id=?5
         AND revision=?6 AND {GRANTED} RETURNING id"
        ))
        .bind_refs(mutation.bindings().iter().chain([&D1Type::Text(&resource.revision)]))?;
    let result = db.batch(vec![delete, mutation.audit("delete", &payload, &stamp)?]).await?;
    if !result[0].results::<Value>()?.is_empty() {
        return Ok(Response::empty()?.with_status(204));
    }
    if mutation.load().await?.is_none() {
        return mutation.missing().await;
    }
    http::error(409, "general_conflict", "The resource changed while applying the deletion.")
}

fn public_model(mut document: Map<String, Value>) -> Value {
    for field in ["scheduleNext", "schedulePrevious"] {
        document.remove(field);
    }
    Value::Object(document)
}
