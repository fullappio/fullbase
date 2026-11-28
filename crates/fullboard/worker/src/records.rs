use std::collections::{BTreeSet, HashMap};

use serde::Deserialize;
use serde_json::{Map, Value, json};
use utopia_auth::secrets::Legacy;
use worker::{
    Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{
    access::{self, Access, Denial},
    account::input_with_limit,
    auth_secrets,
    catalog_page::{self, Page},
    collections::{collection_missing, database_missing, decode_id, invalid_id},
    database_queries::{Catalog, QueryPlan, RecordColumn, RecordIndex},
    databases::{Family, Grant, valid_id},
    http,
    permissions::{caller_roles, format as permission},
    project, transactions,
};

mod cache;
pub(crate) mod numbers;
pub(crate) mod pattern;
pub(crate) mod schema;
pub(crate) mod writes;
pub(crate) use writes::stage_operation;
pub(crate) use writes::{OperatorQuery, OperatorUpsert, resolve_operator_patch};
pub(crate) use writes::{create_target, same_schema, same_unique_values};

pub(crate) async fn prune_filtered_operators(db: &worker::d1::D1Database) -> Result<()> {
    writes::prune_filtered_operators(db).await
}

pub(crate) async fn prune_list_cache(db: &worker::d1::D1Database) -> Result<()> {
    cache::prune(db).await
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
    revision: Option<String>,
    collection_permissions: Option<String>,
}

#[derive(Deserialize)]
struct Column {
    definition: String,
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

/// A collection's readable records. `sequence` is `source_sequence`, which
/// every row carries (0205), so a page walks `platform_record_order` in
/// order instead of sorting the whole collection.
pub(crate) fn records(family: Family) -> String {
    let types = family.allowed_types();
    let authorized = privileged_gate();
    format!(
        r#"
    SELECT r.id AS cursor_key, r.response, r.mutation_token, r.source_sequence AS sequence, 1 AS eligible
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

pub(crate) fn privileged_gate() -> String {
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

    /// Serves a record route. A write that sets document permissions in a collection with
    /// document security purges the collection's cached lists before and after it, as the
    /// reference's `withPermissionPurge()` does for an update, an upsert and their bulk forms
    /// (`Databases/Action.php`); a purge that fails before the write refuses it.
    pub async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        let purge = self.permission_purge(request).await?;
        let db = env.d1("PLATFORM")?;
        if let Some([project, database, collection]) = &purge {
            cache::purge(&db, project, database, collection).await?;
        }
        let response = self.serve(request, env).await?;
        if let Some([project, database, collection]) = &purge
            && let Err(error) = cache::purge(&db, project, database, collection).await
        {
            worker::console_error!("Failed to purge cached lists after a permission change: {error}");
        }
        Ok(response)
    }

    /// The `[project, database, collection]` whose cached lists a write must purge: a PATCH or
    /// PUT outside a transaction whose body sets permissions (`permissions` on one record,
    /// `data.$permissions` on a bulk update, a `$permissions` member of a bulk upsert item).
    /// The purge itself only touches a collection with document security.
    async fn permission_purge(&self, request: &Request) -> Result<Option<[String; 3]>> {
        if self.number.is_some() || !matches!(request.method(), Method::Patch | Method::Put) {
            return Ok(None);
        }
        let (Some(database), Some(collection)) = (decode_id(self.database), decode_id(self.collection)) else {
            return Ok(None);
        };
        let (database, collection) = (database.into_owned(), collection.into_owned());
        let Ok(body) = request.clone()?.json::<Map<String, Value>>().await else { return Ok(None) };
        if body.get("transactionId").is_some_and(|value| !value.is_null()) {
            return Ok(None);
        }
        let group = if self.tables() { "rows" } else { "documents" };
        let sets = match (self.record.is_some(), request.method()) {
            (true, _) => body.get("permissions").is_some_and(|value| !value.is_null()),
            (false, Method::Patch) => body
                .get("data")
                .and_then(Value::as_object)
                .is_some_and(|data| data.get("$permissions").is_some_and(|value| !value.is_null())),
            (false, _) => body
                .get(group)
                .and_then(Value::as_array)
                .is_some_and(|items| items.iter().any(|item| item.get("$permissions").is_some())),
        };
        if !sets {
            return Ok(None);
        }
        let project = access::request_project(request)?;
        Ok(Some([project, database, collection]))
    }

    async fn serve(self, request: &mut Request, env: &Env) -> Result<Response> {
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
                "The current user or API key does not have the required scopes to access the requested resource.",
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
                env,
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
                return match target.delete(id).await? {
                    Some(response) => Ok(response),
                    None => missing_record(id),
                };
            }
            let population = if matches!(request.method(), Method::Post | Method::Patch | Method::Put) && !bulk {
                write_population(request, &db, &fixed[..3]).await?
            } else {
                None
            };
            let response = target.respond(request, env, id.as_deref()).await?;
            let Some(population) = population else { return Ok(response) };
            let read: Vec<_> = roles.iter().map(|role| permission("read", role)).collect();
            let read = serde_json::to_string(&read)?;
            let expansion = RelationExpansion {
                db: &db,
                env,
                project: &project,
                database: &database,
                collection: &collection,
                permissions: &read,
                privilege: fixed[4],
                family: self.family,
                tables: self.tables(),
                staged: false,
                columns: &population.columns,
            };
            if population.staged {
                return expansion.staged_response(response).await;
            }
            return expansion.populate_response(response, population.creating, &population.supplied).await;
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
        let mut ttl = 0u32;
        let mut include_total = true;
        let mut total_valid = true;
        for (name, value) in request.url()?.query_pairs() {
            match name.as_ref() {
                "transactionId" => {
                    if !valid_id(&value) {
                        return invalid_id("transactionId");
                    }
                    transaction = Some(value.into_owned());
                }
                "ttl" if id.is_none() => {
                    ttl = match value.parse::<u32>() {
                        Ok(ttl) if ttl <= 86400 => ttl,
                        _ => {
                            return http::error(
                                400,
                                "general_argument_invalid",
                                "Invalid `ttl` param: Value must be a valid range between 0 and 86,400",
                            );
                        }
                    };
                }
                "total" => match value.as_ref() {
                    "true" | "1" => include_total = true,
                    "false" | "0" => include_total = false,
                    _ => total_valid = false,
                },
                _ => {}
            }
        }
        let schema = read_schema(&db, &fixed[..3], parent.revision.as_deref()).await?;
        let (columns, encrypted, indexes) = (&schema.columns, &schema.encrypted, &schema.indexes);
        let catalog = Catalog::RecordList(columns, indexes, self.family);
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
        // Parsing here keeps the reference error for a `search` filter without a
        // fulltext index (400, not the generic 501) and refuses a search over a
        // transaction view: staged rows are not in `platform_record_search`, so
        // answering from committed rows would silently drop them.
        let mut plan = match QueryPlan::parse(request, catalog, bindings.len()) {
            Ok(plan) => plan,
            Err(error) => return crate::database_queries::reject(error, request, catalog),
        };
        if staged && plan.fulltext {
            return http::error(
                501,
                "general_query_unsupported",
                "Search over a pending transaction view has not been ported to D1.",
            );
        }
        for join in &plan.joins {
            let args = [D1Type::Text(&project), D1Type::Text(&database), D1Type::Text(&join.collection)];
            let exists = db
                .prepare(
                    "SELECT 1 FROM platform_collection_catalog
                     WHERE project_id = ?1 AND database_id = ?2 AND id = ?3",
                )
                .bind_refs(args.iter())?
                .first::<u8>(Some("1"))
                .await?;
            if exists.is_none() {
                return collection_missing(self.tables(), &join.collection);
            }
        }
        let relations = plan.relations.clone();
        // Without a select every attribute is read; a select keeps only what it names.
        let projected = !(plan.selections.iter().any(|name| name == "*")
            || (plan.selections.is_empty() && plan.relations.is_empty()));
        let inbound = if staged || projected {
            Vec::new()
        } else {
            inbound_one_way(&db, &project, &database, &collection).await?
        };
        // The reference caches every list read with `ttl > 0` outside a transaction except one
        // with join queries (`XList.php`): relationship selects, encrypted attributes, random
        // orders and aggregates included. A page holding decrypted or related values is sealed
        // before it is stored (`cache::Context::seal`).
        let cacheable = id.is_none() && ttl > 0 && total_valid && transaction.is_none() && plan.joins.is_empty();
        let cache_context = cache::Context {
            db: &db,
            env,
            project: &project,
            database: &database,
            collection: &collection,
            family: self.family,
            roles: &roles,
            privileged,
            revision: parent.revision.as_deref().unwrap_or_default(),
            permissions: parent.collection_permissions.as_deref(),
            document_security: parent.record_security,
            seal: !encrypted.is_empty() || !relations.is_empty(),
        };
        let cache_keys = if cacheable { Some(cache::keys(&cache_context, request)?) } else { None };
        let mut cached_page = None;
        if let Some(keys) = &cache_keys {
            let cached = cache::load(&cache_context, keys).await;
            if let Some(documents) = cached.documents {
                match cached.total {
                    _ if !include_total => return cache::hit(group, 0, documents),
                    Some(total) => return cache::hit(group, total, documents),
                    None => cached_page = Some(documents),
                }
            }
        }
        let expansion = RelationExpansion {
            db: &db,
            env,
            project: &project,
            database: &database,
            collection: &collection,
            permissions: &permissions,
            privilege: fixed[4],
            family: self.family,
            tables: self.tables(),
            staged,
            columns: &columns,
        };
        if plan.shaped() || plan.vector.is_some() {
            if id.is_some() {
                return http::error(
                    400,
                    "general_query_invalid",
                    "Aggregate, distinct and vector queries apply to a list, not a single record.",
                );
            }
            if plan.cursor.is_some() {
                if plan.aggregate_mode() {
                    // The reference refuses a cursor on an aggregation read; 7.x
                    // read it as a plain page from the start.
                    return http::error(
                        400,
                        "general_query_invalid",
                        "Cursor pagination is not supported with aggregation queries",
                    );
                }
                return http::error(
                    501,
                    "general_query_unsupported",
                    "Cursor pagination with distinct or vector queries has not been ported to D1.",
                );
            }
            if plan.post_filtered() {
                return http::error(
                    501,
                    "general_query_unsupported",
                    "REGEXP filters with aggregate, distinct or vector queries have no D1 form: the pattern has to run before SQL aggregates the rows.",
                );
            }
            let touches_encrypted = plan.aggregates.iter().any(|aggregate| encrypted.contains(&aggregate.attribute))
                || plan.group_by.iter().any(|(_, name)| encrypted.contains(name))
                || plan.selections.iter().any(|name| encrypted.contains(name));
            if touches_encrypted {
                return http::error(
                    501,
                    "general_query_unsupported",
                    "Aggregate and distinct reads over an encrypted attribute have not been ported to D1.",
                );
            }
            let response = shaped_read(
                &db,
                &mut plan,
                &source,
                &bindings,
                include_total,
                &columns,
                &encrypted,
                &project,
                &database,
                &collection,
                group,
                self.tables(),
                staged,
                env,
            )
            .await?;
            return match &cache_keys {
                Some(keys) => {
                    cache::finish(&cache_context, keys, cached_page, response, group, ttl, include_total).await
                }
                None => Ok(response),
            };
        }
        if let Some(id) = id {
            return match catalog_page::first(request, &db, catalog, &source, &bindings, &id).await? {
                Page::Rejected(response) => Ok(response),
                Page::Rows { mut documents, .. } => {
                    let Some(mut record) = documents.pop() else {
                        return missing_record(&id);
                    };
                    record_model(&mut record, &columns, self.tables(), staged);
                    if staged && relations.is_empty() {
                        expansion.staged_view(&mut record).await?;
                    } else {
                        populate_relations(&db, &project, &database, &collection, &columns, &mut record, staged)
                            .await?;
                        unpopulated_relations(&mut record, &columns, staged, projected, &inbound);
                        expansion.expand(std::slice::from_mut(&mut record), &relations).await?;
                        default_relations(&mut record, &columns, staged);
                    }
                    decrypt_record(env, &mut record, &encrypted)?;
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
                    unpopulated_relations(record, &columns, staged, projected, &inbound);
                }
                expansion.expand(&mut documents, &relations).await?;
                for record in &mut documents {
                    default_relations(record, &columns, staged);
                    decrypt_record(env, record, &encrypted)?;
                }
                let response = http::json_response(&json!({ "total": total, group: documents }))?;
                match &cache_keys {
                    Some(keys) => {
                        cache::finish(&cache_context, keys, cached_page, response, group, ttl, include_total).await
                    }
                    None => Ok(response),
                }
            }
        }
    }
}

#[derive(Deserialize)]
struct ShapedTotal {
    total: u32,
}

fn shaped_error(error: crate::database_queries::QueryError) -> Response {
    let response = match error {
        crate::database_queries::QueryError::Invalid => http::error(400, "general_query_invalid", "Invalid query"),
        crate::database_queries::QueryError::Reason(reason) => {
            http::error(400, "general_query_invalid", &format!("Invalid query: {reason}"))
        }
        crate::database_queries::QueryError::Unsupported => {
            http::error(501, "general_query_unsupported", "This catalog query method has not been ported to D1.")
        }
    };
    response.unwrap_or_else(|_| Response::error("An internal server error occurred.", 500).unwrap())
}

/// Aggregate, distinct and vector reads return shaped rows instead of record
/// documents. They run over the same `records()` source and predicates as a
/// normal list, so filters and the page cut happen before the rows are shaped.
#[allow(clippy::too_many_arguments)]
async fn shaped_read(
    db: &D1Database,
    plan: &mut QueryPlan<'_>,
    source: &str,
    bindings: &[&str],
    include_total: bool,
    columns: &[RecordColumn],
    encrypted: &BTreeSet<String>,
    project: &str,
    database: &str,
    collection: &str,
    group: &'static str,
    tables: bool,
    staged: bool,
    env: &Env,
) -> Result<Response> {
    let shaped = plan.shaped();
    // Only the filter values belong to the count query; HAVING and vector
    // distance values are bound after them.
    let predicate_values = plan.values.len();
    let conditions =
        std::iter::once("eligible").chain(plan.predicates.iter().map(String::as_str)).collect::<Vec<_>>().join(" AND ");
    let (select, order, tail) = if shaped {
        let (shape, tail) = match plan.shape_sql() {
            Ok(shape) => shape,
            Err(error) => return Ok(shaped_error(error)),
        };
        let select = if plan.distinct { format!("SELECT DISTINCT {shape}") } else { format!("SELECT {shape}") };
        let order = match plan.shaped_order_sql() {
            Ok(Some(order)) => format!(" ORDER BY {order}"),
            Ok(None) => String::new(),
            Err(error) => return Ok(shaped_error(error)),
        };
        (select, order, tail)
    } else {
        let distance = match plan.vector_distance() {
            Ok(distance) => distance,
            Err(error) => return Ok(shaped_error(error)),
        };
        let ordering = match plan.vector_distance() {
            Ok(ordering) => ordering,
            Err(error) => return Ok(shaped_error(error)),
        };
        let mut order = format!(" ORDER BY ({ordering}) ASC NULLS LAST");
        if plan.random {
            order.push_str(", RANDOM()");
        }
        for item in &plan.order {
            order.push_str(&format!(", {} {}", item.field.sql(), if item.descending { "DESC" } else { "ASC" }));
        }
        (format!("SELECT response, ({distance}) AS \"$distance\""), order, String::new())
    };
    let mut page_args = bindings.iter().map(|value| D1Type::Text(value)).collect::<Vec<_>>();
    page_args.extend(plan.values.iter().map(|value| D1Type::Text(value)));
    let limit_parameter = page_args.len() + 1;
    let offset_parameter = limit_parameter + 1;
    page_args.push(D1Type::Integer(plan.limit));
    page_args.push(D1Type::Integer(plan.offset));
    let page = db
        .prepare(format!(
            "{select} FROM ({source}) WHERE {conditions}{tail}{order} LIMIT ?{limit_parameter} OFFSET ?{offset_parameter}"
        ))
        .bind_refs(page_args.iter())?;
    let count = include_total.then(|| {
        let mut count_args = bindings.iter().map(|value| D1Type::Text(value)).collect::<Vec<_>>();
        count_args.extend(plan.values[..predicate_values].iter().map(|value| D1Type::Text(value)));
        db.prepare(format!("SELECT count(*) AS total FROM (SELECT 1 FROM ({source}) WHERE {conditions} LIMIT 5000)"))
            .bind_refs(count_args.iter())
    });
    let count = count.transpose()?;
    let (rows, total) = if let Some(count) = count {
        let mut result = match db.batch(vec![page, count]).await {
            Ok(result) => result,
            Err(error) => {
                worker::console_error!("shaped page batch failed: {error}");
                return Err(error);
            }
        };
        let count = result.pop().map_or(Ok(Vec::new()), |rows| rows.results::<ShapedTotal>())?;
        let rows = result.pop().map_or(Ok(Vec::new()), |rows| rows.results::<serde_json::Map<String, Value>>())?;
        (rows, count.first().map_or(0, |row| row.total))
    } else {
        match page.all().await {
            Ok(rows) => (rows.results::<serde_json::Map<String, Value>>()?, 0),
            Err(error) => {
                worker::console_error!("shaped page failed: {error}");
                return Err(error);
            }
        }
    };
    let mut documents = Vec::with_capacity(rows.len());
    if shaped {
        for row in rows {
            if row.len() == 1
                && let Some(Value::String(response)) = row.get("response")
            {
                documents.push(serde_json::from_str(response)?);
                continue;
            }
            documents.push(row);
        }
    } else {
        for mut row in rows {
            let distance = row.remove("$distance");
            let Some(Value::String(response)) = row.remove("response") else {
                continue;
            };
            let mut record: Map<String, Value> = serde_json::from_str(&response)?;
            plan.project(&mut record);
            record_model(&mut record, columns, tables, staged);
            populate_relations(db, project, database, collection, columns, &mut record, staged).await?;
            let projected = !(plan.selections.iter().any(|name| name == "*")
                || (plan.selections.is_empty() && plan.relations.is_empty()));
            unpopulated_relations(&mut record, columns, staged, projected, &[]);
            default_relations(&mut record, columns, staged);
            decrypt_record(env, &mut record, encrypted)?;
            if let Some(distance) = distance {
                record.insert("$distance".to_owned(), distance);
            }
            documents.push(record);
        }
    }
    http::json_response(&json!({ "total": total, group: documents }))
}

async fn delete_transaction(request: &mut Request) -> Result<std::result::Result<Option<String>, Response>> {
    // Utopia reads a DELETE param from the body only (`packages/http` Swoole
    // `Request::generateInput`): `?transactionId=` deletes the committed record at once.
    let mut transaction = None;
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
                  (coalesce(c.source_sequence, c.rowid) || ':' || c.schema_revision) AS revision,
                  json_extract(c.response, '$."$permissions"') AS collection_permissions,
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
    Ok(columns_and_encrypted(db, args).await?.0)
}

#[derive(Deserialize)]
struct StoredAttribute {
    key: String,
    #[serde(default)]
    encrypt: bool,
    #[serde(default)]
    filters: Vec<String>,
}

/// The record columns plus the subset encrypted by the reference `encrypt` filter. Reads decrypt
/// only these keys; the list cache is skipped for the whole collection when any key is encrypted.
async fn columns_and_encrypted(db: &D1Database, args: &[&str]) -> Result<(Vec<RecordColumn>, BTreeSet<String>)> {
    let rows = db
        .prepare(
            "SELECT definition FROM platform_collection_schema
             WHERE project_id = ?1 AND database_id = ?2 AND collection_id = ?3 AND kind = 'attribute'",
        )
        .bind_refs(args.iter().copied().map(D1Type::Text).collect::<Vec<_>>().iter())?
        .all()
        .await?
        .results::<Column>()?;

    let mut columns = Vec::with_capacity(rows.len());
    let mut encrypted = BTreeSet::new();
    for row in rows {
        let attribute = serde_json::from_str::<StoredAttribute>(&row.definition)?;
        if attribute.encrypt || attribute.filters.iter().any(|filter| filter == "encrypt") {
            encrypted.insert(attribute.key);
        }
        columns.push(serde_json::from_str(&row.definition)?);
    }
    Ok((columns, encrypted))
}

#[derive(Deserialize)]
struct InboundKey {
    key: String,
}

/// The keys a one-way `oneToMany` relationship of another collection keeps on
/// this one. The reference adds that column to the related table and lists the
/// child side in its own metadata even when the relationship is one-way, so a
/// plain read returns it (the parent id, or `null`) while a populated read drops it.
async fn inbound_one_way(db: &D1Database, project: &str, database: &str, collection: &str) -> Result<Vec<String>> {
    let rows = db
        .prepare(
            "SELECT json_extract(definition, '$.twoWayKey') AS key FROM platform_collection_schema
             WHERE project_id = ?1 AND database_id = ?2 AND kind = 'attribute'
               AND json_extract(definition, '$.type') = 'relationship'
               AND json_extract(definition, '$.relationType') = 'oneToMany'
               AND json_extract(definition, '$.relatedCollection') = ?3
               AND NOT coalesce(json_extract(definition, '$.twoWay'), 0)
               AND coalesce(json_extract(definition, '$.status'), 'available') = 'available'
               AND json_type(definition, '$.twoWayKey') = 'text'",
        )
        .bind_refs([project, database, collection].map(D1Type::Text).iter())?
        .all()
        .await?
        .results::<InboundKey>()?;
    Ok(rows.into_iter().map(|row| row.key).collect())
}

/// A collection's record columns, encrypted keys and fulltext indexes, as one
/// read needs them.
pub(crate) struct ReadSchema {
    pub(crate) columns: Vec<RecordColumn>,
    pub(crate) encrypted: BTreeSet<String>,
    pub(crate) indexes: Vec<RecordIndex>,
}

thread_local! {
    /// Per-isolate schema cache, keyed by the collection's schema revision
    /// (`platform_schema_revision_*` triggers bump it on every attribute or index
    /// change), so an entry can only be replaced, never stale. Load tests on
    /// Cloudflare showed these two reads on every record request among the
    /// largest D1 costs (LIM-94).
    static READ_SCHEMAS: std::cell::RefCell<std::collections::HashMap<String, std::rc::Rc<ReadSchema>>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// [`ReadSchema`] for `args = [project, database, collection]` at `revision`: from
/// the isolate cache, or both definitions in one D1 round trip.
async fn read_schema(db: &D1Database, args: &[&str], revision: Option<&str>) -> Result<std::rc::Rc<ReadSchema>> {
    let cache_key = revision.map(|revision| format!("{}\u{0}{}\u{0}{}\u{0}{revision}", args[0], args[1], args[2]));
    if let Some(key) = &cache_key
        && let Some(schema) = READ_SCHEMAS.with(|cache| cache.borrow().get(key).cloned())
    {
        return Ok(schema);
    }
    let bindings = args.iter().copied().map(D1Type::Text).collect::<Vec<_>>();
    let statement = |kind: &str| -> Result<worker::D1PreparedStatement> {
        db.prepare(format!(
            "SELECT definition FROM platform_collection_schema
             WHERE project_id = ?1 AND database_id = ?2 AND collection_id = ?3 AND kind = '{kind}'"
        ))
        .bind_refs(bindings.iter())
    };
    let results = db.batch(vec![statement("attribute")?, statement("index")?]).await?;
    let mut columns = Vec::new();
    let mut encrypted = BTreeSet::new();
    for row in results[0].results::<Column>()? {
        let attribute = serde_json::from_str::<StoredAttribute>(&row.definition)?;
        if attribute.encrypt || attribute.filters.iter().any(|filter| filter == "encrypt") {
            encrypted.insert(attribute.key);
        }
        columns.push(serde_json::from_str(&row.definition)?);
    }
    let mut indexes = Vec::new();
    for row in results[1].results::<Column>()? {
        let index = serde_json::from_str::<RecordIndex>(&row.definition)?;
        if index.fulltext() {
            indexes.push(index);
        }
    }
    let schema = std::rc::Rc::new(ReadSchema { columns, encrypted, indexes });
    if let Some(key) = cache_key {
        READ_SCHEMAS.with(|cache| {
            let mut cache = cache.borrow_mut();
            if cache.len() >= 2_048 {
                cache.clear();
            }
            cache.insert(key, schema.clone());
        });
    }
    Ok(schema)
}

fn key_version(env: &Env) -> u32 {
    env.var("_APP_OPENSSL_KEY_CURRENT").ok().and_then(|value| value.to_string().parse().ok()).unwrap_or(1)
}

/// Seals a plaintext attribute with the configured instance key and returns the reference
/// envelope JSON. Arrays seal each string element; nested nulls stay null.
pub(crate) fn encrypt_value(env: &Env, value: &Value) -> Result<Value> {
    match value {
        Value::String(text) => {
            let version = key_version(env);
            let envelope =
                Legacy::seal(&auth_secrets::instance_key(env, version)?, &version.to_string(), text.as_bytes())
                    .ok_or_else(|| worker::Error::RustError("could not encrypt a database attribute".to_owned()))?;
            Ok(Value::String(serde_json::to_string(&envelope)?))
        }
        Value::Array(items) => {
            let mut sealed = Vec::with_capacity(items.len());
            for item in items {
                sealed.push(if item.is_null() { Value::Null } else { encrypt_value(env, item)? });
            }
            Ok(Value::Array(sealed))
        }
        _ => Err(worker::Error::RustError("an encrypted attribute value must be a string".to_owned())),
    }
}

/// Opens an envelope with the key version it records. A missing or invalid envelope becomes null
/// so ciphertext is never returned to a caller.
pub(crate) fn decrypt_value(env: &Env, value: &Value) -> Result<Value> {
    match value {
        Value::String(text) => Ok(open_envelope(env, text)?.map_or(Value::Null, Value::String)),
        Value::Array(items) => {
            let mut opened = Vec::with_capacity(items.len());
            for item in items {
                opened.push(if item.is_null() { Value::Null } else { decrypt_value(env, item)? });
            }
            Ok(Value::Array(opened))
        }
        Value::Null => Ok(Value::Null),
        _ => Ok(Value::Null),
    }
}

pub(crate) fn decrypt_record(env: &Env, record: &mut Map<String, Value>, encrypted: &BTreeSet<String>) -> Result<()> {
    for key in encrypted {
        if let Some(value) = record.get_mut(key) {
            *value = decrypt_value(env, value)?;
        }
    }
    Ok(())
}

fn open_envelope(env: &Env, text: &str) -> Result<Option<String>> {
    let Ok(envelope) = serde_json::from_str::<Legacy>(text) else { return Ok(None) };
    let Ok(version) = envelope.version.parse::<u32>() else { return Ok(None) };
    let Some(value) = envelope.open(&auth_secrets::instance_key(env, version)?) else { return Ok(None) };
    Ok(String::from_utf8(value.to_vec()).ok())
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
    // A committed read skips relationships like the reference's `skipRelationships()`
    // read: a `manyToMany` key has no column, so it is not part of the row.
    if !staged {
        return Ok(());
    }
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

#[derive(Deserialize)]
struct RelatedRow {
    owner: String,
    id: String,
}

#[derive(Deserialize)]
struct StoredRecord {
    response: String,
}

/// Expands the relationship keys a read selected as `<key>.*`.
///
/// Related rows read through `records()`, the same source and ACL gate as the list
/// itself, so a missing, disabled or unreadable related row becomes `null` or is
/// omitted instead of leaking.
struct RelationExpansion<'a> {
    db: &'a D1Database,
    env: &'a Env,
    project: &'a str,
    database: &'a str,
    collection: &'a str,
    permissions: &'a str,
    privilege: &'a str,
    family: Family,
    tables: bool,
    staged: bool,
    columns: &'a [RecordColumn],
}

impl RelationExpansion<'_> {
    async fn expand(&self, documents: &mut [Map<String, Value>], selected: &[String]) -> Result<()> {
        if documents.is_empty() {
            return Ok(());
        }
        for key in selected {
            let Some(column) = self
                .columns
                .iter()
                .find(|column| column.key == *key && column.kind == "relationship" && column.available())
            else {
                continue;
            };
            let Some(related_collection) = column.related_collection.as_deref() else { continue };
            let list = column.relation_list();
            let stored = column.stores_relation_key();
            // Per document: the related ids the row names, or `None` while a virtual
            // relation still has to be resolved from the inverse side or the junction.
            let mut inline: Vec<Option<Value>> = Vec::with_capacity(documents.len());
            let mut candidates: Vec<Option<Vec<String>>> = Vec::with_capacity(documents.len());
            let mut owners: Vec<String> = Vec::new();
            for document in documents.iter() {
                let present = document.get(key);
                inline.push(present.cloned());
                if stored || present.is_some_and(|value| value.is_array() || self.staged) {
                    candidates.push(Some(value_ids(present)));
                } else {
                    candidates.push(None);
                    if let Some(id) = document.get("$id").and_then(Value::as_str) {
                        owners.push(id.to_owned());
                    }
                }
            }
            if !owners.is_empty() {
                let mut resolved: HashMap<String, Vec<String>> = HashMap::new();
                for row in self.virtual_rows(self.collection, column, &owners).await? {
                    resolved.entry(row.owner).or_default().push(row.id);
                }
                for (document, candidate) in documents.iter().zip(candidates.iter_mut()) {
                    if candidate.is_none() {
                        let id = document.get("$id").and_then(Value::as_str).unwrap_or_default();
                        *candidate = Some(resolved.remove(id).unwrap_or_default());
                    }
                }
            }

            let mut ids: Vec<String> = Vec::new();
            for id in candidates.iter().flatten().flatten() {
                if !ids.contains(id) {
                    ids.push(id.clone());
                }
            }
            let mut related = self.readable(related_collection, &ids).await?;
            if !related.is_empty() {
                let (related_columns, related_encrypted) =
                    columns_and_encrypted(self.db, &[self.project, self.database, related_collection]).await?;
                let inbound = if self.staged {
                    Vec::new()
                } else {
                    inbound_one_way(self.db, self.project, self.database, related_collection).await?
                };
                for document in related.values_mut() {
                    for key in &inbound {
                        document.entry(key.clone()).or_insert(Value::Null);
                    }
                    record_model(document, &related_columns, self.tables, false);
                    decrypt_record(self.env, document, &related_encrypted)?;
                    if !self.staged {
                        // A nested `select('*')` reads the related row whole and populates
                        // none of its own relationships; the inverse key is dropped.
                        related_row(document, &related_columns);
                        if column.two_way()
                            && let Some(key) = column.two_way_key.as_deref()
                        {
                            document.remove(key);
                        }
                    }
                }
            }
            for ((document, candidate), inline) in documents.iter_mut().zip(candidates).zip(inline) {
                let ids = candidate.unwrap_or_default();
                let value = if list {
                    Value::Array(
                        ids.iter()
                            .filter_map(|id| {
                                related
                                    .get(id)
                                    .cloned()
                                    .map(Value::Object)
                                    .or_else(|| inline_value(inline.as_ref(), id))
                            })
                            .collect(),
                    )
                } else {
                    match ids.first() {
                        None => Value::Null,
                        Some(id) => related
                            .get(id)
                            .cloned()
                            .map(Value::Object)
                            .or_else(|| inline_value(inline.as_ref(), id))
                            // The reference sets an empty `Document` for a related id the
                            // caller cannot read.
                            .unwrap_or_else(|| if self.staged { Value::Null } else { self.unreadable() }),
                    }
                };
                document.insert(key.clone(), value);
            }
        }
        Ok(())
    }

    /// Populates every relationship of `documents` the way the reference's
    /// `Relationships::populateDocuments()` does after a create or an update.
    ///
    /// A key the row stores becomes its related document (`[]` when the caller cannot
    /// read it, unchanged when absent or `null`); a key the row does not store becomes
    /// the list of related documents, `[]` when there is none. Related documents are
    /// populated in turn without the inverse key, and at the third level every
    /// relationship key is dropped (`Database::RELATION_MAX_DEPTH`). Related rows are
    /// read through `records()`, so the caller's read permissions apply.
    fn populate<'b>(
        &'b self,
        documents: &'b mut [Map<String, Value>],
        collection: &'b str,
        columns: &'b [RecordColumn],
        depth: usize,
        skip: Option<&'b str>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + 'b>> {
        Box::pin(async move {
            if documents.is_empty() {
                return Ok(());
            }
            // `populateOneToManyRelationshipsBatch()` removes the child side of a
            // one-way `oneToMany` from every populated document.
            for key in inbound_one_way(self.db, self.project, self.database, collection).await? {
                for document in documents.iter_mut() {
                    document.remove(&key);
                }
            }
            for column in columns.iter().filter(|column| column.kind == "relationship" && column.available()) {
                let key = column.key.as_str();
                if skip == Some(key) {
                    continue;
                }
                if depth + 1 >= RELATION_MAX_DEPTH {
                    for document in documents.iter_mut() {
                        document.remove(key);
                    }
                    continue;
                }
                let Some(related_collection) = column.related_collection.as_deref() else { continue };
                // Per document: the related ids to place, or `None` to leave the key as it is.
                let mut wanted: Vec<Option<Vec<String>>> = Vec::with_capacity(documents.len());
                if column.stores_relation_key() {
                    for document in documents.iter() {
                        wanted.push(match document.get(key) {
                            None | Some(Value::Null) => None,
                            value => Some(value_ids(value)),
                        });
                    }
                } else {
                    let owners: Vec<String> = documents
                        .iter()
                        .filter_map(|document| document.get("$id").and_then(Value::as_str).map(str::to_owned))
                        .collect();
                    let mut resolved: HashMap<String, Vec<String>> = HashMap::new();
                    if !owners.is_empty() {
                        for row in self.virtual_rows(collection, column, &owners).await? {
                            resolved.entry(row.owner).or_default().push(row.id);
                        }
                    }
                    for document in documents.iter() {
                        let id = document.get("$id").and_then(Value::as_str).unwrap_or_default();
                        wanted.push(Some(resolved.remove(id).unwrap_or_default()));
                    }
                }
                let mut ids: Vec<String> = Vec::new();
                for id in wanted.iter().flatten().flatten() {
                    if !ids.contains(id) {
                        ids.push(id.clone());
                    }
                }
                let readable = self.readable(related_collection, &ids).await?;
                // One copy per place the related document appears, populated together.
                let mut related: Vec<Map<String, Value>> = Vec::new();
                let mut placed: Vec<Option<Vec<Option<usize>>>> = Vec::with_capacity(documents.len());
                for ids in &wanted {
                    placed.push(ids.as_ref().map(|ids| {
                        ids.iter()
                            .map(|id| {
                                readable.get(id).map(|document| {
                                    related.push(document.clone());
                                    related.len() - 1
                                })
                            })
                            .collect()
                    }));
                }
                if !related.is_empty() {
                    let (related_columns, related_encrypted) =
                        columns_and_encrypted(self.db, &[self.project, self.database, related_collection]).await?;
                    for document in related.iter_mut() {
                        record_model(document, &related_columns, self.tables, false);
                        decrypt_record(self.env, document, &related_encrypted)?;
                        related_row(document, &related_columns);
                    }
                    let inverse = column.two_way().then_some(column.two_way_key.as_deref()).flatten();
                    self.populate(&mut related, related_collection, &related_columns, depth + 1, inverse).await?;
                    if let Some(inverse) = inverse {
                        for document in related.iter_mut() {
                            document.remove(inverse);
                        }
                    }
                }
                let list = column.relation_list();
                for (document, placed) in documents.iter_mut().zip(placed) {
                    let Some(placed) = placed else { continue };
                    let mut values = placed.into_iter();
                    let value = if list {
                        // An unreadable related document is left out of a list.
                        Value::Array(values.flatten().map(|index| Value::Object(related[index].clone())).collect())
                    } else {
                        match values.next() {
                            Some(Some(index)) => Value::Object(related[index].clone()),
                            Some(None) => self.unreadable(),
                            None => Value::Null,
                        }
                    };
                    document.insert(key.to_owned(), value);
                }
            }
            Ok(())
        })
    }

    /// The empty `Document` the reference puts in place of a related row the caller cannot
    /// read, as the response model writes it: the route's database and table, and the
    /// model's empty defaults.
    fn unreadable(&self) -> Value {
        let mut document = Map::new();
        document.insert("$databaseId".to_owned(), json!(self.database));
        document.insert(if self.tables { "$tableId" } else { "$collectionId" }.to_owned(), json!(self.collection));
        for key in ["$sequence", "$createdAt", "$updatedAt"] {
            document.insert(key.to_owned(), json!(""));
        }
        Value::Object(document)
    }

    /// The related ids of a virtual relation for each owner, ordered like the
    /// unexpanded ids `populate_relations` returns.
    async fn virtual_rows(
        &self,
        collection: &str,
        column: &RecordColumn,
        owners: &[String],
    ) -> Result<Vec<RelatedRow>> {
        let Some(related) = column.related_collection.as_deref() else { return Ok(Vec::new()) };
        let owners = serde_json::to_string(owners)?;
        let path;
        let (sql, args): (String, Vec<&str>) = if column.relation_type.as_deref() == Some("manyToMany") {
            if column.side.as_deref() == Some("parent") {
                (
                    "SELECT parent_id AS owner, child_id AS id FROM platform_record_relations
                     WHERE project_id=?1 AND database_id=?2 AND parent_collection_id=?3
                       AND parent_key=?4 AND parent_id IN (SELECT CAST(value AS TEXT) FROM json_each(?5))
                     ORDER BY parent_id, rowid"
                        .to_owned(),
                    vec![self.project, self.database, collection, &column.key, &owners],
                )
            } else {
                (
                    "SELECT child_id AS owner, parent_id AS id FROM platform_record_relations
                     WHERE project_id=?1 AND database_id=?2 AND child_collection_id=?3
                       AND child_key=?4 AND child_id IN (SELECT CAST(value AS TEXT) FROM json_each(?5))
                     ORDER BY child_id, rowid"
                        .to_owned(),
                    vec![self.project, self.database, collection, &column.key, &owners],
                )
            }
        } else {
            let Some(two_way_key) = column.two_way_key.as_deref() else { return Ok(Vec::new()) };
            path = format!("$.\"{two_way_key}\"");
            (
                "SELECT r.id AS id, json_extract(r.response, ?5) AS owner
                 FROM platform_data_records r
                 WHERE r.project_id=?1 AND r.database_id=?2 AND r.collection_id=?3
                   AND json_extract(r.response, ?5) IN (SELECT CAST(value AS TEXT) FROM json_each(?4))
                 ORDER BY owner, coalesce(r.source_sequence, r.rowid)"
                    .to_owned(),
                vec![self.project, self.database, related, &owners, path.as_str()],
            )
        };
        let args: Vec<D1Type> = args.into_iter().map(D1Type::Text).collect();
        self.db.prepare(sql).bind_refs(args.iter())?.all().await?.results::<RelatedRow>()
    }

    /// Related records the caller may read, keyed by id.
    async fn readable(&self, collection: &str, ids: &[String]) -> Result<HashMap<String, Map<String, Value>>> {
        let mut documents = HashMap::new();
        if ids.is_empty() {
            return Ok(documents);
        }
        let ids = serde_json::to_string(ids)?;
        let args = [self.project, self.database, collection, self.permissions, self.privilege, &ids];
        let rows = self
            .db
            .prepare(format!(
                "SELECT response FROM ({}) WHERE cursor_key IN (SELECT CAST(value AS TEXT) FROM json_each(?6))",
                records(self.family)
            ))
            .bind_refs(args.map(D1Type::Text).iter())?
            .all()
            .await?
            .results::<StoredRecord>()?;
        for row in rows {
            let document: Map<String, Value> = serde_json::from_str(&row.response)?;
            if let Some(id) = document.get("$id").and_then(Value::as_str) {
                documents.insert(id.to_owned(), document);
            }
        }
        Ok(documents)
    }
}

/// What a single immediate create or update needs to populate its response.
struct WritePopulation {
    columns: Vec<RecordColumn>,
    /// A write staged in a transaction answers with its pending view.
    staged: bool,
    creating: bool,
    /// The data keys the create or update supplied.
    supplied: BTreeSet<String>,
}

/// Reads the schema and a copy of the body before the write consumes it. A staged
/// write answers with its pending view and a bulk write with a list; neither is
/// populated here.
async fn write_population(request: &Request, db: &D1Database, scope: &[&str]) -> Result<Option<WritePopulation>> {
    if request.url()?.query_pairs().any(|(key, _)| key == "transactionId") {
        return Ok(None);
    }
    let columns = columns(db, scope).await?;
    if !columns.iter().any(|column| column.kind == "relationship" && column.available()) {
        return Ok(None);
    }
    let Ok(body) = request.clone()?.json::<Map<String, Value>>().await else { return Ok(None) };
    // An upsert answers like a create: `upsertDocuments()` populates the document it
    // wrote, whose stored keys are the ones the body gave.
    let creating = matches!(request.method(), Method::Post | Method::Put);
    if body.get("transactionId").is_some_and(|value| !value.is_null()) {
        // Only a staged update reads a committed row; a staged create or upsert answers as
        // it was staged.
        return Ok((!creating).then_some(WritePopulation {
            columns,
            staged: true,
            creating,
            supplied: BTreeSet::new(),
        }));
    }
    if creating
        && ["rows", "documents"]
            .iter()
            .any(|group| body.get(*group).and_then(Value::as_array).is_some_and(|items| !items.is_empty()))
    {
        return Ok(None);
    }
    let supplied = match body.get("data") {
        Some(Value::Object(data)) => data.keys().cloned().collect(),
        _ if creating => return Ok(None),
        _ => BTreeSet::new(),
    };
    Ok(Some(WritePopulation { columns, staged: false, creating, supplied }))
}

impl RelationExpansion<'_> {
    /// A read inside a transaction goes through the reference's
    /// `TransactionState::getDocument()`: the committed row is read with its
    /// relationships populated and the staged operations are laid over it, so a
    /// virtual key the transaction staged keeps the ids it was given. A row the
    /// transaction creates has no committed row and is returned as it was staged.
    async fn staged_view(&self, document: &mut Map<String, Value>) -> Result<()> {
        if !document.get("$sequence").and_then(Value::as_str).is_some_and(|sequence| !sequence.is_empty()) {
            return Ok(());
        }
        let staged: Vec<(String, Value)> = self
            .columns
            .iter()
            .filter(|column| column.kind == "relationship" && column.available() && !column.stores_relation_key())
            .filter_map(|column| document.remove(&column.key).map(|value| (column.key.clone(), value)))
            .collect();
        // The committed row has every stored column, `null` when unset.
        for column in self.columns.iter().filter(|column| column.kind == "relationship" && column.available()) {
            if column.stores_relation_key() {
                document.entry(column.key.clone()).or_insert(Value::Null);
            }
        }
        self.populate(std::slice::from_mut(document), self.collection, self.columns, 0, None).await?;
        document.extend(staged);
        Ok(())
    }

    /// The pending view a staged update answers with, populated like a read inside the
    /// transaction.
    async fn staged_response(&self, response: Response) -> Result<Response> {
        let status = response.status_code();
        if status != 200 {
            return Ok(response);
        }
        let headers = response.headers().clone();
        let mut response = response;
        let bytes = response.bytes().await?;
        let mut document = match serde_json::from_slice::<Map<String, Value>>(&bytes) {
            Ok(document) if document.get("$id").is_some_and(Value::is_string) => document,
            _ => return Ok(Response::from_bytes(bytes)?.with_status(status).with_headers(headers)),
        };
        self.staged_view(&mut document).await?;
        let body = serde_json::to_vec(&document)?;
        Ok(Response::from_bytes(body)?.with_status(status).with_headers(headers))
    }

    /// The reference returns a created or updated record with its relationships
    /// populated (`Database::createDocuments()`/`updateDocument()` run
    /// `populateDocuments()` before the response). A create returns only the stored
    /// keys it was given. An update returns the stored keys it was given, and of the
    /// others only a `oneToOne` or `manyToOne` parent key that names a row:
    /// `Relationships::afterDocumentUpdate()` removes every relationship key whose value
    /// did not change, except that one, which it turns back into the related id.
    async fn populate_response(
        &self,
        response: Response,
        creating: bool,
        supplied: &BTreeSet<String>,
    ) -> Result<Response> {
        let status = response.status_code();
        if !matches!(status, 200 | 201) {
            return Ok(response);
        }
        let headers = response.headers().clone();
        let mut response = response;
        let bytes = response.bytes().await?;
        let mut document = match serde_json::from_slice::<Map<String, Value>>(&bytes) {
            Ok(document) if document.get("$id").is_some_and(Value::is_string) => document,
            _ => return Ok(Response::from_bytes(bytes)?.with_status(status).with_headers(headers)),
        };
        for column in self.columns.iter().filter(|column| column.kind == "relationship" && column.available()) {
            if !column.stores_relation_key() {
                continue;
            }
            if supplied.contains(&column.key) {
                if !creating {
                    document.entry(column.key.clone()).or_insert(Value::Null);
                }
                continue;
            }
            let kept = !creating
                && column.relation_type.as_deref() != Some("oneToMany")
                && document.get(&column.key).is_some_and(|value| !value.is_null());
            if !kept {
                document.remove(&column.key);
            }
        }
        self.populate(std::slice::from_mut(&mut document), self.collection, self.columns, 0, None).await?;
        if creating {
            // A created row answers without the virtual key of a relationship to its own
            // collection that it did not name (`children` of `cascade_setup_s1`); the virtual
            // keys of relationships to other collections are populated as `[]`.
            for column in self.columns.iter().filter(|column| column.kind == "relationship" && column.available()) {
                if !column.stores_relation_key()
                    && column.related_collection.as_deref() == Some(self.collection)
                    && !supplied.contains(&column.key)
                {
                    document.remove(&column.key);
                }
            }
        }
        let body = serde_json::to_vec(&document)?;
        Ok(Response::from_bytes(body)?.with_status(status).with_headers(headers))
    }
}

/// `Database::RELATION_MAX_DEPTH`: relationships are populated two levels deep.
const RELATION_MAX_DEPTH: usize = 3;

/// A related row as the reference reads it: every column it stores, `null` when
/// unset, and none of the relationship keys it does not store.
fn related_row(document: &mut Map<String, Value>, columns: &[RecordColumn]) {
    for column in columns.iter().filter(|column| column.kind == "relationship" && column.available()) {
        if column.stores_relation_key() {
            document.entry(column.key.clone()).or_insert(Value::Null);
        } else {
            document.remove(&column.key);
        }
    }
}

fn value_ids(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(items)) => items.iter().filter_map(relation_string).collect(),
        Some(value) => relation_string(value).into_iter().collect(),
        None => Vec::new(),
    }
}

fn relation_string(value: &Value) -> Option<String> {
    relation_id(value).and_then(|value| value.as_str().map(str::to_owned))
}

/// A staged pending view keeps the nested document the caller submitted. When its
/// row is not committed yet, the expansion returns that view instead of dropping it.
fn inline_value(inline: Option<&Value>, id: &str) -> Option<Value> {
    match inline {
        Some(Value::Array(items)) => items
            .iter()
            .find(|item| item.get("$id").and_then(Value::as_str) == Some(id))
            .filter(|item| item.is_object())
            .cloned(),
        Some(value) if value.is_object() && value.get("$id").and_then(Value::as_str) == Some(id) => Some(value.clone()),
        _ => None,
    }
}

/// The relationship keys of a committed read that no select expanded, as the
/// reference's `skipRelationships()` read returns them: a key the row stores is its
/// column (the related id, or `null` when the read is not projected), and a key the
/// row does not store (`oneToMany` parent, `manyToOne` child, `manyToMany`) is not
/// part of the row at all.
fn unpopulated_relations(
    record: &mut Map<String, Value>,
    columns: &[RecordColumn],
    staged: bool,
    projected: bool,
    inbound: &[String],
) {
    if staged {
        return;
    }
    for key in inbound {
        record.entry(key.clone()).or_insert(Value::Null);
    }
    if !projected {
        // `Database::decode()` sets every attribute of the schema, so a row stored
        // before an attribute existed reads it as `null` (`[]` for an array).
        let listed = |column: &&RecordColumn| column.available() || column.provisioning();
        for column in columns.iter().filter(|column| column.kind != "relationship").filter(listed) {
            record
                .entry(column.key.clone())
                .or_insert_with(|| if column.array { Value::Array(Vec::new()) } else { Value::Null });
        }
    }
    for column in columns.iter().filter(|column| column.kind == "relationship" && column.available()) {
        if !column.stores_relation_key() {
            record.remove(&column.key);
        } else if !projected && !record.contains_key(&column.key) {
            record.insert(column.key.clone(), Value::Null);
        }
    }
}

/// A pending transaction view keeps every relationship key, `[]` or `null` when unset.
fn default_relations(record: &mut Map<String, Value>, columns: &[RecordColumn], staged: bool) {
    if !staged {
        return;
    }
    for column in columns.iter().filter(|column| column.kind == "relationship" && column.available()) {
        if record.contains_key(&column.key) {
            continue;
        }
        record.insert(column.key.clone(), if column.array { Value::Array(Vec::new()) } else { Value::Null });
    }
}

fn record_model(record: &mut Map<String, Value>, columns: &[RecordColumn], tables: bool, staged: bool) {
    // A row a transaction only staged is answered as it was staged; a committed row read
    // inside the transaction went through `Database::decode()` like any other read.
    let decoded =
        !staged || record.get("$sequence").and_then(Value::as_str).is_some_and(|sequence| !sequence.is_empty());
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
        } else if column.array
            && column.kind != "relationship"
            && decoded
            && let Some(value) = record.get_mut(&column.key)
            && value.is_null()
        {
            // `Database::decode()` reads a `null` array attribute as `[]`; the stored
            // value stays `null`, so `isNull()` keeps matching it.
            *value = Value::Array(Vec::new());
        } else if column.kind == "datetime"
            && decoded
            && let Some(value) = record.get_mut(&column.key)
        {
            schema::wire_datetime_value(value);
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
