use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{
    access::{self, Access, Denial, Scope},
    account::invalid_parameter,
    catalog_page::{self, Page},
    collections::{decode_id, invalid_id},
    database_queries::Catalog,
    databases::{Family, Grant},
    http, identifiers, permissions, project,
    records::writes::cascade,
    session::{self, SessionUser},
};

mod effects;
pub(crate) mod operations;
pub(crate) use effects::stage_empty_operation;
pub(crate) use effects::{
    BulkCreateRow, SnapshotAccess, StagedAction, StagedView, StagedWrite, snapshot, stage_bulk_create, stage_write,
};
pub(crate) use effects::{BulkUpsert, BulkUpsertRow, UnitUpsertSpec, stage_bulk_upsert};
pub(crate) use effects::{QUERY_PARAMETERS, QueryMutation, stage_query};

const NOW: &str = "CAST(unixepoch('subsec')*1000 AS INTEGER)";
const MAX_OPERATIONS: u32 = 100;
const TIMESTAMP: &str = "strftime('%Y-%m-%dT%H:%M:%fZ','now')";
const MODEL: &str = r#"json_object('$id',id,'$createdAt',created_at,'$updatedAt',updated_at,
    'status',status,'operations',operations,'expiresAt',strftime('%Y-%m-%dT%H:%M:%fZ',expires_at_ms/1000.0,'unixepoch'))"#;

pub struct Route<'a> {
    family: Family,
    id: Option<&'a str>,
    operations: bool,
}

#[derive(Deserialize)]
struct TransactionStatus {
    status: String,
    expired: u8,
    operations: u32,
    #[serde(default)]
    has_deferred: u8,
    #[serde(default)]
    has_operators: u8,
}

pub(crate) fn with_client(mut proof: Map<String, Value>, client: Option<&SessionUser>) -> Result<String> {
    if let Some(client) = client {
        proof.insert("client".to_owned(), json!({
            "user":client.user_id,"session":client.session_id,"digest":client.digest,"expiry":client.jwt_expires_at_ms
        }));
    }
    Ok(serde_json::to_string(&proof)?)
}

fn privileged(proof: &str) -> String {
    project::GRANTED
        .replace("?3", "json_extract(credential,'$.scopes')")
        .replace("?2", "credential")
        .replace("credential", proof)
}

fn active_client(proof: &str) -> String {
    let account = session::ACTIVE_ACCOUNT
        .replace("?2", "json_extract(credential,'$.client.user')")
        .replace("?3", "json_extract(credential,'$.client.session')")
        .replace("?4", "json_extract(credential,'$.client.digest')")
        .replace("?5", NOW)
        .replace("?6", "json_extract(credential,'$.client.expiry')")
        .replace("credential", proof);
    format!("EXISTS ({account})")
}

fn owned(proof: &str, row: &str) -> String {
    let privileged = privileged(proof);
    let active = active_client(proof);
    format!(
        "(coalesce({row}.operation_batch_token,'')=coalesce(json_extract({proof},'$.operationBatch'),'')
        AND ({privileged} OR ({row}.owner_id=json_extract({proof},'$.client.user') AND {active})))"
    )
}

fn scope(family: Family, method: Method) -> Scope {
    if family == Family::Legacy && method == Method::Get {
        Scope::RowsRead
    } else {
        family.record_scope(method != Method::Get)
    }
}

impl<'a> Route<'a> {
    pub fn lookup(path: &'a str, method: Method) -> Option<Self> {
        let mut parts = path.strip_prefix("/v1/")?.split('/');
        let family = Family::from_namespace(parts.next()?)?;
        if parts.next()? != "transactions" {
            return None;
        }
        let id = parts.next();
        if id == Some("") {
            return None;
        }
        let operations = match parts.next() {
            None => false,
            Some("operations") if id.is_some() && method == Method::Post && parts.next().is_none() => true,
            _ => return None,
        };
        match (method, id) {
            (Method::Post, None) | (Method::Get, _) | (Method::Patch | Method::Delete, Some(_)) => {
                Some(Self { family, id, operations })
            }
            (Method::Post, Some(_)) if operations => Some(Self { family, id, operations }),
            _ => None,
        }
    }

    pub async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        let db = env.d1("PLATFORM")?;
        let scope = scope(self.family, request.method());
        let project = access::request_project(request)?;
        let (proof, actor, roles) = if access::admin_mode(request, &project)? {
            let grant = match Grant::authenticate(request, env, &db, scope).await? {
                Ok(grant) => grant,
                Err(denial) => return denial.response(),
            };
            let mut proof: Map<String, Value> = serde_json::from_str(&grant.proof)?;
            proof.insert("scopes".to_owned(), serde_json::from_str(&grant.scopes)?);
            (with_client(proof, None)?, grant.actor, Vec::new())
        } else {
            let (client, key) = match access::require_project(request, env, scope, &project).await? {
                Access::Granted { session, key_digest, .. } => (session, key_digest),
                Access::Denied(denial) => return denial.response(),
            };
            let mut proof = Map::new();
            if let Some(key) = key {
                proof.insert("key".to_owned(), Value::String(key));
                proof.insert("scopes".to_owned(), json!(scope.names()));
            } else if client.is_none() {
                proof.insert("guest".to_owned(), Value::Bool(true));
            }
            let actor = client.as_ref().map_or_else(String::new, |user| user.user_id.clone());
            let roles = permissions::caller_roles(client.as_ref())?;
            (with_client(proof, client.as_ref())?, actor, roles)
        };
        let base = [project.as_str(), proof.as_str()];
        let gate = owned("?2", "t");
        let families = self.family.allowed_types();
        let selection =
            format!("t.project_id=?1 AND coalesce(nullif(t.database_type,''),'legacy') IN {families} AND {gate}");
        if request.method() == Method::Post && !self.operations {
            return self.create(request, &db, base, &actor).await;
        }
        let Some(raw_id) = self.id else {
            let source = format!(
                "SELECT t.id AS cursor_key,t.rowid AS sequence,{MODEL} AS response,1 AS eligible
                 FROM platform_transactions t WHERE {selection}"
            );
            return match catalog_page::read(request, &db, Catalog::Transactions, &source, &base, "Transaction").await? {
                Page::Rows { total, documents } => {
                    http::json_response(&json!({"total":total,"transactions":documents}))
                }
                Page::Rejected(response) => Ok(response),
            };
        };
        let Some(id) = decode_id(raw_id) else { return invalid_id("transactionId") };
        let args = [base[0], base[1], id.as_ref()];
        if self.operations {
            return operations::append(request, env, &db, args, &selection, &roles, &actor, self.family).await;
        }
        let bindings = args.map(D1Type::Text);
        match request.method() {
            Method::Get => {
                let value = db
                    .prepare(format!(
                        "SELECT {MODEL} AS response FROM platform_transactions t WHERE {selection} AND t.id=?3"
                    ))
                    .bind_refs(bindings.iter())?
                    .first::<String>(Some("response"))
                    .await?;
                wire(value, &id)
            }
            Method::Delete => {
                let deleted = db
                    .prepare(format!(
                        "DELETE FROM platform_transactions AS t WHERE {selection} AND t.id=?3 RETURNING id"
                    ))
                    .bind_refs(bindings.iter())?
                    .first::<String>(Some("id"))
                    .await?;
                if deleted.is_none() {
                    return missing(&id);
                }
                Ok(Response::empty()?.with_status(204))
            }
            Method::Patch => {
                // Utopia resolves a param from the body and then from the query string, so a
                // caller may commit with either.
                let query: Vec<(String, String)> =
                    request.url()?.query_pairs().map(|(key, value)| (key.into_owned(), value.into_owned())).collect();
                let body = match read_body(request).await? {
                    Ok(body) => body,
                    Err(response) => return Ok(response),
                };
                let (Some(commit), Some(rollback)) = (flag(&body, &query, "commit"), flag(&body, &query, "rollback"))
                else {
                    return http::error(400, "general_argument_invalid", "Commit and rollback must be booleans.");
                };
                match (commit, rollback) {
                    (true, true) => {
                        http::error(400, "general_bad_request", "Cannot commit and rollback at the same time")
                    }
                    (false, false) => http::error(400, "general_bad_request", "Either commit or rollback must be true"),
                    (true, false) => effects::commit(&db, &env, args, &selection, &actor, &roles, self.family).await,
                    (false, true) => rollback_transaction(&db, args, &selection).await,
                }
            }
            _ => http::route_not_found(),
        }
    }

    async fn create(&self, request: &mut Request, db: &D1Database, args: [&str; 2], actor: &str) -> Result<Response> {
        let body = match read_body(request).await? {
            Ok(body) => body,
            Err(response) => return Ok(response),
        };
        let ttl = match body.get("ttl") {
            None => request
                .url()?
                .query_pairs()
                .find(|(key, _)| key == "ttl")
                .map_or(Some(300), |(_, value)| value.parse::<i32>().ok()),
            Some(value) => value.as_i64().and_then(|value| i32::try_from(value).ok()),
        };
        let Some(ttl) = ttl.filter(|ttl| (60..=3600).contains(ttl)) else {
            return invalid_parameter("ttl", "Value must be a valid range between 60 and 3600");
        };
        let id = identifiers::unique()?;
        let allowed = privileged("?2");
        let client = active_client("?2");
        let result = db.prepare(format!(
            "INSERT INTO platform_transactions (project_id,id,database_type,owner_id,status,created_at,updated_at,expires_at_ms)
             SELECT ?1,?3,?4,nullif(?5,''),'pending',{TIMESTAMP},{TIMESTAMP},{NOW}+?6*1000
             WHERE {allowed} OR {client} OR json_extract(?2,'$.guest')=1
             RETURNING {MODEL} AS response"
        )).bind_refs([args[0],args[1],id.as_str(),self.family.name(),actor].map(D1Type::Text).iter().chain([&D1Type::Integer(ttl)]))?
            .first::<String>(Some("response")).await?;
        let Some(result) = result else { return Denial::Unauthorized.response() };
        Ok(http::json_response(&serde_json::from_str::<Value>(&result)?)?.with_status(201))
    }
}

async fn rollback_transaction(db: &D1Database, args: [&str; 3], selection: &str) -> Result<Response> {
    let token = identifiers::mutation_token()?;
    let bindings = args.map(D1Type::Text);
    let transition = db
        .prepare(format!(
            "UPDATE platform_transactions AS t SET status='failed',updated_at={TIMESTAMP},finalization_token=?4
         WHERE {selection} AND t.id=?3 AND t.status='pending' AND t.expires_at_ms>={NOW} RETURNING {MODEL} AS response"
        ))
        .bind_refs(bindings.iter().chain([&D1Type::Text(&token)]))?;
    let cleanup = db
        .prepare(
            "DELETE FROM platform_transaction_operations WHERE project_id=?1 AND transaction_id=?3 AND EXISTS(
            SELECT 1 FROM platform_transactions WHERE project_id=?1 AND id=?3 AND finalization_token=?4)",
        )
        .bind_refs(bindings.iter().chain([&D1Type::Text(&token)]))?;
    let relations = db
        .prepare(
            "DELETE FROM platform_transaction_relations WHERE project_id=?1 AND transaction_id=?3 AND EXISTS(
            SELECT 1 FROM platform_transactions WHERE project_id=?1 AND id=?3 AND finalization_token=?4)",
        )
        .bind_refs(bindings.iter().chain([&D1Type::Text(&token)]))?;
    let nested = db
        .prepare(
            "DELETE FROM platform_transaction_nested_specs WHERE project_id=?1 AND transaction_id=?3 AND EXISTS(
            SELECT 1 FROM platform_transactions WHERE project_id=?1 AND id=?3 AND finalization_token=?4)",
        )
        .bind_refs(bindings.iter().chain([&D1Type::Text(&token)]))?;
    let delete_plan =
        db.prepare(cascade::cleanup_rollback()).bind_refs(bindings.iter().chain([&D1Type::Text(&token)]))?;
    let batch =
        db.batch(vec![status_query(db, args, selection)?, transition, cleanup, relations, nested, delete_plan]).await?;
    let [old, new, ..] = batch.as_slice() else {
        return Err(worker::Error::RustError("invalid rollback result".into()));
    };
    if let Some(error) = state_error(old.results::<TransactionStatus>()?.first(), args[2])? {
        return Ok(error);
    }
    let value = new.results::<Value>()?.pop().and_then(|value| value["response"].as_str().map(str::to_owned));
    wire(value, args[2])
}

fn status_query(db: &D1Database, args: [&str; 3], selection: &str) -> Result<worker::d1::D1PreparedStatement> {
    db.prepare(format!(
        "SELECT status,operations,expires_at_ms<{NOW} AS expired,EXISTS(
        SELECT 1 FROM platform_transaction_operations o WHERE (o.project_id,o.transaction_id)=(t.project_id,t.id)
          AND o.action IN ('query_update','query_delete','bulk_upsert')) AS has_deferred,
        EXISTS(SELECT 1 FROM platform_transaction_operations o WHERE (o.project_id,o.transaction_id)=(t.project_id,t.id)
          AND o.operator_patch=1) AS has_operators
        FROM platform_transactions t WHERE {selection} AND t.id=?3"
    ))
    .bind_refs(args.map(D1Type::Text).iter())
}

fn state_error(state: Option<&TransactionStatus>, id: &str) -> Result<Option<Response>> {
    let Some(state) = state else { return missing(id).map(Some) };
    if state.status != "pending" {
        return http::error(400, "transaction_not_ready", "The transaction is not ready yet. Please try again later.")
            .map(Some);
    }
    if state.expired != 0 {
        return http::error(
            410,
            "transaction_expired",
            "The transaction has expired. Please create a new transaction and try again.",
        )
        .map(Some);
    }
    Ok(None)
}

fn missing(id: &str) -> Result<Response> {
    http::error(404, "transaction_not_found", &format!("Transaction with the requested ID '{id}' could not be found."))
}

fn wire(value: Option<String>, id: &str) -> Result<Response> {
    match value {
        Some(value) => http::json_response(&serde_json::from_str::<Value>(&value)?),
        None => missing(id),
    }
}

fn flag(body: &Map<String, Value>, query: &[(String, String)], name: &str) -> Option<bool> {
    if let Some(value) = body.get(name) {
        return value.as_bool();
    }
    match query.iter().rev().find(|(key, _)| key == name) {
        None => Some(false),
        Some((_, value)) => match value.as_str() {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        },
    }
}

async fn read_body(request: &mut Request) -> Result<std::result::Result<Map<String, Value>, Response>> {
    let text = request.text().await?;
    if text.trim().is_empty() {
        return Ok(Ok(Map::new()));
    }
    match serde_json::from_str(&text) {
        Ok(body) => Ok(Ok(body)),
        Err(_) => Ok(Err(http::error(400, "general_argument_invalid", "Invalid JSON object")?)),
    }
}

pub(crate) async fn readable(
    db: &D1Database,
    project: &str,
    proof: &str,
    id: &str,
    family: Family,
    is_privileged: bool,
) -> Result<Option<Response>> {
    let owner = owned("?2", "t");
    let families = family.allowed_types();
    let matches = db
        .prepare(format!(
            "SELECT coalesce(nullif(t.database_type,''),'legacy') IN {families} AS matches_family
         FROM platform_transactions t WHERE t.project_id=?1 AND t.id=?3 AND {owner}"
        ))
        .bind_refs([project, proof, id].map(D1Type::Text).iter())?
        .first::<u8>(Some("matches_family"))
        .await?;
    if matches == Some(0) || is_privileged && matches.is_none() {
        return missing(id).map(Some);
    }
    Ok(None)
}

pub(crate) fn staged_source(committed: &str, family: Family) -> String {
    let owner = owned("?5", "t");
    let families = family.allowed_types();
    let upsert_view = overlay("stored.response", "v.patch");
    format!(
        r#"
        WITH committed AS MATERIALIZED ({committed}),
        staged AS MATERIALIZED (
            SELECT o.record_id AS cursor_key,o.action,
                json_insert(json_patch(CASE WHEN v.patch IS NULL THEN o.payload
                    WHEN v.merge_committed=0 THEN v.patch ELSE {upsert_view} END,
                    coalesce(o.preview_patch,'{{}}')),
                    '$."$sequence"','','$."$createdAt"','','$."$updatedAt"','') AS response,
                coalesce(stored.sequence,coalesce(s.last_sequence,0)+o.position) AS sequence, 1 AS eligible
            FROM platform_transaction_operations o
            JOIN platform_transactions t ON (t.project_id,t.id)=(o.project_id,o.transaction_id)
            JOIN platform_collection_catalog c ON (c.project_id,c.database_id,c.id)=(o.project_id,o.database_id,o.collection_id)
            LEFT JOIN platform_record_sequences s ON (s.project_id,s.database_id,s.collection_id)=(o.project_id,o.database_id,o.collection_id)
            LEFT JOIN committed stored ON stored.cursor_key=o.record_id
            LEFT JOIN platform_transaction_views v ON (v.project_id,v.transaction_id,v.position)=(o.project_id,o.transaction_id,o.position)
            WHERE (o.project_id,o.database_id,o.collection_id,o.transaction_id)=(?1,?2,?3,?6)
                AND t.status='pending' AND {owner}
                AND coalesce(nullif(t.database_type,''),'legacy') IN {families}
                AND (coalesce(c.source_sequence,c.rowid) || ':' || c.schema_revision)=o.schema_revision
                AND o.action IN ('create','update','delete') AND o.resolution<>2 AND o.preview_hidden=0
                AND json_type(o.numeric_error,'$.MissingRecord') IS NULL
                AND NOT EXISTS (SELECT 1 FROM platform_transaction_operations successor
                    WHERE (successor.project_id,successor.transaction_id,successor.database_id,successor.collection_id,successor.record_id)=
                      (o.project_id,o.transaction_id,o.database_id,o.collection_id,o.record_id) AND successor.position>o.position
                      AND successor.resolution<>2 AND successor.preview_hidden=0
                      AND json_type(successor.numeric_error,'$.MissingRecord') IS NULL)
                AND (o.action='delete' OR stored.cursor_key IS NOT NULL OR v.patch IS NOT NULL
                  OR EXISTS(SELECT 1 FROM platform_transaction_operations origin
                    WHERE (origin.project_id,origin.transaction_id,origin.database_id,origin.collection_id,origin.record_id)=
                      (o.project_id,o.transaction_id,o.database_id,o.collection_id,o.record_id) AND origin.action='create'
                      AND NOT EXISTS(SELECT 1 FROM platform_transaction_operations deleted
                        WHERE (deleted.project_id,deleted.transaction_id,deleted.database_id,deleted.collection_id,deleted.record_id)=
                          (o.project_id,o.transaction_id,o.database_id,o.collection_id,o.record_id)
                          AND deleted.action='delete' AND deleted.position>origin.position AND deleted.position<o.position)))
        )
        SELECT cursor_key,response,sequence,eligible FROM staged WHERE action IN ('create','update')
        UNION ALL
        SELECT cursor_key,response,sequence,eligible FROM committed
        WHERE NOT EXISTS (SELECT 1 FROM staged WHERE staged.cursor_key=committed.cursor_key)
    "#
    )
}

// Like Document::setAttribute, replaces whole fields and keeps explicit JSON nulls.
pub(crate) fn overlay(stored: &str, patch: &str) -> String {
    format!(
        "(SELECT json_group_object(key,json(value)) FROM (
            SELECT original.key,{stored} -> original.fullkey AS value FROM json_each({stored}) original
            WHERE NOT EXISTS(SELECT 1 FROM json_each({patch}) replacement WHERE replacement.key=original.key)
            UNION ALL
            SELECT replacement.key,{patch} -> replacement.fullkey FROM json_each({patch}) replacement
        ))"
    )
}
