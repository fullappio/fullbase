use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{
    access::{self, Access, Denial},
    account::input_with_limit,
    catalog_page::{self, Page},
    collections::{collection_missing, database_missing, decode_id, invalid_id},
    database_queries::{Catalog, RecordColumn},
    databases::{Family, Grant, valid_id},
    http,
    permissions::{caller_roles, format as permission},
    project, transactions,
};

pub(crate) mod numbers;
pub(crate) mod schema;
pub(crate) mod writes;
pub(crate) use writes::stage_operation;
pub(crate) use writes::{OperatorQuery, OperatorUpsert, resolve_operator_patch};
pub(crate) use writes::{create_target, same_schema, same_unique_values};

pub(crate) async fn prune_filtered_operators(db: &worker::d1::D1Database) -> Result<()> {
    writes::prune_filtered_operators(db).await
}

pub struct Route<'a> {
    database: &'a str,
    collection: &'a str,
    record: Option<&'a str>,
    number: Option<(&'a str, numbers::Direction)>,
    family: Family,
}

#[derive(Deserialize)]
struct Parent {
    db_enabled: u8,
    collection_enabled: Option<u8>,
    record_security: Option<u8>,
    collection_granted: u8,
}

#[derive(Deserialize)]
struct Column {
    definition: String,
}

#[derive(Deserialize)]
struct Deletion {
    found: u8,
    granted: u8,
    has_relationships: u8,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct QueryBody {
    queries: Option<Vec<String>>,
    transaction_id: Option<String>,
    total: Option<bool>,
    ttl: Option<u32>,
}

// Keep ACLs in this source so the same visibility rules cover returned
// records, aggregates for pagination, and cursor lookups.
fn record_event_namespace(family: Family) -> &'static str {
    match family {
        Family::Legacy | Family::Tables => "databases",
        Family::Documents | Family::Vectors => family.name(),
    }
}

pub(crate) fn records(family: Family) -> String {
    let types = family.allowed_types();
    let authorized = privileged_gate();
    format!(
        r#"
    SELECT r.id AS cursor_key, r.response, coalesce(r.source_sequence, r.rowid) AS sequence, 1 AS eligible
    FROM platform_data_records r
    JOIN platform_collection_catalog c
      ON c.project_id = r.project_id AND c.database_id = r.database_id AND c.id = r.collection_id
    JOIN platform_database_catalog d
      ON d.project_id = r.project_id AND d.id = r.database_id
    WHERE r.project_id = ?1 AND r.database_id = ?2 AND r.collection_id = ?3
      AND d.type IN {types}
      AND ({authorized} OR (json_extract(?5, '$.scopes') IS NULL
        AND json_extract(d.response, '$.enabled') AND json_extract(c.response, '$.enabled') AND (
        EXISTS (SELECT 1 FROM json_each(c.response, '$."$permissions"') p JOIN json_each(?4) a ON a.value = p.value)
        OR (json_extract(c.response, '$.documentSecurity') AND
          EXISTS (SELECT 1 FROM json_each(r.response, '$."$permissions"') p JOIN json_each(?4) a ON a.value = p.value))
      )))
"#
    )
}

fn privileged_gate() -> String {
    project::GRANTED.replace("?3", "json_extract(?5, '$.scopes')").replace("?2", "?5")
}

pub(crate) const RELATIONSHIPS: &str = "SELECT 1 FROM platform_collection_schema
    WHERE project_id = ?1 AND database_id = ?2 AND kind = 'attribute'
      AND json_extract(definition, '$.type') = 'relationship'
      AND (collection_id = ?3 OR json_extract(definition, '$.relatedCollection') = ?3)";

impl<'a> Route<'a> {
    fn tables(&self) -> bool {
        self.family == Family::Tables
    }

    pub fn lookup(path: &'a str) -> Option<Self> {
        let mut segments = path.strip_prefix("/v1/")?.split('/');
        let family = Family::from_namespace(segments.next()?)?;
        let child = if family == Family::Tables { "rows" } else { "documents" };
        let database = segments.next().filter(|part| !part.is_empty())?;
        if segments.next()? != family.collection_segment() {
            return None;
        }
        let collection = segments.next().filter(|part| !part.is_empty())?;
        if segments.next()? != child {
            return None;
        }
        let record = segments.next();
        if record == Some("") {
            return None;
        }
        let number = if let Some(field) = segments.next() {
            if field.is_empty() || family == Family::Vectors {
                return None;
            }
            let direction = match segments.next()? {
                "increment" => numbers::Direction::Increment,
                "decrement" => numbers::Direction::Decrement,
                _ => return None,
            };
            if segments.next().is_some() {
                return None;
            }
            Some((field, direction))
        } else {
            None
        };
        Some(Self { database, collection, record, number, family })
    }

    pub fn supports(&self, method: Method) -> bool {
        if self.number.is_some() {
            return method == Method::Patch;
        }
        match method {
            Method::Get => true,
            Method::Patch | Method::Delete | Method::Put => true,
            Method::Post => self.record.is_none() || self.record == Some("query"),
            _ => false,
        }
    }

    pub async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        let query_post = request.method() == Method::Post && self.record == Some("query");
        let action = match request.method() {
            Method::Delete => "delete",
            Method::Post if !query_post => "create",
            Method::Patch | Method::Put => "update",
            _ => "read",
        };
        let scope = self.family.record_scope(action != "read");
        let (parent_parameter, record_parameter, entity, group, not_found) = if self.tables() {
            ("tableId", "rowId", "Row", "rows", "row_not_found")
        } else {
            ("collectionId", "documentId", "Document", "documents", "document_not_found")
        };
        let db = env.d1("PLATFORM")?;
        let project = access::request_project(request)?;
        let (session, privilege, console_actor) = if access::admin_mode(request, &project)? {
            let grant = match Grant::authenticate(request, env, &db, scope).await? {
                Ok(grant) => grant,
                Err(denial) => return denial.response(),
            };
            let mut proof: Map<String, Value> = serde_json::from_str(&grant.proof)?;
            proof.insert("scopes".to_owned(), serde_json::from_str(&grant.scopes)?);
            (None, Some(serde_json::to_string(&proof)?), Some(grant.actor))
        } else {
            match access::require_project(request, env, scope, &project).await? {
                Access::Granted { session, key_digest, .. } => {
                    let proof = key_digest.map(|key| json!({"key":key,"scopes":scope.names()}).to_string());
                    (session, proof, None)
                }
                Access::Denied(denial) => return denial.response(),
            }
        };
        let privileged = privilege.is_some();
        let actor = console_actor.as_deref().or_else(|| session.as_ref().map(|user| user.user_id.as_str()));
        let Some(database) = decode_id(self.database) else {
            return invalid_id("databaseId");
        };
        let Some(collection) = decode_id(self.collection) else {
            return invalid_id(parent_parameter);
        };
        let record = if query_post { None } else { self.record };
        let id = record.and_then(decode_id);
        if record.is_some() && id.is_none() {
            return invalid_id(record_parameter);
        }
        let bulk = id.is_none() && matches!(request.method(), Method::Patch | Method::Delete | Method::Put);
        if bulk && !privileged {
            return http::error(
                401,
                "general_unauthorized_scope",
                "The current user is not authorized to perform the requested action.",
            );
        }

        let roles = caller_roles(session.as_ref())?;
        let permissions: Vec<_> = roles.iter().map(|role| permission(action, role)).collect();
        let permissions = serde_json::to_string(&permissions)?;
        let fixed = [project.as_str(), &database, &collection, &permissions, privilege.as_deref().unwrap_or("{}")];
        let parent = parent(&db, &fixed[..4], self.family).await?;
        let Some(parent) = parent.filter(|parent| privileged || parent.db_enabled != 0) else {
            return database_missing(&database);
        };
        let Some(enabled) = parent.collection_enabled else {
            return collection_missing(self.tables(), &collection);
        };
        if enabled == 0 && !privileged {
            return collection_missing(self.tables(), &collection);
        }
        let missing_record = |id: &str| {
            http::error(404, not_found, &format!("{entity} with the requested ID '{id}' could not be found."))
        };
        if action != "read" {
            let target = writes::Target {
                db: &db,
                args: fixed,
                roles: &roles,
                actor,
                session: session.as_ref(),
                family: self.family,
                privileged,
                collection_granted: parent.collection_granted != 0,
            };
            if let Some((field, direction)) = self.number
                && let Some(id) = &id
            {
                let Some(field) = decode_id(field) else {
                    return invalid_id(if self.tables() { "column" } else { "attribute" });
                };
                return target.change_number(request, id, &field, direction).await;
            }
            if bulk && request.method() != Method::Put {
                return target.bulk_mutate(request, env, action).await;
            }
            if action == "delete"
                && let Some(id) = &id
            {
                let transaction = match delete_transaction(request).await? {
                    Ok(transaction) => transaction,
                    Err(response) => return Ok(response),
                };
                if let Some(transaction) = transaction {
                    return target.staged_delete(&transaction, id).await;
                }
                return match self.delete(&db, fixed, id, actor.unwrap_or("")).await? {
                    Some(response) => Ok(response),
                    None => missing_record(id),
                };
            }
            return target.respond(request, env, id.as_deref()).await;
        }
        if id.is_none() && !privileged && parent.record_security != Some(1) && parent.collection_granted == 0 {
            return Denial::Unauthorized.response();
        }
        let normalized;
        let request = if query_post {
            let body = match input_with_limit::<QueryBody>(request, 512_000).await? {
                Ok(body) => body,
                Err(response) => return Ok(response),
            };
            let mut url = request.url()?;
            url.set_query(None);
            {
                let mut params = url.query_pairs_mut();
                for query in body.queries.unwrap_or_default() {
                    params.append_pair("queries[]", &query);
                }
                if let Some(transaction) = &body.transaction_id {
                    params.append_pair("transactionId", transaction);
                }
                if let Some(ttl) = body.ttl {
                    params.append_pair("ttl", &ttl.to_string());
                }
                if let Some(total) = body.total {
                    params.append_pair("total", &total.to_string());
                }
            }
            normalized = Request::new(url.as_str(), Method::Get)?;
            &normalized
        } else {
            request
        };
        let mut transaction = None;
        for (name, value) in request.url()?.query_pairs() {
            if name == "transactionId" {
                if !valid_id(&value) {
                    return invalid_id("transactionId");
                }
                transaction = Some(value.into_owned());
                continue;
            }
            if name == "ttl" && id.is_none() {
                match value.parse::<u32>() {
                    Ok(0) => {}
                    Ok(1..=86400) => {
                        return http::error(501, "general_query_unsupported", "Cached lists have not been ported.");
                    }
                    _ => {
                        return http::error(
                            400,
                            "general_argument_invalid",
                            "Invalid `ttl` param: Value must be between 0 and 86400",
                        );
                    }
                }
            }
        }

        let columns = columns(&db, &fixed[..3]).await?;
        let catalog = Catalog::Records(&columns, self.family);
        let mut source = records(self.family);
        let mut bindings = fixed.to_vec();
        let transaction_proof;
        if let Some(transaction) = &transaction {
            transaction_proof = transactions::with_client(serde_json::from_str(fixed[4])?, session.as_ref())?;
            if let Some(response) =
                transactions::readable(&db, &project, &transaction_proof, transaction, self.family, privileged).await?
            {
                return Ok(response);
            }
            source = transactions::staged_source(&source, self.family);
            bindings[4] = &transaction_proof;
            bindings.push(transaction);
        }
        let staged = transaction.is_some();
        if let Some(id) = id {
            return match catalog_page::first(request, &db, catalog, &source, &bindings, &id).await? {
                Page::Rejected(response) => Ok(response),
                Page::Rows { mut documents, .. } => {
                    let Some(mut record) = documents.pop() else {
                        return missing_record(&id);
                    };
                    record_model(&mut record, &columns, self.tables(), staged);
                    populate_relations(&db, &project, &database, &collection, &columns, &mut record, staged).await?;
                    default_relations(&mut record, &columns);
                    let mut response = http::json_response(&record)?;
                    response.headers_mut().set("X-Debug-Operations", "1")?;
                    Ok(response)
                }
            };
        }

        match catalog_page::read(request, &db, catalog, &source, &bindings, entity).await? {
            Page::Rejected(response) => Ok(response),
            Page::Rows { total, mut documents } => {
                for record in &mut documents {
                    record_model(record, &columns, self.tables(), staged);
                    populate_relations(&db, &project, &database, &collection, &columns, record, staged).await?;
                    default_relations(record, &columns);
                }
                http::json_response(&json!({ "total": total, group: documents }))
            }
        }
    }

    async fn delete(
        &self,
        db: &D1Database,
        [project, database, collection, permissions, proof]: [&str; 5],
        id: &str,
        actor: &str,
    ) -> Result<Option<Response>> {
        let source = records(self.family);
        let (parents, records, parent, record) = if self.tables() {
            ("tables", "rows", "table", "row")
        } else {
            ("collections", "documents", "collection", "document")
        };
        let namespace = record_event_namespace(self.family);
        let event = format!("{namespace}.{database}.{parents}.{collection}.{records}.{id}.delete");
        let audit = format!("{record}.delete");
        let resource = format!("database/{database}/{parent}/{collection}/{record}/{id}");

        let record_key = "project_id = ?1 AND database_id = ?2 AND collection_id = ?3 AND id = ?6";
        let authorized = format!("SELECT response FROM ({source}) WHERE cursor_key = ?6");
        let args = [project, database, collection, permissions, proof, id].map(D1Type::Text);
        let state = db
            .prepare(format!(
                "SELECT EXISTS (SELECT 1 FROM platform_data_records WHERE {record_key}) AS found,
                        EXISTS ({authorized}) AS granted, EXISTS ({RELATIONSHIPS}) AS has_relationships"
            ))
            .bind_refs(args.iter())?;
        let log = db
            .prepare(format!(
                r#"INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
                   SELECT ?1, ?7, ?8, ?9, ?10,
                          CASE WHEN ?11 = 'row' THEN json_set(json_remove(response, '$."$collectionId"'), '$."$tableId"', ?3)
                               ELSE response END,
                          strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
                   FROM ({authorized}) WHERE NOT EXISTS ({RELATIONSHIPS})"#,
            ))
            .bind_refs(args.iter().chain(
                [&D1Type::Text(actor), &D1Type::Text(&event), &D1Type::Text(&audit), &D1Type::Text(&resource), &D1Type::Text(record)],
            ))?;
        let delete = db
            .prepare(format!(
                "DELETE FROM platform_data_records
                 WHERE {record_key} AND EXISTS ({authorized}) AND NOT EXISTS ({RELATIONSHIPS})"
            ))
            .bind_refs(args.iter())?;
        // A failed statement aborts the batch. Both mutations use the same
        // predicates and the outbox records the payload before deletion.
        let results = db.batch(vec![state, log, delete]).await?;
        let [state, _, _] = results.as_slice() else {
            return Err(worker::Error::RustError("unexpected record deletion result count".to_owned()));
        };
        let state = state
            .results::<Deletion>()?
            .pop()
            .ok_or_else(|| worker::Error::RustError("missing record deletion result".to_owned()))?;
        if state.found == 0 {
            return Ok(None);
        }
        if state.granted == 0 {
            return Ok(Some(Denial::Unauthorized.response()?));
        }
        if state.has_relationships != 0 {
            return Ok(Some(http::error(
                501,
                "general_query_unsupported",
                "Deletion with relationships has not been ported.",
            )?));
        }
        let mut response = Response::empty()?.with_status(204);
        response.headers_mut().set("X-Debug-Operations", "1")?;
        Ok(Some(response))
    }
}

async fn delete_transaction(request: &mut Request) -> Result<std::result::Result<Option<String>, Response>> {
    let mut transaction =
        request.url()?.query_pairs().find(|(name, _)| name == "transactionId").map(|(_, value)| value.into_owned());
    if request.inner().body().is_some() {
        let body = request.text().await?;
        let body = body.trim();
        if !body.is_empty() {
            let Ok(body) = serde_json::from_str::<Map<String, Value>>(body) else {
                return Ok(Err(http::error(400, "general_argument_invalid", "Invalid JSON object")?));
            };
            if let Some(value) = body.get("transactionId").filter(|value| !value.is_null()) {
                let Some(value) = value.as_str() else { return Ok(Err(invalid_id("transactionId")?)) };
                transaction = Some(value.to_owned());
            }
        }
    }
    if transaction.as_deref().is_some_and(|id| !valid_id(id)) {
        return Ok(Err(invalid_id("transactionId")?));
    }
    Ok(Ok(transaction))
}

async fn parent(db: &D1Database, args: &[&str], family: Family) -> Result<Option<Parent>> {
    let types = family.allowed_types();
    db.prepare(format!(
        r#"SELECT coalesce(json_extract(d.response, '$.enabled'), 0) AS db_enabled,
                  CASE WHEN c.id IS NOT NULL THEN coalesce(json_extract(c.response, '$.enabled'), 0) END AS collection_enabled,
                  json_extract(c.response, '$.documentSecurity') AS record_security,
                  EXISTS (SELECT 1 FROM json_each(c.response, '$."$permissions"') p
                          JOIN json_each(?4) a ON a.value = p.value) AS collection_granted
           FROM platform_database_catalog d
           LEFT JOIN platform_collection_catalog c ON c.project_id = d.project_id AND c.database_id = d.id AND c.id = ?3
           WHERE d.project_id = ?1 AND d.id = ?2 AND d.type IN {types}"#,
    ))
    .bind_refs(args.iter().copied().map(D1Type::Text).collect::<Vec<_>>().iter())?
    .first::<Parent>(None)
    .await
}

pub(crate) async fn columns(db: &D1Database, args: &[&str]) -> Result<Vec<RecordColumn>> {
    let rows = db
        .prepare(
            "SELECT definition FROM platform_collection_schema
             WHERE project_id = ?1 AND database_id = ?2 AND collection_id = ?3 AND kind = 'attribute'",
        )
        .bind_refs(args.iter().copied().map(D1Type::Text).collect::<Vec<_>>().iter())?
        .all()
        .await?
        .results::<Column>()?;

    Ok(rows.into_iter().map(|row| serde_json::from_str(&row.definition)).collect::<serde_json::Result<_>>()?)
}

#[derive(Deserialize)]
struct RelatedId {
    id: String,
}

async fn populate_relations(
    db: &D1Database,
    project: &str,
    database: &str,
    collection: &str,
    columns: &[RecordColumn],
    record: &mut Map<String, Value>,
    staged: bool,
) -> Result<()> {
    let Some(id) = record.get("$id").and_then(Value::as_str).map(str::to_owned) else { return Ok(()) };
    for column in columns
        .iter()
        .filter(|column| column.kind == "relationship" && column.relation_type.as_deref() == Some("manyToMany"))
    {
        // A pending view already carries the relation value staged for this record.
        // Recomposing it from the committed junction would leak the previous links;
        // a key present in the source (even null) stays authoritative.
        if staged && record.contains_key(&column.key) {
            continue;
        }
        let (sql, args) = if column.side.as_deref() == Some("parent") {
            (
                "SELECT child_id AS id FROM platform_record_relations
                 WHERE project_id=?1 AND database_id=?2 AND parent_collection_id=?3
                   AND parent_key=?4 AND parent_id=?5 ORDER BY child_id",
                [project, database, collection, column.key.as_str(), &id],
            )
        } else {
            (
                "SELECT parent_id AS id FROM platform_record_relations
                 WHERE project_id=?1 AND database_id=?2 AND child_collection_id=?3
                   AND child_key=?4 AND child_id=?5 ORDER BY parent_id",
                [project, database, collection, column.key.as_str(), &id],
            )
        };
        let rows = db.prepare(sql).bind_refs(args.map(D1Type::Text).iter())?.all().await?.results::<RelatedId>()?;
        record.insert(column.key.clone(), Value::Array(rows.into_iter().map(|row| Value::String(row.id)).collect()));
    }
    Ok(())
}

fn default_relations(record: &mut Map<String, Value>, columns: &[RecordColumn]) {
    for column in columns.iter().filter(|column| column.kind == "relationship" && column.available()) {
        if record.contains_key(&column.key) {
            continue;
        }
        record.insert(column.key.clone(), if column.array { Value::Array(Vec::new()) } else { Value::Null });
    }
}

fn record_model(record: &mut Map<String, Value>, columns: &[RecordColumn], tables: bool, staged: bool) {
    record.remove("$tenant");
    record.remove("$collection");
    if tables && let Some(id) = record.remove("$collectionId") {
        record.insert("$tableId".to_owned(), id);
    }
    for column in columns {
        if !column.available() {
            record.remove(&column.key);
        } else if column.kind == "relationship"
            && !staged
            && let Some(value) = record.get_mut(&column.key)
        {
            // A pending view keeps the nested documents the client submitted; committed
            // records only ever store the related ids.
            store_relation_ids(value);
        }
    }
}

fn store_relation_ids(value: &mut Value) {
    match value {
        Value::Array(items) => *items = items.iter().filter_map(relation_id).collect(),
        _ => *value = relation_id(value).unwrap_or(Value::Null),
    }
}

fn relation_id(value: &Value) -> Option<Value> {
    value.as_str().or_else(|| value.get("$id").and_then(Value::as_str)).filter(|id| valid_id(id)).map(|id| json!(id))
}
