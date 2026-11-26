use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
    js_sys::Date as JsDate,
};

use crate::{
    access::Denial,
    collections::{COLLECTION_RESPONSE, collection_missing, database_missing, decode_id, invalid_id},
    databases::{Family, Grant, valid_id},
    http, identifiers, permissions, project,
};

mod indexes;
pub(crate) mod schema;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Operation {
    Create,
    Update,
    Delete,
}

impl Operation {
    fn name(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Update => "update",
            Self::Delete => "delete",
        }
    }
}

pub struct Route<'a> {
    id: Option<&'a str>,
    database: Option<&'a str>,
    family: Family,
    operation: Operation,
    extra: Option<indexes::Route<'a>>,
}

#[derive(Deserialize)]
struct Check {
    authorized: u8,
    parent: u8,
}

#[derive(Deserialize)]
struct Event {
    payload: String,
}

/// Reference `VectorsDB\Collections\Create`: `dynamic($collection)` on the row
/// `createDocument()` returned, before the attribute and index documents exist.
const VECTOR_CREATE_RESPONSE: &str =
    "json_set(c.response, '$.attributes', json('[]'), '$.indexes', json('[]'), '$.bytesMax', 0, '$.bytesUsed', 0)";

const TABLE_PAYLOAD: &str = "
    json_set(json_remove(payload, '$.documentSecurity', '$.attributes'),
      '$.rowSecurity', json(payload -> '$.documentSecurity'),
      '$.columns', json((SELECT json_group_array(json(
        CASE WHEN json_type(value, '$.relatedCollection') IS NOT NULL
          THEN json_set(json_remove(value, '$.relatedCollection'), '$.relatedTable', value ->> '$.relatedCollection')
          ELSE value END)) FROM json_each(payload, '$.attributes'))),
      '$.indexes', json((SELECT json_group_array(json(
        CASE WHEN json_type(value, '$.attributes') IS NOT NULL
          THEN json_set(json_remove(value, '$.attributes'), '$.columns', json(value -> '$.attributes'))
          ELSE value END)) FROM json_each(payload, '$.indexes'))))";

impl<'a> Route<'a> {
    fn tables(&self) -> bool {
        self.family == Family::Tables
    }

    pub fn lookup(path: &'a str, method: Method) -> Option<Self> {
        if let Some(extra) = indexes::Route::lookup(path, &method) {
            return Some(Self {
                id: None,
                database: None,
                family: Family::Legacy,
                operation: Operation::Update,
                extra: Some(extra),
            });
        }
        let operation = match method {
            Method::Post => Operation::Create,
            Method::Put => Operation::Update,
            Method::Delete => Operation::Delete,
            _ => return None,
        };
        let mut segments = path.strip_prefix("/v1/")?.split('/');
        let family = Family::from_namespace(segments.next()?)?;
        let first_id = segments.next();
        let (database, id) = match segments.next() {
            None => (None, first_id),
            Some(segment) if segment == family.collection_segment() => (first_id, segments.next()),
            _ => return None,
        };
        if segments.next().is_some()
            || first_id == Some("")
            || id == Some("")
            || (operation == Operation::Create) != id.is_none()
        {
            return None;
        }
        Some(Self { id, database, family, operation, extra: None })
    }

    pub async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        if let Some(extra) = self.extra {
            return extra.respond(request, env).await;
        }
        let scope =
            if self.database.is_some() { self.family.collection_scope(true) } else { self.family.write_scope() };
        let db = env.d1("PLATFORM")?;
        let grant = match Grant::authenticate(request, env, &db, scope).await? {
            Ok(grant) => grant,
            Err(denial) => return denial.response(),
        };
        let database = match self.database {
            Some(encoded) => match decode_id(encoded) {
                Some(id) => id,
                None => return invalid_id("databaseId"),
            },
            None => "".into(),
        };
        let creating = self.operation == Operation::Create;
        let body = if self.operation == Operation::Delete
            || request.inner().body().is_none()
            || request.headers().get("content-length")?.as_deref() == Some("0")
        {
            Map::new()
        } else {
            match request.json::<Map<String, Value>>().await {
                Ok(body) => body,
                Err(_) => return http::error(400, "general_argument_invalid", "Invalid JSON object"),
            }
        };
        let (id_parameter, entity) = match (self.database.is_some(), self.tables()) {
            (false, _) => ("databaseId", "database"),
            (true, false) => ("collectionId", "collection"),
            (true, true) => ("tableId", "table"),
        };
        let id = if let Some(encoded) = self.id {
            match decode_id(encoded) {
                Some(id) => id.into_owned(),
                None => return invalid_id(id_parameter),
            }
        } else {
            match body.get(id_parameter).and_then(Value::as_str) {
                Some("unique()") => identifiers::unique()?,
                Some(id) if valid_id(id) => id.to_owned(),
                _ => return invalid_id(id_parameter),
            }
        };
        let now = String::from(JsDate::from(Date::now()).to_iso_string());
        let data = match self.parameters(&body, &id, &database, &now) {
            Ok(data) => data,
            Err(problem) => return problem.response(),
        };
        if creating && self.database.is_some() {
            // The reference resolves the parent and inserts the collection row
            // before it validates the inline attributes and indexes. Preserve
            // that precedence so a missing database is a 404 and a duplicate ID
            // is a 409 even when the schema body is also invalid.
            let types = self.family.allowed_types();
            let present = db
                .prepare(format!(
                    "SELECT EXISTS(SELECT 1 FROM platform_database_catalog
                       WHERE project_id=?1 AND id=?2 AND type IN {types}) AS present"
                ))
                .bind_refs([&D1Type::Text(&grant.project), &D1Type::Text(&database)])?
                .first::<u8>(Some("present"))
                .await?;
            if present != Some(1) {
                let missing = if self.family == Family::Vectors { "%s".to_owned() } else { database.to_string() };
                return database_missing(&missing);
            }
            let duplicate = db
                .prepare(
                    "SELECT EXISTS(SELECT 1 FROM platform_collection_catalog
                       WHERE project_id=?1 AND database_id=?2 AND id=?3) AS present",
                )
                .bind_refs([&D1Type::Text(&grant.project), &D1Type::Text(&database), &D1Type::Text(&id)])?
                .first::<u8>(Some("present"))
                .await?;
            if duplicate == Some(1) {
                let duplicate = if self.family == Family::Vectors { "%s".to_owned() } else { id.clone() };
                return duplicate_entity(entity, true, &duplicate);
            }
        }
        let purge = match flag(&body, "purge", false) {
            Ok(purge) => {
                purge
                    && self.operation == Operation::Update
                    && self.database.is_some()
                    && self.family != Family::Vectors
            }
            Err(problem) => return problem.response(),
        };
        let definitions = if creating && self.database.is_some() {
            match schema::parse(&body, self.family, &data, &now) {
                Ok(definitions) => definitions,
                Err(problem) => return problem.response(),
            }
        } else {
            Vec::new()
        };

        let target = Target {
            route: self,
            db: &db,
            parameters: [&grant.project, &id, &grant.proof, &grant.scopes, &database, &grant.actor],
            entity,
        };
        target.apply(data, definitions, &now, purge).await
    }

    fn parameters(
        &self,
        body: &Map<String, Value>,
        id: &str,
        database: &str,
        now: &str,
    ) -> std::result::Result<Map<String, Value>, Input> {
        if self.operation == Operation::Delete {
            return Ok(Map::new());
        }
        let creating = self.operation == Operation::Create;
        let vectors = self.database.is_some() && self.family == Family::Vectors;
        let mut output = Map::new();
        let name = text(body, "name", 128)?;
        // The reference marks the name required but validates it with Text(128),
        // whose minimum is zero: an explicit empty name is accepted, while a
        // missing one fails before the action runs. DocumentsDB and VectorsDB
        // also declare it without the optional flag on their update routes
        // (database and collection), unlike Legacy and TablesDB.
        let required = creating || matches!(self.family, Family::Documents | Family::Vectors);
        if required && name.is_none() {
            // Utopia HTTP validates a present null against Text(128) instead.
            if body.get("name").is_some_and(Value::is_null) {
                return Err(Input::invalid(
                    "Invalid `name` param: Value must be a valid string and no longer than 128 chars",
                ));
            }
            return Err(Input::invalid("Param \"name\" is not optional."));
        }
        if let Some(name) = name {
            // Legacy, TablesDB and DocumentsDB ignore an empty name on update
            // (`if ($name)`); VectorsDB assigns `$name ?? existing`, so the
            // empty string replaces the current name there.
            if creating || !name.is_empty() || vectors {
                output.insert("name".to_owned(), Value::from(name));
            }
        }
        if let Some(description) = text(body, "description", 1024)?.or(creating.then_some("")) {
            output.insert("description".to_owned(), Value::from(description));
        }
        let enabled = match body.get("enabled") {
            None | Some(Value::Null) => None,
            Some(Value::Bool(value)) => Some(*value),
            Some(_) => return Err(Input::invalid("Invalid `enabled` param: Expected a boolean")),
        };
        if creating || !vectors {
            // A non-nullable Boolean treats an explicit null as omitted and
            // applies the default, so every other family resets `enabled`.
            output.insert("enabled".to_owned(), Value::from(enabled.unwrap_or(true)));
        } else if let Some(enabled) = enabled {
            // VectorsDB update takes a nullable Boolean and falls back to the
            // stored value when the parameter is omitted or null.
            output.insert("enabled".to_owned(), Value::from(enabled));
        }
        if vectors {
            // Create declares `dimension` required, Update optional; both validate
            // it with Range(MIN_VECTOR_DIMENSION, MAX_VECTOR_DIMENSION), and only
            // the optional parameter lets an explicit null through.
            let dimension = body.get("dimension");
            if creating && dimension.is_none() {
                return Err(Input::invalid("Param \"dimension\" is not optional."));
            }
            if let Some(dimension) = dimension.filter(|value| creating || !value.is_null()) {
                let dimension =
                    dimension.as_u64().filter(|dimension| (1..=16_000).contains(dimension)).ok_or_else(|| {
                        Input::invalid("Invalid `dimension` param: Value must be a valid range between 1 and 16,000")
                    })?;
                output.insert("dimension".to_owned(), Value::from(dimension));
            }
        }
        if self.database.is_some() {
            let field = if self.tables() { "rowSecurity" } else { "documentSecurity" };
            output.insert("documentSecurity".to_owned(), Value::from(flag(body, field, false)?));
            if let Some(value) = body.get("permissions").filter(|value| !value.is_null()) {
                output.insert("$permissions".to_owned(), Value::from(collection_grants(value)?));
            } else if creating {
                output.insert("$permissions".to_owned(), json!([]));
            }
        }
        if creating {
            output.insert("$id".to_owned(), Value::from(id));
            output.insert("$createdAt".to_owned(), Value::from(now));
            output.insert("$updatedAt".to_owned(), Value::from(now));
            if self.database.is_some() {
                output.insert("databaseId".to_owned(), Value::from(database));
                output.insert("bytesMax".to_owned(), Value::from(0));
                output.insert("bytesUsed".to_owned(), Value::from(0));
            } else {
                output.insert("type".to_owned(), Value::from(self.family.name()));
                output.insert("status".to_owned(), Value::from("ready"));
            }
        }
        Ok(output)
    }
}

struct Target<'a> {
    route: Route<'a>,
    db: &'a D1Database,
    parameters: [&'a str; 6],
    entity: &'static str,
}

impl Target<'_> {
    async fn apply(
        &self,
        data: Map<String, Value>,
        definitions: Vec<schema::Definition>,
        now: &str,
        purge: bool,
    ) -> Result<Response> {
        let [_, id, _, _, database, _] = self.parameters;
        let operation = self.route.operation;
        let creating = operation == Operation::Create;
        let deleting = operation == Operation::Delete;
        let collection = self.route.database.is_some();
        let vector_write = collection && self.route.family == Family::Vectors && !deleting;
        let (table, identity, response) = if collection {
            let response = if vector_write && creating {
                // VectorsDB Create answers with the metadata row it has just
                // inserted: the default attributes and index are written after
                // it, and it never calls `addRowBytesInfo()`.
                VECTOR_CREATE_RESPONSE.to_owned()
            } else if vector_write || deleting {
                // VectorsDB Update and every Delete event payload render the
                // collection without `addRowBytesInfo()`: the model defaults.
                format!("json_set({COLLECTION_RESPONSE}, '$.bytesMax', 0, '$.bytesUsed', 0)")
            } else {
                COLLECTION_RESPONSE.to_owned()
            };
            (
                "platform_collection_catalog",
                "c.project_id = ?1 AND c.id = ?2 AND c.database_id = ?5".to_owned(),
                response,
            )
        } else {
            (
                "platform_database_catalog",
                format!(
                    "c.project_id = ?1 AND c.id = ?2 AND ?5 = '' AND c.type IN {}",
                    self.route.family.allowed_types()
                ),
                "c.response".to_owned(),
            )
        };
        let parent = if collection {
            format!(
                "EXISTS (SELECT 1 FROM platform_database_catalog WHERE project_id=?1 AND id=?5 AND type IN {})",
                self.route.family.allowed_types()
            )
        } else {
            "?5 = ''".to_owned()
        };
        let grant = project::GRANTED.replace("?3", "?4").replace("?2", "?3");
        let authorized = format!("({grant} AND ?6 = coalesce(json_extract(?3, '$.user'), ''))");
        let target = format!("{identity} AND ({parent}) AND {authorized}");
        let check = self.bind(format!("SELECT {authorized} AS authorized, ({parent}) AS parent"), &[])?;

        let token = if deleting { String::new() } else { identifiers::mutation_token()? };
        let name = operation.name();
        let event = if collection {
            let group = if self.route.tables() { "tables" } else { "collections" };
            format!("databases.{database}.{group}.{id}.{name}")
        } else {
            format!("databases.{id}.{name}")
        };
        let audit = format!("{}.{name}", self.entity);
        let resource =
            if collection { format!("database/{database}/{}/{id}", self.entity) } else { format!("database/{id}") };
        let payload = if self.route.tables() && collection { TABLE_PAYLOAD } else { "payload" };
        let outbox = self.bind(
            format!("WITH model AS (
                         SELECT {response} AS payload FROM {table} c
                         WHERE {target} AND (?7 = '' OR c.mutation_token = ?7)
                     )
                     INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
                     SELECT ?1, ?6, ?8, ?9, ?10, {payload}, strftime('%Y-%m-%dT%H:%M:%fZ', 'now') FROM model
                     RETURNING payload"),
            &[&token, &event, &audit, &resource],
        )?;
        let mut statements = vec![check];
        if creating {
            let payload = serde_json::to_string(&data)?;
            let sequence = "coalesce((SELECT last_sequence FROM platform_catalog_sequences
                                      WHERE project_id = ?1 AND database_id = ?5), 0) + 1";
            let (fields, values) = if collection {
                (
                    "project_id, database_id, id, source_sequence, response, mutation_token",
                    format!("?1, ?5, ?2, {sequence}, ?7, ?8"),
                )
            } else {
                (
                    "project_id, id, type, source_sequence, response, mutation_token",
                    format!("?1, ?2, json_extract(?7, '$.type'), {sequence}, ?7, ?8"),
                )
            };
            let identity = if collection { "project_id, database_id, id" } else { "project_id, id" };
            statements.push(self.bind(
                format!(
                    "INSERT INTO {table} ({fields}) SELECT {values}
                         WHERE ({parent}) AND {authorized}
                         ON CONFLICT ({identity}) DO NOTHING"
                ),
                &[&payload, &token],
            )?);
            if !definitions.is_empty() {
                let definitions = serde_json::to_string(&definitions)?;
                if definitions.len() > 2_000_000 {
                    return http::error(413, "general_payload_too_large", "Schema exceeds D1's value size limit.");
                }
                statements.push(self.bind(
                    format!(r#"INSERT INTO platform_collection_schema
                               (project_id, database_id, collection_id, kind, key, position, definition, validation)
                               SELECT ?1, ?5, ?2, item.value ->> '$.kind', item.value ->> '$.key',
                                      item.value ->> '$.position',
                                      CASE WHEN item.value ->> '$.kind' = 'index' THEN
                                           json_set(item.value -> '$.definition', '$."$id"',
                                                    coalesce(d.source_sequence, d.rowid) || '_' || c.source_sequence || '_' || (item.value ->> '$.key'))
                                           ELSE item.value -> '$.definition' END,
                                      CASE WHEN item.value ->> '$.kind' = 'attribute' THEN item.value -> '$.validation' END
                               FROM platform_collection_catalog c
                               JOIN platform_database_catalog d ON d.project_id = c.project_id AND d.id = c.database_id
                               JOIN json_each(?8) item
                               WHERE {target} AND c.mutation_token = ?7"#),
                    &[&token, &definitions],
                )?);
            }
        } else if !deleting {
            let patch = serde_json::to_string(&data)?;
            statements.push(self.bind(
                format!(
                    r#"UPDATE {table} AS c SET mutation_token = ?8,
                           response = CASE WHEN json_patch(c.response, ?7) = c.response THEN c.response
                                      ELSE json_set(json_patch(c.response, ?7), '$."$updatedAt"', ?9) END
                           WHERE {target}"#
                ),
                &[&patch, &token, now],
            )?);
        }
        if purge && collection && !deleting {
            // The reference `purge` parameter drops every cached list response
            // for the collection in the same operation that changes it.
            statements.push(
                self.bind_prefix(
                    "DELETE FROM platform_list_cache
                 WHERE project_id = ?1 AND database_id = ?5 AND collection_id = ?2"
                        .to_owned(),
                    5,
                    &[],
                )?,
            );
        }
        let event_index = statements.len();
        statements.push(outbox);
        if deleting {
            let cleanup = if collection { self.delete_collection() } else { self.delete_database() };
            match cleanup {
                Ok(cleanup) => statements.extend(cleanup),
                Err(error) => {
                    worker::console_error!("catalog cleanup preparation failed: {error}");
                    return Err(error);
                }
            }
            statements.push(self.bind(format!("DELETE FROM {table} AS c WHERE {target}"), &[])?);
        }

        let results = match self.db.batch(statements).await {
            Ok(results) => results,
            Err(error) => {
                worker::console_error!("catalog write batch failed: {error}");
                return Err(error);
            }
        };
        let result_error = || worker::Error::RustError("missing catalog mutation result".to_owned());
        let check = results
            .first()
            .ok_or_else(result_error)?
            .results::<Check>()?
            .pop()
            .ok_or_else(|| worker::Error::RustError("missing catalog condition row".to_owned()))?;
        if check.authorized == 0 {
            return Denial::Unauthorized.response();
        }
        if check.parent == 0 {
            return database_missing(if vector_write { "%s" } else { database });
        }
        let event = results.get(event_index).ok_or_else(result_error)?.results::<Event>()?.pop();
        let Some(event) = event else {
            if creating {
                let entity = if collection { self.entity } else { "database" };
                let id = if vector_write { "%s" } else { id };
                return duplicate_entity(entity, collection, id);
            }
            return if collection {
                collection_missing(self.route.tables(), if vector_write { "%s" } else { id })
            } else {
                database_missing(id)
            };
        };
        if deleting {
            return Ok(Response::empty()?.with_status(204));
        }
        let payload: Map<String, Value> = serde_json::from_str(&event.payload)?;
        Ok(http::json_response(&payload)?.with_status(if creating { 201 } else { 200 }))
    }

    /// Remove every trace of one collection before its catalog row is deleted.
    ///
    /// The reference delete controller drops the collection metadata and lets the
    /// database worker drop its table and the relationship attributes declared on
    /// other collections. Here all of it runs in the caller's batch: the inverse
    /// keys stored on peer rows, the peer relationship attributes, the collection's
    /// own schema and rows, and its `manyToMany` junctions. The catalog row is
    /// deleted afterwards, cascading the sequences, import parts and schema jobs
    /// that still point at it.
    fn delete_collection(&self) -> Result<Vec<D1PreparedStatement>> {
        Ok(vec![
            // Peer rows keep their data but lose the key of a relationship attribute
            // that is about to disappear. Rebuild the object in place so several
            // peer attributes are removed at once, whatever their keys.
            self.bind_prefix(
                r#"UPDATE platform_data_records AS r
                   SET response = coalesce((
                     SELECT json_group_object(e.key, CASE e.type
                         WHEN 'array' THEN json(e.value)
                         WHEN 'object' THEN json(e.value)
                         WHEN 'true' THEN json('true')
                         WHEN 'false' THEN json('false')
                         WHEN 'null' THEN NULL
                         ELSE e.value END)
                     FROM json_each(r.response) AS e
                     WHERE e.key NOT IN (
                       SELECT s.key FROM platform_collection_schema AS s
                       WHERE s.project_id = r.project_id AND s.database_id = r.database_id
                         AND s.collection_id = r.collection_id AND s.kind = 'attribute'
                         AND json_extract(s.definition, '$.type') = 'relationship'
                         AND json_extract(s.definition, '$.relatedCollection') = ?2
                     )), '{}')
                   WHERE r.project_id = ?1 AND r.database_id = ?5 AND r.collection_id <> ?2
                     AND EXISTS (
                       SELECT 1 FROM json_each(r.response) AS e
                       JOIN platform_collection_schema AS s
                         ON s.project_id = r.project_id AND s.database_id = r.database_id
                        AND s.collection_id = r.collection_id AND s.kind = 'attribute'
                       WHERE e.key = s.key
                         AND json_extract(s.definition, '$.type') = 'relationship'
                         AND json_extract(s.definition, '$.relatedCollection') = ?2)"#
                    .to_owned(),
                5,
                &[],
            )?,
            // Two-way inverses and one-way peers point at the deleted collection.
            self.bind_prefix(
                "DELETE FROM platform_collection_schema
                 WHERE project_id = ?1 AND database_id = ?5 AND kind = 'attribute'
                   AND collection_id <> ?2
                   AND json_extract(definition, '$.type') = 'relationship'
                   AND json_extract(definition, '$.relatedCollection') = ?2"
                    .to_owned(),
                5,
                &[],
            )?,
            // The deleted collection's own attributes and indexes. These statements
            // run after the event above so its payload still shows the full schema.
            self.bind_prefix(
                "DELETE FROM platform_collection_schema
                 WHERE project_id = ?1 AND database_id = ?5 AND collection_id = ?2"
                    .to_owned(),
                5,
                &[],
            )?,
            self.bind_prefix(
                "DELETE FROM platform_data_records
                 WHERE project_id = ?1 AND database_id = ?5 AND collection_id = ?2"
                    .to_owned(),
                5,
                &[],
            )?,
            // Junction rows are not tied by a foreign key: drop both orientations.
            self.bind_prefix(
                "DELETE FROM platform_record_relations
                 WHERE project_id = ?1 AND database_id = ?5
                   AND (parent_collection_id = ?2 OR child_collection_id = ?2)"
                    .to_owned(),
                5,
                &[],
            )?,
            // A recreated collection starts from revision zero, so cached lists of
            // the deleted one must not survive it.
            self.bind_prefix(
                "DELETE FROM platform_list_cache
                 WHERE project_id = ?1 AND database_id = ?5 AND collection_id = ?2"
                    .to_owned(),
                5,
                &[],
            )?,
        ])
    }

    /// Remove the collections of one database and every project-scoped row
    /// that points at them.
    ///
    /// `platform_collection_catalog` cascades the schema, rows, sequences and
    /// schema jobs, but `platform_record_relations` and `platform_list_cache`
    /// have no foreign key to a collection: a database deleted without these
    /// statements would leave junction rows and cached responses for a
    /// database and collection pair that can be recreated with the same IDs.
    /// The statements run in the caller's batch after the event snapshot, so
    /// the delete and its audit stay atomic.
    fn delete_database(&self) -> Result<Vec<D1PreparedStatement>> {
        Ok(vec![
            self.bind_prefix(
                "DELETE FROM platform_record_relations WHERE project_id = ?1 AND database_id = ?2".to_owned(),
                2,
                &[],
            )?,
            self.bind_prefix(
                "DELETE FROM platform_list_cache WHERE project_id = ?1 AND database_id = ?2".to_owned(),
                2,
                &[],
            )?,
            self.bind_prefix(
                "DELETE FROM platform_data_records WHERE project_id = ?1 AND database_id = ?2".to_owned(),
                2,
                &[],
            )?,
            self.bind_prefix(
                "DELETE FROM platform_record_import_parts WHERE project_id = ?1 AND database_id = ?2".to_owned(),
                2,
                &[],
            )?,
            self.bind_prefix(
                "DELETE FROM platform_collection_schema WHERE project_id = ?1 AND database_id = ?2".to_owned(),
                2,
                &[],
            )?,
            self.bind_prefix(
                "DELETE FROM platform_schema_jobs WHERE project_id = ?1 AND database_id = ?2".to_owned(),
                2,
                &[],
            )?,
            self.bind_prefix(
                "DELETE FROM platform_record_sequences WHERE project_id = ?1 AND database_id = ?2".to_owned(),
                2,
                &[],
            )?,
            self.bind_prefix(
                "DELETE FROM platform_collection_catalog WHERE project_id = ?1 AND database_id = ?2".to_owned(),
                2,
                &[],
            )?,
        ])
    }

    fn bind_prefix(&self, sql: String, count: usize, extra: &[&str]) -> Result<D1PreparedStatement> {
        let args =
            self.parameters[..count].iter().copied().chain(extra.iter().copied()).map(D1Type::Text).collect::<Vec<_>>();
        self.db.prepare(sql).bind_refs(args.iter())
    }

    fn bind(&self, sql: String, extra: &[&str]) -> Result<D1PreparedStatement> {
        let args = self.parameters.into_iter().chain(extra.iter().copied()).map(D1Type::Text).collect::<Vec<_>>();
        self.db.prepare(sql).bind_refs(args.iter())
    }
}

fn duplicate_entity(entity: &str, collection: bool, id: &str) -> Result<Response> {
    let article = if collection { "A " } else { "" };
    let display = if collection { entity.to_owned() } else { "Database".to_owned() };
    http::error(
        409,
        &format!("{entity}_already_exists"),
        &format!(
            "{article}{display} with the requested ID '{id}' already exists. Try again with a different ID or use ID.unique() to generate a unique ID."
        ),
    )
}

pub(crate) struct Input {
    message: String,
    code: &'static str,
    status: u16,
}

impl Input {
    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self { message: message.into(), code: "general_argument_invalid", status: 400 }
    }

    pub(crate) fn unsupported(message: impl Into<String>) -> Self {
        Self { message: message.into(), code: "general_query_unsupported", status: 501 }
    }

    pub(crate) fn bad_request(message: impl Into<String>) -> Self {
        Self { message: message.into(), code: "general_bad_request", status: 400 }
    }

    pub(crate) fn coded(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self { message: message.into(), code, status }
    }

    pub(crate) fn response(self) -> Result<Response> {
        http::error(self.status, self.code, &self.message)
    }
}

fn text<'a>(body: &'a Map<String, Value>, name: &str, max: usize) -> std::result::Result<Option<&'a str>, Input> {
    body.get(name)
        .filter(|value| !value.is_null())
        .map(|value| {
            value.as_str().filter(|value| value.chars().count() <= max).ok_or_else(|| {
                Input::invalid(format!("Invalid `{name}` param: Expected a string of at most {max} characters"))
            })
        })
        .transpose()
}

fn flag(body: &Map<String, Value>, name: &str, default: bool) -> std::result::Result<bool, Input> {
    match body.get(name) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(value)) => Ok(*value),
        _ => Err(Input::invalid(format!("Invalid `{name}` param: Expected a boolean"))),
    }
}

fn collection_grants(value: &Value) -> std::result::Result<Vec<String>, Input> {
    let invalid = || Input::invalid("Invalid `permissions` param: Expected up to 100 valid permissions");
    let array = value.as_array().filter(|items| items.len() <= 100).ok_or_else(invalid)?;
    let mut grants = Vec::new();
    for value in array {
        let (action, role) = value.as_str().and_then(|raw| permissions::parse(raw, true)).ok_or_else(invalid)?;
        let actions: &[&str] = if action == "write" { &["create", "update", "delete"] } else { &[action] };
        for action in actions {
            let grant = permissions::format(action, role);
            if !grants.contains(&grant) {
                grants.push(grant);
            }
        }
    }
    Ok(grants)
}
