use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1PreparedStatement, D1Type},
    js_sys::Date as JsDate,
};

use crate::{
    access::{self, Access, Denial, Scope},
    catalog_writes::schema,
    collections::{collection_missing, database_missing, decode_id, invalid_id},
    databases::valid_id,
    events, http, identifiers, project,
};

mod jobs;

pub async fn apply(db: &D1Database, id: &str) -> Result<bool> {
    jobs::apply(db, id).await
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Operation {
    Create,
    Update,
    Delete,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Kind {
    Attribute,
    Index,
}

impl Kind {
    fn stored(self) -> &'static str {
        match self {
            Self::Attribute => "attribute",
            Self::Index => "index",
        }
    }
}

pub struct Route<'a> {
    tables: bool,
    database: &'a str,
    collection: &'a str,
    kind: Kind,
    operation: Operation,
    attribute_type: Option<&'static str>,
    key: Option<&'a str>,
}

#[derive(Deserialize)]
struct Snapshot {
    revision: Option<String>,
    definition: Option<String>,
    validation: Option<String>,
    attributes: String,
    indexed: u8,
    count: u32,
    active_job: u8,
}

#[derive(Deserialize)]
struct Column {
    key: String,
    array: u8,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct Event {
    payload: String,
}

const ADDRESS: &str = "project_id = ?1 AND database_id = ?2 AND collection_id = ?3";
const ENTRY: &str = "project_id = ?1 AND database_id = ?2 AND collection_id = ?3 AND kind = ?4 AND key = ?5";
/// `project::GRANTED` with `?6` the credential proof (`{"key": digest}` or the
/// admin console session), `?7` the route scopes and `?8` the request time.
const KEY_VALID: project::GrantedAt = project::GrantedAt { proof: "?6", scopes: "?7", now: "?8" };
const CURRENT: &str = "SELECT 1 FROM platform_collection_catalog
    WHERE project_id = ?1 AND database_id = ?2 AND id = ?3
      AND (coalesce(source_sequence, rowid) || ':' || schema_revision) = ?9";

impl<'a> Route<'a> {
    pub fn lookup(path: &'a str, method: Method) -> Option<Self> {
        let mut parts = path.strip_prefix("/v1/")?.split('/');
        let (tables, parent, attributes) = match parts.next()? {
            "databases" => (false, "collections", "attributes"),
            "tablesdb" => (true, "tables", "columns"),
            _ => return None,
        };
        let database = parts.next().filter(|value| !value.is_empty())?;
        if parts.next()? != parent {
            return None;
        }
        let collection = parts.next().filter(|value| !value.is_empty())?;
        let kind = match parts.next()? {
            "indexes" => Kind::Index,
            value if value == attributes => Kind::Attribute,
            _ => return None,
        };
        let next = parts.next();
        let (operation, attribute_type, key) = match (kind, method, next) {
            (Kind::Index, Method::Post, None) => (Operation::Create, None, None),
            (Kind::Attribute, Method::Post, Some(kind)) => (Operation::Create, Some(attribute_type(kind)?), None),
            (Kind::Attribute, Method::Patch, Some(kind)) => {
                (Operation::Update, Some(attribute_type(kind)?), Some(parts.next()?))
            }
            (_, Method::Delete, Some(key)) => (Operation::Delete, None, Some(key)),
            _ => return None,
        };
        if key == Some("") || parts.next().is_some() {
            return None;
        }
        Some(Self { tables, database, collection, kind, operation, attribute_type, key })
    }

    pub async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        let scope = match (self.tables, self.kind) {
            (false, _) => Scope::CollectionsWrite,
            (true, Kind::Attribute) => Scope::ColumnsWrite,
            (true, Kind::Index) => Scope::IndexesWrite,
        };
        // `digest` is the credential proof every statement re-checks through
        // `project::GRANTED`: the project key, or the admin console session.
        let (project, digest) = match access::require(request, env, scope).await? {
            Access::Granted { project, session, key_digest } => {
                match project::granted_proof(request, &project, session.as_ref(), key_digest.as_deref())? {
                    Some(proof) => (project, proof),
                    None => return Denial::Unauthorized.response(),
                }
            }
            Access::Denied(denial) => return denial.response(),
        };
        let Some(database) = decode_id(self.database) else {
            return invalid_id("databaseId");
        };
        let Some(collection) = decode_id(self.collection) else {
            return invalid_id(if self.tables { "tableId" } else { "collectionId" });
        };
        // A relationship update has no required parameter, so an empty PATCH is
        // a valid no-op (the reference router fills every optional param). The
        // typed attribute updates still reject it through their `required`
        // check, exactly like a body that omits the field.
        let bodyless = || -> Result<bool> {
            Ok(request.inner().body().is_none() || request.headers().get("content-length")?.as_deref() == Some("0"))
        };
        let mut body = if self.operation == Operation::Delete || (self.operation == Operation::Update && bodyless()?) {
            Map::new()
        } else {
            match request.json::<Map<String, Value>>().await {
                Ok(body) => body,
                Err(_) => return http::error(400, "general_argument_invalid", "Invalid JSON object"),
            }
        };
        if self.operation == Operation::Create && self.attribute_type == Some("relationship") {
            return self.create_relationship(body, env, scope, &project, &digest, &database, &collection).await;
        }
        let key = match self.key {
            Some(value) => decode_id(value),
            None => body.get("key").and_then(Value::as_str).filter(|key| valid_id(key)).map(Into::into),
        };
        let Some(key) = key.map(|key| key.into_owned()) else {
            return invalid_id("key");
        };
        let db = env.d1("PLATFORM")?;
        let kind = self.kind.stored();
        let args = [project.as_str(), &database, &collection, kind, &key];
        let Some(snapshot) = snapshot(&db, args).await? else {
            return database_missing(&database);
        };
        let Some(revision) = snapshot.revision.as_deref() else {
            return collection_missing(self.tables, &collection);
        };
        let clock = Date::now();
        let milliseconds = clock.as_millis().to_string();
        let now = String::from(JsDate::from(clock).to_iso_string());
        let scopes = serde_json::to_string(scope.names())?;
        let context = Mutation {
            db: &db,
            route: &self,
            args: [args[0], args[1], args[2], kind, args[4], &digest, &scopes, &milliseconds, revision],
            now: &now,
        };
        match self.operation {
            Operation::Create => {
                if snapshot.count >= 100 {
                    return self.error(400, "limit_exceeded", "The maximum number of schema entries has been reached.");
                }
                // The reference validates the new definition before it inserts,
                // so an invalid body wins over a key that already exists. The
                // duplicate check therefore runs after the definition is built.
                let definition = if let Some(kind) = self.attribute_type {
                    // Every non-relationship attribute route declares
                    // `->param('required', null, new Boolean(), ...)` without the
                    // optional flag (Attributes/*/Create.php), so the reference
                    // refuses a missing value before the Boolean check.
                    match body.get("required") {
                        None => {
                            return http::error(400, "general_argument_invalid", "Param \"required\" is not optional.");
                        }
                        Some(Value::Bool(_)) => {}
                        Some(_) => {
                            return http::error(
                                400,
                                "general_argument_invalid",
                                "Invalid `required` param: Expected a boolean",
                            );
                        }
                    }
                    body.insert("type".to_owned(), Value::from(kind));
                    schema::attribute(&body, 0, &now)
                } else {
                    let columns: Vec<Column> = serde_json::from_str(&snapshot.attributes)?;
                    let columns = columns
                        .into_iter()
                        .map(|column| {
                            (column.key, schema::KnownAttribute { array: column.array != 0, kind: column.kind })
                        })
                        .collect::<BTreeMap<_, _>>();
                    // An attribute that exists but is still provisioning is a
                    // different failure from one that does not exist: the
                    // reference answers `*_not_available` so a client can retry.
                    if let Some(pending) = pending_attribute(&db, [args[0], args[1], args[2]], &body).await? {
                        return self.error(
                            400,
                            "not_available",
                            &format!("The requested attribute or column '{pending}' is not yet available."),
                        );
                    }
                    for field in ["orders", "lengths"] {
                        if body.get(field).and_then(Value::as_array).is_some_and(Vec::is_empty) {
                            body.remove(field);
                        }
                    }
                    schema::index(
                        &body,
                        &columns,
                        0,
                        &now,
                        if self.tables { crate::databases::Family::Tables } else { crate::databases::Family::Legacy },
                    )
                };
                let definition = match definition {
                    Ok(definition) => definition,
                    Err(error) => return error.response(),
                };
                if snapshot.definition.is_some() {
                    return self.duplicate(&key);
                }
                context.create(definition, env).await
            }
            Operation::Update | Operation::Delete => {
                let Some(definition) = snapshot.definition else {
                    return self.missing(&key);
                };
                let current: Map<String, Value> = serde_json::from_str(&definition)?;
                if current.get("type").and_then(Value::as_str) == Some("relationship") {
                    if self.operation == Operation::Update {
                        if self.attribute_type != Some("relationship") {
                            return self.error(
                                400,
                                "type_invalid",
                                &format!("The requested attribute or column '{key}' has a different type."),
                            );
                        }
                        return context.update_relationship(&current, body).await;
                    }
                    if snapshot.indexed != 0 {
                        return self.dependency(&key);
                    }
                    if current.get("status").and_then(Value::as_str) == Some("deleting") && snapshot.active_job != 0 {
                        return Ok(Response::empty()?.with_status(204));
                    }
                    return context.delete_relationship(&current, env).await;
                }
                if self.operation == Operation::Delete {
                    // The reference's IndexDependency validator only refuses an array attribute on an
                    // adapter with `IndexArrayCast` (MySQL). Its PostgreSQL adapter never refuses: the
                    // deletion job removes the attribute from every index instead (see `jobs::apply`).
                    if current.get("status").and_then(Value::as_str) == Some("deleting") && snapshot.active_job != 0 {
                        return Ok(Response::empty()?.with_status(204));
                    }
                    return context.delete(env).await;
                }
                if current.get("status").and_then(Value::as_str).is_some_and(|value| value != "available") {
                    return self.error(400, "not_available", "The requested attribute or column is not yet available.");
                }
                let previous = snapshot.validation.as_deref().map(serde_json::from_str).transpose()?.unwrap_or(current);
                context.update(body, previous).await
            }
        }
    }

    async fn create_relationship(
        &self,
        body: Map<String, Value>,
        env: &Env,
        scope: Scope,
        project: &str,
        digest: &str,
        database: &str,
        collection: &str,
    ) -> Result<Response> {
        let Some(related) = body
            .get(if self.tables { "relatedTableId" } else { "relatedCollectionId" })
            .or_else(|| body.get("relatedCollectionId"))
            .and_then(Value::as_str)
            .and_then(|value| valid_id(value).then_some(value))
        else {
            return invalid_id(if self.tables { "relatedTableId" } else { "relatedCollectionId" });
        };
        let relation_type = body
            .get("relationType")
            .or_else(|| body.get("type"))
            .and_then(Value::as_str)
            .filter(|value| matches!(*value, "oneToOne" | "oneToMany" | "manyToOne" | "manyToMany"));
        let Some(relation_type) = relation_type else {
            return http::error(400, "general_argument_invalid", "Invalid `type` param");
        };
        let two_way = match body.get("twoWay") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(value)) => *value,
            Some(_) => {
                return http::error(400, "general_argument_invalid", "Invalid `twoWay` param: Expected a boolean");
            }
        };
        let key = match body.get("key") {
            None | Some(Value::Null) => related.to_owned(),
            Some(Value::String(value)) if valid_id(value) => value.clone(),
            Some(_) => return invalid_id("key"),
        };
        let two_way_key = match body.get("twoWayKey") {
            None | Some(Value::Null) => collection.to_owned(),
            Some(Value::String(value)) if valid_id(value) => value.clone(),
            Some(_) => return invalid_id("twoWayKey"),
        };
        let on_delete = match body.get("onDelete") {
            None | Some(Value::Null) => "restrict".to_owned(),
            Some(Value::String(value)) if matches!(value.as_str(), "cascade" | "restrict" | "setNull") => value.clone(),
            Some(_) => {
                return http::error(400, "general_argument_invalid", "Invalid `onDelete` param");
            }
        };
        let description = match body.get("description") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(value)) if value.chars().count() <= 1024 => value.clone(),
            Some(_) => return http::error(400, "general_argument_invalid", "Invalid `description` param"),
        };
        let db = env.d1("PLATFORM")?;
        let kind = self.kind.stored();
        let Some(parent_snapshot) = snapshot(&db, [project, database, collection, kind, &key]).await? else {
            return database_missing(database);
        };
        if parent_snapshot.revision.is_none() {
            return collection_missing(self.tables, collection);
        }
        if parent_snapshot.definition.is_some() {
            return self.duplicate(&key);
        }
        let Some(child_snapshot) = snapshot(&db, [project, database, related, kind, &two_way_key]).await? else {
            return database_missing(database);
        };
        if child_snapshot.revision.is_none() {
            return collection_missing(self.tables, related);
        }
        if two_way && child_snapshot.definition.is_some() {
            return self.duplicate(&two_way_key);
        }
        // The reference scans the parent's relationship attributes before it
        // inserts: a key that matches case-insensitively is a duplicate, and a
        // second `manyToMany` to the same related collection is refused
        // outright. The `twoWayKey`/related pair check below is the reference's
        // third conflict rule.
        #[derive(Deserialize)]
        struct Conflicts {
            same_key: u8,
            many_to_many: u8,
            conflict: u8,
        }
        let conflicts = db
            .prepare(
                "SELECT
                   EXISTS(
                     SELECT 1 FROM platform_collection_schema
                     WHERE project_id=?1 AND database_id=?2 AND collection_id=?3 AND kind='attribute'
                       AND json_extract(definition,'$.type')='relationship'
                       AND lower(json_extract(definition,'$.key'))=lower(?4)
                   ) AS same_key,
                   EXISTS(
                     SELECT 1 FROM platform_collection_schema
                     WHERE project_id=?1 AND database_id=?2 AND collection_id=?3 AND kind='attribute'
                       AND json_extract(definition,'$.type')='relationship'
                       AND json_extract(definition,'$.relationType')='manyToMany'
                       AND json_extract(definition,'$.relatedCollection')=?5
                   ) AS many_to_many,
                   EXISTS(
                     SELECT 1 FROM platform_collection_schema
                     WHERE project_id=?1 AND database_id=?2 AND collection_id=?3 AND kind='attribute'
                       AND json_extract(definition,'$.type')='relationship'
                       AND lower(json_extract(definition,'$.twoWayKey'))=lower(?6)
                       AND json_extract(definition,'$.relatedCollection')=?5
                   ) AS conflict",
            )
            .bind_refs([project, database, collection, &key, related, &two_way_key].map(D1Type::Text).iter())?
            .first::<Conflicts>(None)
            .await?;
        let Some(conflicts) = conflicts else {
            return database_missing(database);
        };
        if conflicts.same_key != 0 {
            return self.duplicate(&key);
        }
        if relation_type == "manyToMany" && conflicts.many_to_many != 0 {
            let parent = if self.tables { "table" } else { "collection" };
            return self.error(
                409,
                "already_exists",
                &format!(
                    "Creating more than one \"manyToMany\" relationship on the same {parent} is currently not permitted."
                ),
            );
        }
        if conflicts.conflict != 0 {
            return self.duplicate(&two_way_key);
        }
        if two_way && child_snapshot.count >= 100 {
            return self.error(400, "limit_exceeded", "The maximum number of schema entries has been reached.");
        }
        let clock = Date::now();
        let milliseconds = clock.as_millis().to_string();
        let now = String::from(JsDate::from(clock).to_iso_string());
        let scopes = serde_json::to_string(scope.names())?;
        let parent_args = [
            project,
            database,
            collection,
            kind,
            &key,
            digest,
            &scopes,
            &milliseconds,
            parent_snapshot.revision.as_deref().expect("checked revision"),
        ];
        let parent_route = Route {
            tables: self.tables,
            database,
            collection,
            kind: Kind::Attribute,
            operation: Operation::Create,
            attribute_type: Some("relationship"),
            key: Some(&key),
        };
        let parent = Mutation { db: &db, route: &parent_route, args: parent_args, now: &now };
        let parent_definition = schema::relationship(
            &key,
            related,
            relation_type,
            two_way,
            &two_way_key,
            &on_delete,
            "parent",
            &description,
            &now,
        );
        if !two_way {
            return parent.create_available(parent_definition).await;
        }
        let (parent_insert, token) = parent.available_insert(parent_definition)?;
        let child_definition =
            schema::relationship(&two_way_key, collection, relation_type, true, &key, &on_delete, "child", "", &now);
        let child_payload = serde_json::to_string(&child_definition.definition)?;
        let child_validation = child_definition.validation.as_ref().map(serde_json::to_string).transpose()?;
        let child_insert = db
            .prepare(
                "INSERT INTO platform_collection_schema
                   (project_id, database_id, collection_id, kind, key, position, definition, validation, mutation_token)
                 SELECT ?1, ?2, ?3, 'attribute', ?4,
                   coalesce((SELECT max(position) FROM platform_collection_schema
                     WHERE project_id=?1 AND database_id=?2 AND collection_id=?3 AND kind='attribute'), -1) + 1,
                   ?5, ?6, ?7
                 WHERE EXISTS(SELECT 1 FROM platform_collection_schema p
                   WHERE p.project_id=?1 AND p.database_id=?2 AND p.collection_id=?9
                     AND p.kind='attribute' AND p.key=?8 AND p.mutation_token=?7)
                 ON CONFLICT (project_id, database_id, collection_id, kind, key) DO NOTHING",
            )
            .bind_refs(
                [project, database, related, &two_way_key, &child_payload].map(D1Type::Text).iter().chain(
                    [
                        child_validation.as_deref().map_or(D1Type::Null, D1Type::Text),
                        D1Type::Text(&token),
                        D1Type::Text(&key),
                        D1Type::Text(collection),
                    ]
                    .iter(),
                ),
            )?;
        let event = parent.event("create", &key, &key, &token)?;
        let results = db.batch(vec![parent_insert, child_insert, event]).await?;
        let event = results.get(2).ok_or_else(missing_result)?.results::<Event>()?.pop();
        let Some(event) = event else {
            return parent.concurrent_change().await;
        };
        Ok(http::json_response(&parent.accepted_relationship(serde_json::from_str::<Value>(&event.payload)?))?
            .with_status(202))
    }

    fn model(&self) -> (&'static str, &'static str, &'static str, &'static str) {
        match (self.tables, self.kind) {
            (false, Kind::Attribute) => ("collections", "attributes", "attribute", "Attribute"),
            (true, Kind::Attribute) => ("tables", "columns", "column", "Column"),
            (false, Kind::Index) => ("collections", "indexes", "index", "Index"),
            (true, Kind::Index) => ("tables", "indexes", "column_index", "Index"),
        }
    }

    fn missing(&self, key: &str) -> Result<Response> {
        self.error(404, "not_found", &format!("{} with the requested key '{key}' could not be found.", self.model().3))
    }

    fn duplicate(&self, key: &str) -> Result<Response> {
        let entity = self.model().3;
        self.error(
            409,
            "already_exists",
            &format!("{entity} with the requested key '{key}' already exists. Try again with a different key."),
        )
    }

    fn dependency(&self, key: &str) -> Result<Response> {
        let code = if self.tables { "column_index_dependency" } else { "index_dependency" };
        http::error(
            409,
            code,
            &format!(
                "{} '{key}' cannot be renamed or deleted. Please remove the associated index first.",
                self.model().3
            ),
        )
    }

    fn error(&self, status: u16, suffix: &str, message: &str) -> Result<Response> {
        http::error(status, &format!("{}_{suffix}", self.model().2), message)
    }
}

/// The first attribute of `body` that exists in the collection but is not
/// `available` yet. The dedicated index route counts it as unavailable rather
/// than unknown.
async fn pending_attribute(db: &D1Database, args: [&str; 3], body: &Map<String, Value>) -> Result<Option<String>> {
    let names = body.get("attributes").or_else(|| body.get("columns")).and_then(Value::as_array);
    let Some(names) = names.filter(|names| !names.is_empty()) else {
        return Ok(None);
    };
    let names = serde_json::to_string(names)?;
    let [project, database, collection] = args;
    db.prepare(
        "SELECT key FROM platform_collection_schema
         WHERE project_id=?1 AND database_id=?2 AND collection_id=?3 AND kind='attribute'
           AND coalesce(json_extract(definition, '$.status'), 'available') <> 'available'
           AND key IN (SELECT value FROM json_each(?4))
         LIMIT 1",
    )
    .bind_refs([project, database, collection, &names].map(D1Type::Text).iter())?
    .first::<String>(Some("key"))
    .await
}

async fn snapshot(db: &D1Database, args: [&str; 5]) -> Result<Option<Snapshot>> {
    db.prepare(
        "SELECT (coalesce(c.source_sequence, c.rowid) || ':' || c.schema_revision) AS revision, s.definition, s.validation,
                EXISTS (SELECT 1 FROM platform_schema_jobs j WHERE j.id = s.mutation_token) AS active_job,
                (SELECT json_group_array(json_object('key', a.key, 'array', coalesce(json_extract(a.definition, '$.array'), 0), 'type', coalesce(a.definition ->> '$.type', '')))
                 FROM platform_collection_schema a
                 WHERE a.project_id = ?1 AND a.database_id = ?2 AND a.collection_id = ?3 AND a.kind = 'attribute'
                   AND coalesce(json_extract(a.definition, '$.status'), 'available') = 'available') AS attributes,
                EXISTS (SELECT 1 FROM platform_collection_schema i JOIN json_each(i.definition, '$.attributes') a
                        WHERE i.project_id = ?1 AND i.database_id = ?2 AND i.collection_id = ?3
                          AND i.kind = 'index' AND ?4 = 'attribute' AND a.value = ?5) AS indexed,
                (SELECT count(*) FROM platform_collection_schema n
                 WHERE n.project_id = ?1 AND n.database_id = ?2 AND n.collection_id = ?3 AND n.kind = ?4) AS count
         FROM platform_database_catalog d
         LEFT JOIN platform_collection_catalog c ON c.project_id = d.project_id AND c.database_id = d.id AND c.id = ?3
         LEFT JOIN platform_collection_schema s ON s.project_id = c.project_id AND s.database_id = c.database_id
           AND s.collection_id = c.id AND s.kind = ?4 AND s.key = ?5
         WHERE d.project_id = ?1 AND d.id = ?2 AND d.type IN ('legacy', 'tablesdb')",
    ).bind_refs(args.map(D1Type::Text).iter())?.first::<Snapshot>(None).await
}

struct Mutation<'a> {
    db: &'a D1Database,
    route: &'a Route<'a>,
    args: [&'a str; 9],
    now: &'a str,
}

impl Mutation<'_> {
    async fn create(&self, mut definition: schema::Definition, env: &Env) -> Result<Response> {
        definition.definition.insert("status".to_owned(), Value::from("processing"));
        if let Some(validation) = &mut definition.validation {
            validation.insert("status".to_owned(), Value::from("processing"));
        }
        let payload = serde_json::to_string(&definition.definition)?;
        let validation = definition.validation.as_ref().map(serde_json::to_string).transpose()?;
        let token = identifiers::mutation_token()?;
        let args =
            [D1Type::Text(&token), D1Type::Text(&payload), validation.as_deref().map_or(D1Type::Null, D1Type::Text)];
        let insert = self.bind(format!(
            r#"INSERT INTO platform_collection_schema
                (project_id, database_id, collection_id, kind, key, position, definition, validation, mutation_token)
                SELECT ?1, ?2, ?3, ?4, ?5,
                    coalesce((SELECT max(position) FROM platform_collection_schema WHERE {ADDRESS} AND kind = ?4), -1) + 1,
                    CASE WHEN ?4 = 'index' THEN json_set(?11, '$."$id"',
                         coalesce(d.source_sequence, d.rowid) || '_' || coalesce(c.source_sequence, c.rowid) || '_' || ?5)
                         ELSE ?11 END,
                    ?12, ?10
                FROM platform_collection_catalog c JOIN platform_database_catalog d ON d.project_id = c.project_id AND d.id = c.database_id
                WHERE c.project_id = ?1 AND c.database_id = ?2 AND c.id = ?3 AND {KEY_VALID} AND EXISTS ({CURRENT})
                ON CONFLICT (project_id, database_id, collection_id, kind, key) DO NOTHING"#,
        ), args)?;
        self.submit(vec![insert], "create", token, env).await
    }

    fn available_insert(&self, mut definition: schema::Definition) -> Result<(D1PreparedStatement, String)> {
        definition.definition.insert("status".to_owned(), Value::from("available"));
        if let Some(validation) = &mut definition.validation {
            validation.insert("status".to_owned(), Value::from("available"));
        }
        let payload = serde_json::to_string(&definition.definition)?;
        let validation = definition.validation.as_ref().map(serde_json::to_string).transpose()?;
        let token = identifiers::mutation_token()?;
        let args =
            [D1Type::Text(&token), D1Type::Text(&payload), validation.as_deref().map_or(D1Type::Null, D1Type::Text)];
        let insert = self.bind(format!(
            r#"INSERT INTO platform_collection_schema
                (project_id, database_id, collection_id, kind, key, position, definition, validation, mutation_token)
                SELECT ?1, ?2, ?3, ?4, ?5,
                    coalesce((SELECT max(position) FROM platform_collection_schema WHERE {ADDRESS} AND kind = ?4), -1) + 1,
                    ?11, ?12, ?10
                FROM platform_collection_catalog c JOIN platform_database_catalog d ON d.project_id = c.project_id AND d.id = c.database_id
                WHERE c.project_id = ?1 AND c.database_id = ?2 AND c.id = ?3 AND {KEY_VALID} AND EXISTS ({CURRENT})
                ON CONFLICT (project_id, database_id, collection_id, kind, key) DO NOTHING"#,
        ), args)?;
        Ok((insert, token))
    }

    async fn create_available(&self, definition: schema::Definition) -> Result<Response> {
        let (insert, token) = self.available_insert(definition)?;
        let event = self.event("create", self.args[4], self.args[4], &token)?;
        let results = self.db.batch(vec![insert, event]).await?;
        let event = results.get(1).ok_or_else(missing_result)?.results::<Event>()?.pop();
        let Some(event) = event else {
            return self.concurrent_change().await;
        };
        Ok(http::json_response(&self.accepted_relationship(serde_json::from_str::<Value>(&event.payload)?))?
            .with_status(202))
    }

    /// The reference creates a relationship in its database worker and answers the request
    /// with the attribute it queued, still `processing`. The relationship is complete here
    /// already, so only the answer carries that status; a read returns `available`.
    fn accepted_relationship(&self, payload: Value) -> Value {
        let mut payload = self.relationship_payload(payload);
        if let Value::Object(fields) = &mut payload {
            fields.insert("status".to_owned(), Value::from("processing"));
        }
        payload
    }

    fn relationship_payload(&self, payload: Value) -> Value {
        let Value::Object(mut fields) = payload else {
            return payload;
        };
        crate::collections::Kind::Attribute.to_model(&mut fields);
        if self.route.tables
            && let Some(related) = fields.remove("relatedCollection")
        {
            fields.insert("relatedTable".to_owned(), related);
        }
        Value::Object(fields)
    }

    async fn delete(&self, env: &Env) -> Result<Response> {
        let token = identifiers::mutation_token()?;
        let mutate = self.bind(format!(
            r#"UPDATE platform_collection_schema SET mutation_token = ?10,
                 definition = json_set(definition, '$.status', 'deleting', '$."$updatedAt"', ?11),
                 detail = CASE WHEN detail IS NOT NULL THEN json_set(detail, '$.status', 'deleting', '$."$updatedAt"', ?11) END
               WHERE {ENTRY} AND {KEY_VALID} AND EXISTS ({CURRENT})"#,
        ), [D1Type::Text(&token), D1Type::Text(self.now)])?;
        self.submit(vec![mutate], "delete", token, env).await
    }

    async fn delete_relationship(&self, current: &Map<String, Value>, env: &Env) -> Result<Response> {
        let [project, database, collection, kind, key, ..] = self.args;
        let two_way = current.get("twoWay").and_then(Value::as_bool).unwrap_or(false);
        let related = current.get("relatedCollection").and_then(Value::as_str).filter(|value| valid_id(value));
        let two_way_key = current.get("twoWayKey").and_then(Value::as_str).filter(|value| valid_id(value));
        let inverse = if two_way {
            let (Some(related), Some(two_way_key)) = (related, two_way_key) else {
                return self.route.error(400, "general_argument_invalid", "Invalid relationship definition");
            };
            let Some(inverse) = snapshot(self.db, [project, database, related, kind, two_way_key]).await? else {
                return database_missing(database);
            };
            if inverse.revision.is_none() {
                return collection_missing(self.route.tables, related);
            }
            if inverse.definition.is_none() {
                return self.route.missing(two_way_key);
            }
            Some((related, two_way_key))
        } else {
            None
        };
        let token = identifiers::mutation_token()?;
        let mutate = self.bind(format!(
            r#"UPDATE platform_collection_schema SET mutation_token = ?10,
                 definition = json_set(definition, '$.status', 'deleting', '$."$updatedAt"', ?11),
                 detail = CASE WHEN detail IS NOT NULL THEN json_set(detail, '$.status', 'deleting', '$."$updatedAt"', ?11) END
               WHERE {ENTRY} AND {KEY_VALID} AND EXISTS ({CURRENT})"#,
        ), [D1Type::Text(&token), D1Type::Text(self.now)])?;
        let mut statements = vec![mutate];
        if let Some((related, two_way_key)) = inverse {
            statements.push(
                self.db
                    .prepare(
                        r#"UPDATE platform_collection_schema SET mutation_token = ?6,
                             definition = json_set(definition, '$.status', 'deleting', '$."$updatedAt"', ?7),
                             detail = CASE WHEN detail IS NOT NULL THEN json_set(detail, '$.status', 'deleting', '$."$updatedAt"', ?7) END
                           WHERE project_id = ?1 AND database_id = ?2 AND collection_id = ?3 AND kind = ?4 AND key = ?5
                             AND EXISTS (SELECT 1 FROM platform_collection_schema s
                                         WHERE s.project_id = ?1 AND s.database_id = ?2 AND s.collection_id = ?8
                                           AND s.kind = ?4 AND s.key = ?9 AND s.mutation_token = ?6)"#,
                    )
                    .bind_refs(
                        [project, database, related, kind, two_way_key, token.as_str(), self.now, collection, key]
                            .map(D1Type::Text)
                            .iter(),
                    )?,
            );
        }
        self.submit(statements, "delete", token, env).await
    }

    /// Rename a relationship attribute and/or change its delete action.
    ///
    /// The reference accepts `newKey`, `onDelete` and `description` here.
    /// utopia-php/database 10.1.4 `updateRelationship()` keeps the child side of a
    /// one-way relationship in its own metadata, so a one-way delete-action change
    /// is stored like any other (the one-way relationship has a single row here).
    /// A two-way change updates both rows.
    async fn update_relationship(&self, current: &Map<String, Value>, body: Map<String, Value>) -> Result<Response> {
        let [project, database, collection, kind, key, ..] = self.args;
        let next = match body.get("newKey") {
            None | Some(Value::Null) => key,
            Some(value) => match value.as_str().filter(|value| valid_id(value)) {
                Some(value) => value,
                // `Nullable(Key)`: the Key description followed by Nullable's " or null".
                None => {
                    return http::error(
                        400,
                        "general_argument_invalid",
                        "Invalid `newKey` param: Parameter must contain at most 36 chars. Valid chars are a-z, A-Z, \
                         0-9, period, hyphen, and underscore. Can't start with a special char or null",
                    );
                }
            },
        };
        let two_way = current.get("twoWay").and_then(Value::as_bool).unwrap_or(false);
        let current_on_delete = current.get("onDelete").and_then(Value::as_str).unwrap_or("restrict");
        let on_delete = match body.get("onDelete") {
            None | Some(Value::Null) => current_on_delete,
            Some(Value::String(value)) if matches!(value.as_str(), "cascade" | "restrict" | "setNull") => value,
            Some(_) => return http::error(400, "general_argument_invalid", "Invalid `onDelete` param"),
        };
        let description = match body.get("description") {
            None | Some(Value::Null) => current.get("description").and_then(Value::as_str).unwrap_or(""),
            Some(Value::String(value)) if value.chars().count() <= 1024 => value,
            Some(_) => return http::error(400, "general_argument_invalid", "Invalid `description` param"),
        };
        if current.get("status").and_then(Value::as_str).is_some_and(|value| value != "available") {
            return self.route.error(400, "not_available", "The requested attribute or column is not yet available.");
        }
        if next != key {
            let conflict = self
                .db
                .prepare(
                    "SELECT EXISTS(
                       SELECT 1 FROM platform_collection_schema
                       WHERE project_id = ?1 AND database_id = ?2 AND collection_id = ?3 AND kind = ?4 AND key = ?5
                     ) AS conflict",
                )
                .bind_refs([project, database, collection, kind, next].map(D1Type::Text).iter())?
                .first::<u8>(Some("conflict"))
                .await?
                .unwrap_or(0);
            if conflict != 0 {
                return self.route.duplicate(next);
            }
        }
        let related = current.get("relatedCollection").and_then(Value::as_str).filter(|value| valid_id(value));
        let two_way_key = current.get("twoWayKey").and_then(Value::as_str).filter(|value| valid_id(value));
        let inverse = if two_way {
            let (Some(related), Some(two_way_key)) = (related, two_way_key) else {
                return self.route.error(400, "general_argument_invalid", "Invalid relationship definition");
            };
            let Some(inverse) = snapshot(self.db, [project, database, related, kind, two_way_key]).await? else {
                return database_missing(database);
            };
            if inverse.revision.is_none() {
                return collection_missing(self.route.tables, related);
            }
            let Some(definition) = inverse.definition else {
                return self.route.missing(two_way_key);
            };
            let definition: Map<String, Value> = serde_json::from_str(&definition)?;
            if definition.get("type").and_then(Value::as_str) != Some("relationship")
                || definition.get("twoWayKey").and_then(Value::as_str) != Some(key)
                || definition.get("relatedCollection").and_then(Value::as_str) != Some(collection)
            {
                return self.route.error(400, "general_argument_invalid", "Invalid relationship definition");
            }
            Some((related, two_way_key, definition))
        } else {
            None
        };
        let token = identifiers::mutation_token()?;
        let mut extras = vec![
            D1Type::Text(next),
            D1Type::Text(self.now),
            D1Type::Text(&token),
            D1Type::Text(on_delete),
            D1Type::Text(description),
        ];
        let mut guard = String::new();
        if let Some((related, two_way_key, _)) = &inverse {
            let related_parameter = 9 + extras.len() + 1;
            extras.push(D1Type::Text(related));
            let key_parameter = 9 + extras.len() + 1;
            extras.push(D1Type::Text(two_way_key));
            guard = format!(
                " AND EXISTS (SELECT 1 FROM platform_collection_schema i
                     WHERE i.project_id = ?1 AND i.database_id = ?2 AND i.collection_id = ?{related_parameter}
                       AND i.kind = ?4 AND i.key = ?{key_parameter}
                       AND json_extract(i.definition, '$.type') = 'relationship'
                       AND coalesce(json_extract(i.definition, '$.status'), 'available') = 'available'
                       AND json_extract(i.definition, '$.twoWayKey') = ?5
                       AND json_extract(i.definition, '$.relatedCollection') = ?3)"
            );
        }
        let mutate = self.bind_extra(
            format!(
                r#"UPDATE platform_collection_schema
                   SET key = ?10,
                       definition = json_set(definition, '$.key', ?10, '$.onDelete', ?13, '$.description', ?14,
                         '$."$updatedAt"', ?11),
                       detail = CASE WHEN detail IS NOT NULL THEN
                         json_set(detail, '$.key', ?10, '$.onDelete', ?13, '$.description', ?14, '$."$updatedAt"', ?11) END,
                       validation = CASE WHEN validation IS NOT NULL THEN
                         json_set(validation, '$.key', ?10, '$.onDelete', ?13, '$.description', ?14, '$."$updatedAt"', ?11) END,
                       mutation_token = ?12
                   WHERE {ENTRY} AND {KEY_VALID} AND EXISTS ({CURRENT})
                     AND coalesce(json_extract(definition, '$.status'), 'available') = 'available'
                     AND NOT EXISTS (SELECT 1 FROM platform_collection_schema t
                                     WHERE t.project_id = ?1 AND t.database_id = ?2 AND t.collection_id = ?3
                                       AND t.kind = ?4 AND t.key = ?10 AND t.key <> ?5){guard}"#,
            ),
            extras,
        )?;
        let mut statements = vec![mutate];
        if let Some((related, two_way_key, _)) = &inverse {
            statements.push(
                self.db
                    .prepare(
                        r#"UPDATE platform_collection_schema
                           SET definition = json_set(definition, '$.twoWayKey', ?8, '$.onDelete', ?9, '$."$updatedAt"', ?10),
                               detail = CASE WHEN detail IS NOT NULL THEN
                                 json_set(detail, '$.twoWayKey', ?8, '$.onDelete', ?9, '$."$updatedAt"', ?10) END,
                               validation = CASE WHEN validation IS NOT NULL THEN
                                 json_set(validation, '$.twoWayKey', ?8, '$.onDelete', ?9, '$."$updatedAt"', ?10) END,
                               mutation_token = ?11
                           WHERE project_id = ?1 AND database_id = ?2 AND collection_id = ?3 AND kind = ?4 AND key = ?5
                             AND coalesce(json_extract(definition, '$.status'), 'available') = 'available'
                             AND EXISTS (SELECT 1 FROM platform_collection_schema s
                                         WHERE s.project_id = ?1 AND s.database_id = ?2 AND s.collection_id = ?6
                                           AND s.kind = ?4 AND s.key = ?7 AND s.mutation_token = ?11)"#,
                    )
                    .bind_refs(
                        [
                            project,
                            database,
                            related,
                            kind,
                            two_way_key,
                            collection,
                            next,
                            next,
                            on_delete,
                            self.now,
                            token.as_str(),
                        ]
                        .map(D1Type::Text)
                        .iter(),
                    )?,
            );
        }
        if next != key {
            let old_path = json_path(key);
            let new_path = json_path(next);
            // Only the requested key is renamed. The related collection stores
            // the inverse key (`twoWayKey`), which keeps its name; for a
            // self-relation the owning and related collections are the same.
            statements.push(
                self.db
                    .prepare(format!(
                        "UPDATE platform_data_records
                         SET response = json_remove(json_set(response, ?8, json(response -> ?7)), ?7)
                         WHERE {ADDRESS} AND json_type(response, ?7) IS NOT NULL
                           AND EXISTS (SELECT 1 FROM platform_collection_schema
                                       WHERE {ENTRY} AND mutation_token = ?6)"
                    ))
                    .bind_refs(
                        [self.args[0], self.args[1], self.args[2], self.args[3], next, &token, &old_path, &new_path]
                            .map(D1Type::Text)
                            .iter(),
                    )?,
            );
            if current.get("relationType").and_then(Value::as_str) == Some("manyToMany") {
                let (column, owner) = if current.get("side").and_then(Value::as_str) == Some("child") {
                    ("child_key", "child_collection_id")
                } else {
                    ("parent_key", "parent_collection_id")
                };
                statements.push(
                    self.db
                        .prepare(format!(
                            "UPDATE platform_record_relations SET {column} = ?5
                             WHERE project_id = ?1 AND database_id = ?2 AND {owner} = ?3 AND {column} = ?4
                               AND EXISTS (SELECT 1 FROM platform_collection_schema s
                                           WHERE s.project_id = ?1 AND s.database_id = ?2 AND s.collection_id = ?3
                                             AND s.kind = ?6 AND s.key = ?7 AND s.mutation_token = ?8)"
                        ))
                        .bind_refs(
                            [project, database, collection, key, next, kind, next, token.as_str()]
                                .map(D1Type::Text)
                                .iter(),
                        )?,
                );
            }
            statements.push(
                self.db
                    .prepare(
                        r#"UPDATE platform_collection_schema
                           SET definition = CASE
                                 WHEN json_type(definition, '$.attributes') = 'array'
                                   AND EXISTS (SELECT 1 FROM json_each(definition, '$.attributes') e WHERE e.value = ?5)
                                   THEN json_set(definition, '$.attributes',
                                     (SELECT json_group_array(CASE WHEN e.value = ?5 THEN ?6 ELSE e.value END)
                                      FROM json_each(definition, '$.attributes') e),
                                     '$."$updatedAt"', ?7)
                                 WHEN json_type(definition, '$.columns') = 'array'
                                   AND EXISTS (SELECT 1 FROM json_each(definition, '$.columns') e WHERE e.value = ?5)
                                   THEN json_set(definition, '$.columns',
                                     (SELECT json_group_array(CASE WHEN e.value = ?5 THEN ?6 ELSE e.value END)
                                      FROM json_each(definition, '$.columns') e),
                                     '$."$updatedAt"', ?7)
                                 ELSE definition END,
                               detail = CASE
                                 WHEN detail IS NOT NULL AND json_type(detail, '$.attributes') = 'array'
                                   AND EXISTS (SELECT 1 FROM json_each(detail, '$.attributes') e WHERE e.value = ?5)
                                   THEN json_set(detail, '$.attributes',
                                     (SELECT json_group_array(CASE WHEN e.value = ?5 THEN ?6 ELSE e.value END)
                                      FROM json_each(detail, '$.attributes') e),
                                     '$."$updatedAt"', ?7)
                                 WHEN detail IS NOT NULL AND json_type(detail, '$.columns') = 'array'
                                   AND EXISTS (SELECT 1 FROM json_each(detail, '$.columns') e WHERE e.value = ?5)
                                   THEN json_set(detail, '$.columns',
                                     (SELECT json_group_array(CASE WHEN e.value = ?5 THEN ?6 ELSE e.value END)
                                      FROM json_each(detail, '$.columns') e),
                                     '$."$updatedAt"', ?7)
                                 ELSE detail END
                           WHERE project_id = ?1 AND database_id = ?2 AND collection_id = ?3 AND kind = 'index'
                             AND (EXISTS (SELECT 1 FROM json_each(definition, '$.attributes') e WHERE e.value = ?5)
                                  OR EXISTS (SELECT 1 FROM json_each(definition, '$.columns') e WHERE e.value = ?5))
                             AND EXISTS (SELECT 1 FROM platform_collection_schema s
                                         WHERE s.project_id = ?1 AND s.database_id = ?2 AND s.collection_id = ?3
                                           AND s.kind = ?4 AND s.key = ?6 AND s.mutation_token = ?8)"#,
                    )
                    .bind_refs(
                        [project, database, collection, kind, key, next, self.now, token.as_str()]
                            .map(D1Type::Text)
                            .iter(),
                    )?,
            );
        }
        statements.push(self.event("update", next, next, &token)?);
        let results = self.db.batch(statements).await?;
        if let Some(event) = results.last().ok_or_else(missing_result)?.results::<Event>()?.pop() {
            return http::json_response(&self.relationship_payload(serde_json::from_str::<Value>(&event.payload)?));
        }
        if next != key
            && snapshot(self.db, [project, database, collection, kind, next])
                .await?
                .is_some_and(|model| model.definition.is_some())
        {
            return self.route.duplicate(next);
        }
        self.concurrent_change().await
    }

    async fn submit(
        &self,
        mutations: Vec<D1PreparedStatement>,
        action: &str,
        token: String,
        env: &Env,
    ) -> Result<Response> {
        let id = D1Type::Text(&token);
        let job = self.bind_after_address(
            format!("INSERT INTO platform_schema_jobs (id, project_id, database_id, collection_id, kind, key, action, tables, queued_at)
                     SELECT ?6, ?1, ?2, ?3, ?4, ?5, ?7, ?8, ?9 FROM platform_collection_schema
                     WHERE {ENTRY} AND mutation_token = ?6"),
            [id, D1Type::Text(action), D1Type::Integer(i32::from(self.route.tables)), D1Type::Text(self.now)],
        )?;
        let event = self.event(action, self.args[4], self.args[4], &token)?;
        let mut statements = mutations;
        statements.push(job);
        statements.push(event);
        let results = self.db.batch(statements).await?;
        let event = results.last().ok_or_else(missing_result)?.results::<Event>()?.pop();
        let Some(event) = event else {
            return self.concurrent_change().await;
        };
        events::announce_schema(env, token, action == "create").await;
        if action == "delete" {
            Ok(Response::empty()?.with_status(204))
        } else {
            Ok(http::json_response(&serde_json::from_str::<Value>(&event.payload)?)?.with_status(202))
        }
    }

    async fn update(&self, body: Map<String, Value>, mut previous: Map<String, Value>) -> Result<Response> {
        let key = self.args[4];
        let Some(kind) = self.route.attribute_type else {
            return Err(missing_result());
        };
        let expected = previous
            .get("format")
            .and_then(Value::as_str)
            .filter(|value| matches!(*value, "email" | "enum" | "ip" | "url"))
            .or_else(|| previous.get("type").and_then(Value::as_str));
        if expected != Some(kind)
            && !(kind == "double" && expected == Some("float"))
            && !(kind == "bigint" && expected == Some("biginteger"))
        {
            return self.route.error(
                400,
                "type_invalid",
                &format!("The requested attribute or column '{key}' has a different type."),
            );
        }
        let next = match body.get("newKey") {
            None | Some(Value::Null) => key,
            Some(value) => match value.as_str().filter(|key| valid_id(key)) {
                Some(key) => key,
                None => return invalid_id("newKey"),
            },
        };
        if !body.get("required").is_some_and(Value::is_boolean) {
            return http::error(400, "general_argument_invalid", "Invalid `required` param: Expected a boolean");
        }
        if kind == "enum" && !body.get("elements").is_some_and(Value::is_array) {
            return http::error(400, "general_argument_invalid", "Invalid `elements` param: Expected an array");
        }
        let old_size = previous.get("size").and_then(Value::as_u64);
        let created = previous.get("$createdAt").and_then(Value::as_str).unwrap_or(self.now).to_owned();
        previous.remove("format");
        previous.insert("type".to_owned(), Value::from(kind));
        previous.insert("key".to_owned(), Value::from(next));
        previous.insert("required".to_owned(), body["required"].clone());
        previous.insert("default".to_owned(), body.get("default").cloned().unwrap_or(Value::Null));
        for field in ["description", "size", "min", "max", "elements"] {
            if let Some(value) = body.get(field).filter(|value| !value.is_null()) {
                previous.insert(field.to_owned(), value.clone());
            }
        }
        let mut definition = match schema::attribute(&previous, 0, self.now) {
            Ok(definition) => definition,
            Err(error) => return error.response(),
        };
        definition.definition.insert("$createdAt".to_owned(), Value::from(created));
        let new_size = definition.definition.get("size").and_then(Value::as_u64);
        let resize = new_size.filter(|size| old_size.is_some_and(|old| *size < old));
        self.replace(definition, next, resize).await
    }

    async fn replace(&self, definition: schema::Definition, next: &str, resize: Option<u64>) -> Result<Response> {
        let token = identifiers::mutation_token()?;
        let public = serde_json::to_string(&definition.definition)?;
        let validation = serde_json::to_string(&definition.validation)?;
        let old_path = json_path(self.args[4]);
        let limit = resize.map_or_else(|| "0".to_owned(), |size| size.to_string());
        let mutate = self.bind(format!(
            "UPDATE platform_collection_schema AS s
             SET key = ?10, definition = ?11, validation = ?12, detail = NULL, mutation_token = ?13
             WHERE {ENTRY} AND {KEY_VALID} AND EXISTS ({CURRENT})
               AND NOT EXISTS (SELECT 1 FROM platform_collection_schema WHERE {ADDRESS} AND kind = ?4 AND key = ?10 AND key <> ?5)
               AND (CAST(?14 AS INTEGER) = 0 OR NOT EXISTS (
                   SELECT 1 FROM platform_data_records r JOIN json_each(r.response, ?15) value
                   WHERE r.project_id = ?1 AND r.database_id = ?2 AND r.collection_id = ?3
                     AND value.type = 'text' AND length(value.value) > CAST(?14 AS INTEGER)))",
        ), [D1Type::Text(next), D1Type::Text(&public), D1Type::Text(&validation), D1Type::Text(&token),
             D1Type::Text(&limit), D1Type::Text(&old_path)])?;
        let mut statements = vec![mutate];
        if next != self.args[4] {
            let new_path = json_path(next);
            statements.push(
                self.db
                    .prepare(format!(
                        "UPDATE platform_data_records
                         SET response = json_remove(json_set(response, ?8, json(response -> ?7)), ?7)
                         WHERE {ADDRESS} AND json_type(response, ?7) IS NOT NULL
                           AND EXISTS (SELECT 1 FROM platform_collection_schema
                                       WHERE {ENTRY} AND mutation_token = ?6)"
                    ))
                    .bind_refs(
                        [self.args[0], self.args[1], self.args[2], self.args[3], next, &token, &old_path, &new_path]
                            .map(D1Type::Text)
                            .iter(),
                    )?,
            );
            // Index definitions keep pointing at the renamed attribute. The
            // reference rewrites the attribute list of every index of the
            // collection positionally; lengths and orders stay in place.
            statements.push(
                self.db
                    .prepare(
                        r#"UPDATE platform_collection_schema
                           SET definition = CASE
                                 WHEN json_type(definition, '$.attributes') = 'array'
                                   AND EXISTS (SELECT 1 FROM json_each(definition, '$.attributes') e WHERE e.value = ?5)
                                   THEN json_set(definition, '$.attributes',
                                     (SELECT json_group_array(CASE WHEN e.value = ?5 THEN ?6 ELSE e.value END)
                                      FROM json_each(definition, '$.attributes') e),
                                     '$."$updatedAt"', ?7)
                                 WHEN json_type(definition, '$.columns') = 'array'
                                   AND EXISTS (SELECT 1 FROM json_each(definition, '$.columns') e WHERE e.value = ?5)
                                   THEN json_set(definition, '$.columns',
                                     (SELECT json_group_array(CASE WHEN e.value = ?5 THEN ?6 ELSE e.value END)
                                      FROM json_each(definition, '$.columns') e),
                                     '$."$updatedAt"', ?7)
                                 ELSE definition END,
                               detail = CASE
                                 WHEN detail IS NOT NULL AND json_type(detail, '$.attributes') = 'array'
                                   AND EXISTS (SELECT 1 FROM json_each(detail, '$.attributes') e WHERE e.value = ?5)
                                   THEN json_set(detail, '$.attributes',
                                     (SELECT json_group_array(CASE WHEN e.value = ?5 THEN ?6 ELSE e.value END)
                                      FROM json_each(detail, '$.attributes') e),
                                     '$."$updatedAt"', ?7)
                                 WHEN detail IS NOT NULL AND json_type(detail, '$.columns') = 'array'
                                   AND EXISTS (SELECT 1 FROM json_each(detail, '$.columns') e WHERE e.value = ?5)
                                   THEN json_set(detail, '$.columns',
                                     (SELECT json_group_array(CASE WHEN e.value = ?5 THEN ?6 ELSE e.value END)
                                      FROM json_each(detail, '$.columns') e),
                                     '$."$updatedAt"', ?7)
                                 ELSE detail END
                           WHERE project_id = ?1 AND database_id = ?2 AND collection_id = ?3 AND kind = 'index'
                             AND (EXISTS (SELECT 1 FROM json_each(definition, '$.attributes') e WHERE e.value = ?5)
                                  OR EXISTS (SELECT 1 FROM json_each(definition, '$.columns') e WHERE e.value = ?5))
                             AND EXISTS (SELECT 1 FROM platform_collection_schema s
                                         WHERE s.project_id = ?1 AND s.database_id = ?2 AND s.collection_id = ?3
                                           AND s.kind = ?4 AND s.key = ?6 AND s.mutation_token = ?8)"#,
                    )
                    .bind_refs(
                        [self.args[0], self.args[1], self.args[2], self.args[3], self.args[4], next, self.now, &token]
                            .map(D1Type::Text)
                            .iter(),
                    )?,
            );
        }
        statements.push(self.event("update", next, next, &token)?);
        let results = self.db.batch(statements).await?;
        if let Some(event) = results.last().ok_or_else(missing_result)?.results::<Event>()?.pop() {
            return http::json_response(&serde_json::from_str::<Value>(&event.payload)?);
        }
        let [project, database, collection, kind, _, ..] = self.args;
        if next != self.args[4]
            && snapshot(self.db, [project, database, collection, kind, next])
                .await?
                .is_some_and(|model| model.definition.is_some())
        {
            return self.route.duplicate(next);
        }
        if let Some(limit) = resize {
            let limit = limit.to_string();
            let too_long = self
                .db
                .prepare(
                    "SELECT EXISTS (
                    SELECT 1 FROM platform_data_records r JOIN json_each(r.response, ?4) value
                    WHERE r.project_id = ?1 AND r.database_id = ?2 AND r.collection_id = ?3
                      AND value.type = 'text' AND length(value.value) > CAST(?5 AS INTEGER)
                 ) AS too_long",
                )
                .bind_refs([project, database, collection, &old_path, &limit].map(D1Type::Text).iter())?
                .first::<u8>(Some("too_long"))
                .await?;
            if too_long == Some(1) {
                return self.route.error(
                    400,
                    "invalid_resize",
                    "Existing data is too large for new size, truncate your existing data then try again.",
                );
            }
        }
        self.concurrent_change().await
    }

    fn event(&self, operation: &str, key: &str, bound: &str, token: &str) -> Result<D1PreparedStatement> {
        let (parents, group, entity, _) = self.route.model();
        let [_, database, collection, _, _, ..] = self.args;
        let event = format!("databases.{database}.{parents}.{collection}.{group}.{key}.{operation}");
        let parent = if self.route.tables { "table" } else { "collection" };
        let resource = format!("database/{database}/{parent}/{collection}/{entity}/{key}");
        let audit = format!("{entity}.{operation}");
        let payload = if self.route.tables && self.route.kind == Kind::Index {
            "json_set(json_remove(definition, '$.attributes'), '$.columns', json(definition -> '$.attributes'))"
        } else {
            "definition"
        };
        self.db
            .prepare(format!(
            "INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
             SELECT ?1, '', ?7, ?8, ?9, {payload}, ?10 FROM platform_collection_schema
             WHERE project_id = ?1 AND database_id = ?2 AND collection_id = ?3 AND kind = ?4 AND key = ?11
               AND mutation_token = ?6 RETURNING payload",
        ))
            .bind_refs(
                [
                    self.args[0],
                    self.args[1],
                    self.args[2],
                    self.args[3],
                    bound,
                    token,
                    &event,
                    &audit,
                    &resource,
                    self.now,
                    bound,
                ]
                .map(D1Type::Text)
                .iter(),
            )
    }

    async fn concurrent_change(&self) -> Result<Response> {
        const GRANTED: project::GrantedAt = project::GrantedAt { proof: "?2", scopes: "?3", now: "?4" };
        let authorized = self
            .db
            .prepare(format!("SELECT {GRANTED} AS authorized"))
            .bind_refs([self.args[0], self.args[5], self.args[6], self.args[7]].map(D1Type::Text).iter())?
            .first::<u8>(Some("authorized"))
            .await?;
        if authorized != Some(1) {
            return Denial::Unauthorized.response();
        }
        http::error(409, "general_conflict", "The schema changed while this request was running. Please try again.")
    }

    fn bind<const N: usize>(&self, sql: String, extra: [D1Type<'_>; N]) -> Result<D1PreparedStatement> {
        self.bind_extra(sql, extra.into_iter().collect())
    }

    fn bind_extra(&self, sql: String, extra: Vec<D1Type<'_>>) -> Result<D1PreparedStatement> {
        let args = self.args.map(D1Type::Text).into_iter().chain(extra).collect::<Vec<_>>();
        self.db.prepare(sql).bind_refs(args.iter())
    }

    fn bind_after_address<const N: usize>(&self, sql: String, extra: [D1Type<'_>; N]) -> Result<D1PreparedStatement> {
        let args = self.args[..5].iter().copied().map(D1Type::Text).chain(extra).collect::<Vec<_>>();
        self.db.prepare(sql).bind_refs(args.iter())
    }
}

fn attribute_type(segment: &str) -> Option<&'static str> {
    Some(match segment {
        "string" => "string",
        "varchar" => "varchar",
        "text" => "text",
        "mediumtext" => "mediumtext",
        "longtext" => "longtext",
        "integer" => "integer",
        "bigint" => "bigint",
        "float" => "double",
        "boolean" => "boolean",
        "datetime" => "datetime",
        "email" => "email",
        "enum" => "enum",
        "ip" => "ip",
        "url" => "url",
        "point" => "point",
        "line" => "linestring",
        "polygon" => "polygon",
        "relationship" => "relationship",
        _ => return None,
    })
}

fn json_path(key: &str) -> String {
    format!("$.{}", json!(key))
}

fn missing_result() -> worker::Error {
    worker::Error::RustError("missing schema mutation result".to_owned())
}
