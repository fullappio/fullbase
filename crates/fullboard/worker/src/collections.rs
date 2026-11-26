use percent_encoding::percent_decode_str;
use serde::Deserialize;
use serde_json::{Map, Value};
use worker::{
    Env, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{
    access::Scope,
    catalog_page::{self, Page},
    database_queries::Catalog,
    databases::{Family, Grant, valid_id, valid_key},
    http, project,
};

pub struct Route<'a> {
    database: &'a str,
    collection: Option<&'a str>,
    family: Family,
    child: Option<(Kind, Option<&'a str>)>,
}

#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Attribute,
    Index,
}

impl Kind {
    fn stored_name(self) -> &'static str {
        match self {
            Self::Attribute => "attribute",
            Self::Index => "index",
        }
    }

    fn not_found(self, tables: bool) -> (&'static str, &'static str) {
        match (self, tables) {
            (Self::Attribute, false) => ("attribute_not_found", "Attribute"),
            (Self::Attribute, true) => ("column_not_found", "Column"),
            (Self::Index, false) => ("index_not_found", "Index"),
            (Self::Index, true) => ("column_index_not_found", "Index"),
        }
    }

    /// Reference `AttributeRelationship`/`ColumnRelationship` declare no `default`
    /// rule, so `Response::output()` leaves it out of a relationship entry.
    pub(crate) fn to_model(self, entry: &mut Map<String, Value>) {
        if matches!(self, Self::Attribute) && entry.get("type").and_then(Value::as_str) == Some("relationship") {
            entry.remove("default");
        }
    }

    fn to_table_model(self, entry: &mut Map<String, Value>) {
        let (old, new) = match self {
            Self::Attribute => ("relatedCollection", "relatedTable"),
            Self::Index => ("attributes", "columns"),
        };
        rename(entry, old, new);
    }
}

impl<'a> Route<'a> {
    fn tables(&self) -> bool {
        self.family == Family::Tables
    }

    pub fn lookup(path: &'a str) -> Option<Self> {
        let mut segments = path.strip_prefix("/v1/")?.split('/');
        let family = Family::from_namespace(segments.next()?)?;
        let field_segment = match family {
            Family::Legacy => Some("attributes"),
            Family::Tables => Some("columns"),
            Family::Documents | Family::Vectors => None,
        };
        let database = nonempty(segments.next()?)?;
        if segments.next()? != family.collection_segment() {
            return None;
        }
        let collection = match segments.next() {
            Some(value) => Some(nonempty(value)?),
            None => None,
        };
        let child = match segments.next() {
            None => None,
            Some(segment) => {
                let kind = match segment {
                    value if Some(value) == field_segment => Kind::Attribute,
                    "indexes" => Kind::Index,
                    _ => return None,
                };
                let key = match segments.next() {
                    Some(value) => Some(nonempty(value)?),
                    None => None,
                };
                Some((kind, key))
            }
        };
        if segments.next().is_some() {
            return None;
        }
        Some(Self { database, collection, family, child })
    }

    fn scope(&self) -> Scope {
        match (self.family, self.child) {
            (Family::Tables, Some((Kind::Attribute, _))) => Scope::ColumnsRead,
            (Family::Tables, Some((Kind::Index, _))) => Scope::IndexesRead,
            (Family::Documents, Some((Kind::Index, _))) => Scope::DocumentsDbIndexesRead,
            (Family::Vectors, Some((Kind::Index, _))) => Scope::VectorsDbIndexesRead,
            (family, _) => family.collection_scope(false),
        }
    }

    fn database_filter(&self) -> String {
        format!("d.project_id=?1 AND d.id=?4 AND d.type IN {} AND {}", self.family.allowed_types(), project::GRANTED)
    }

    pub async fn respond(self, request: &Request, env: &Env) -> Result<Response> {
        let db = env.d1("PLATFORM")?;
        let grant = match Grant::authenticate(request, env, &db, self.scope()).await? {
            Ok(grant) => grant,
            Err(denial) => return denial.response(),
        };
        let Some(database) = decode_id(self.database) else {
            return invalid_id("databaseId");
        };
        let [project, proof, scopes] = grant.args();
        let database_args = [project, proof, scopes, &database];
        let Some(raw_collection) = self.collection else {
            return self.list(request, &db, database_args).await;
        };
        let Some(collection) = decode_id(raw_collection) else {
            return invalid_id(if self.tables() { "tableId" } else { "collectionId" });
        };
        let parent_args = [project, proof, scopes, &database, &collection];
        let filter = self.database_filter();
        if let Some((kind, key)) = self.child {
            let Some(encoded_key) = key else {
                return self.list_schema(request, &db, parent_args, kind).await;
            };
            let Some(key) = decode_key(encoded_key) else {
                return invalid_id("key");
            };
            let row = db
                .prepare(format!(
                    "SELECT c.id AS collection_id, coalesce(s.detail, s.definition) AS entry
                     FROM platform_database_catalog AS d
                     LEFT JOIN platform_collection_catalog AS c
                       ON c.project_id = d.project_id AND c.database_id = d.id AND c.id = ?5
                     LEFT JOIN platform_collection_schema AS s
                       ON s.project_id = c.project_id AND s.database_id = c.database_id
                      AND s.collection_id = c.id AND s.kind = ?6 AND s.key = ?7
                     WHERE {filter}",
                ))
                .bind_refs(
                    parent_args
                        .map(D1Type::Text)
                        .iter()
                        .chain([&D1Type::Text(kind.stored_name()), &D1Type::Text(&key)]),
                )?
                .first::<SchemaRow>(None)
                .await?;
            let Some(row) = row else { return database_missing(&database) };
            if row.collection_id.is_none() {
                return self.collection_missing(&collection);
            }
            let Some(value) = row.entry else {
                let (code, name) = kind.not_found(self.tables());
                return http::error(404, code, &format!("{name} with the requested key '{key}' could not be found."));
            };
            let mut entry: Map<String, Value> = serde_json::from_str(&value)?;
            kind.to_model(&mut entry);
            if self.tables() {
                kind.to_table_model(&mut entry);
            }
            return http::json_response(&entry);
        }

        let parent = db
            .prepare(format!(
                "SELECT {COLLECTION_RESPONSE} AS response
                 FROM platform_database_catalog AS d
                 LEFT JOIN platform_collection_catalog AS c
                   ON c.project_id = d.project_id AND c.database_id = d.id AND c.id = ?5
                 WHERE {filter}",
            ))
            .bind_refs(parent_args.map(D1Type::Text).iter())?
            .first::<CollectionRow>(None)
            .await?;
        let Some(parent) = parent else { return database_missing(&database) };
        let Some(value) = parent.response else { return self.collection_missing(&collection) };
        let mut base: Map<String, Value> = serde_json::from_str(&value)?;
        to_model(&mut base);
        if self.tables() {
            to_table_model(&mut base);
        }
        http::json_response(&base)
    }

    async fn list(&self, request: &Request, db: &D1Database, args: [&str; 4]) -> Result<Response> {
        let filter = self.database_filter();
        let exists = db
            .prepare(format!("SELECT 1 AS present FROM platform_database_catalog d WHERE {filter}"))
            .bind_refs(args.map(D1Type::Text).iter())?
            .first::<u8>(Some("present"))
            .await?
            .is_some();
        if !exists {
            return database_missing(args[3]);
        }
        let source = format!(
            "SELECT c.id AS cursor_key, {COLLECTION_RESPONSE} AS response,
                    coalesce(c.source_sequence, c.rowid) AS sequence, 1 AS eligible
             FROM platform_collection_catalog AS c
             JOIN platform_database_catalog AS d ON (d.project_id,d.id)=(c.project_id,c.database_id)
             WHERE {filter}"
        );
        let (catalog, entity, group) = if self.tables() {
            (Catalog::Tables, "Table", "tables")
        } else {
            (Catalog::Collections, "Collection", "collections")
        };
        match catalog_page::read(request, db, catalog, &source, &args, entity).await? {
            Page::Rows { total, mut documents } => {
                for item in &mut documents {
                    to_model(item);
                    if self.tables() {
                        to_table_model(item);
                    }
                }
                http::json_response(&serde_json::json!({ "total": total, group: documents }))
            }
            Page::Rejected(response) => Ok(response),
        }
    }

    async fn list_schema(&self, request: &Request, db: &D1Database, args: [&str; 5], kind: Kind) -> Result<Response> {
        let filter = self.database_filter();
        let parent = db
            .prepare(format!(
                "SELECT c.id AS collection_id FROM platform_database_catalog AS d
                 LEFT JOIN platform_collection_catalog AS c
                   ON c.project_id = d.project_id AND c.database_id = d.id AND c.id = ?5
                 WHERE {filter}",
            ))
            .bind_refs(args.map(D1Type::Text).iter())?
            .first::<SchemaParent>(None)
            .await?;
        let Some(parent) = parent else { return database_missing(args[3]) };
        if parent.collection_id.is_none() {
            return self.collection_missing(args[4]);
        }

        let source = format!(
            "SELECT s.key AS cursor_key, s.definition AS response, s.position AS sequence, 1 AS eligible
             FROM platform_collection_schema AS s
             JOIN platform_database_catalog AS d ON (d.project_id,d.id)=(s.project_id,s.database_id)
             WHERE {filter} AND s.collection_id=?5 AND s.kind=?6"
        );
        let (catalog, entity, group) = match (kind, self.tables()) {
            (Kind::Attribute, false) => (Catalog::Attributes, "Attribute", "attributes"),
            (Kind::Attribute, true) => (Catalog::Attributes, "Column", "columns"),
            (Kind::Index, _) => (Catalog::Indexes, "Index", "indexes"),
        };
        let [project, proof, scopes, database, collection] = args;
        let fixed = [project, proof, scopes, database, collection, kind.stored_name()];
        match catalog_page::read(request, db, catalog, &source, &fixed, entity).await? {
            Page::Rows { total, mut documents } => {
                for item in &mut documents {
                    kind.to_model(item);
                    if self.tables() {
                        kind.to_table_model(item);
                    }
                }
                http::json_response(&serde_json::json!({ "total": total, group: documents }))
            }
            Page::Rejected(response) => Ok(response),
        }
    }

    fn collection_missing(&self, id: &str) -> Result<Response> {
        collection_missing(self.tables(), id)
    }
}

#[derive(Deserialize)]
struct SchemaRow {
    collection_id: Option<String>,
    entry: Option<String>,
}

#[derive(Deserialize)]
struct CollectionRow {
    response: Option<String>,
}

#[derive(Deserialize)]
struct SchemaParent {
    collection_id: Option<String>,
}

/// A collection or table as the reference Get, List, Create and Update controllers answer it.
///
/// `bytesMax` and `bytesUsed` come from the reference `Collections\Action::addRowBytesInfo()`,
/// which asks the project database adapter (PostgreSQL in the reference instance, for every
/// database type) for `limits()->documentSize` and `getAttributeWidth($collection)`. Both are
/// pure functions of the stored attributes: utopia-php/database 10.1.4 `SQL::getAttributeWidth()`
/// starts from 1067 bytes of internal columns and adds each attribute's column width, with
/// `Postgres::getMaxPointSize()` (32) for points. An attribute's `size` is the stored one, or
/// the size the reference attribute endpoint stores for a format or an integer range.
pub(crate) const COLLECTION_RESPONSE: &str = "json_set(c.response,
    '$.attributes', json((SELECT json_group_array(json(definition)) FROM (
        SELECT definition FROM platform_collection_schema
        WHERE project_id = c.project_id AND database_id = c.database_id
          AND collection_id = c.id AND kind = 'attribute' ORDER BY position, key
    ))),
    '$.indexes', json((SELECT json_group_array(json(definition)) FROM (
        SELECT definition FROM platform_collection_schema
        WHERE project_id = c.project_id AND database_id = c.database_id
          AND collection_id = c.id AND kind = 'index' ORDER BY position, key
    ))),
    '$.bytesMax', 65535,
    '$.bytesUsed', 1067 + coalesce((SELECT sum(CASE
        WHEN w.list AND w.type NOT IN ('point', 'linestring', 'polygon', 'vector', 'object', 'relationship') THEN 20
        WHEN w.type IN ('id', 'bigint', 'biginteger', 'float', 'double') THEN 8
        WHEN w.type = 'string' AND w.size > 16381 THEN 20
        WHEN w.type IN ('string', 'varchar') THEN w.size * 4 + CASE WHEN w.size > 255 THEN 2 ELSE 1 END
        WHEN w.type IN ('text', 'mediumtext', 'longtext', 'object', 'linestring', 'polygon') THEN 20
        WHEN w.type = 'integer' THEN CASE WHEN w.size >= 8 THEN 8 ELSE 4 END
        WHEN w.type = 'boolean' THEN 1
        WHEN w.type = 'relationship' THEN 1021
        WHEN w.type = 'datetime' THEN 7
        WHEN w.type = 'point' THEN 32
        WHEN w.type = 'vector' THEN w.size * 4
        ELSE 0 END) FROM (
        SELECT definition ->> '$.type' AS type, coalesce(definition ->> '$.array', 0) AS list,
               coalesce(nullif(definition ->> '$.size', 0), nullif(validation ->> '$.size', 0),
                 CASE definition ->> '$.type'
                   WHEN 'string' THEN CASE definition ->> '$.format'
                     WHEN 'email' THEN 254 WHEN 'enum' THEN 255 WHEN 'ip' THEN 39 WHEN 'url' THEN 2000 END
                   WHEN 'integer' THEN CASE
                     WHEN coalesce(definition ->> '$.min', 0) >= -2147483648
                      AND coalesce(definition ->> '$.max', 0) <= 2147483647 THEN 4 ELSE 8 END
                 END, 0) AS size
        FROM platform_collection_schema
        WHERE project_id = c.project_id AND database_id = c.database_id
          AND collection_id = c.id AND kind = 'attribute'
    ) AS w), 0)
)";

fn to_model(collection: &mut Map<String, Value>) {
    if let Some(items) = collection.get_mut("attributes").and_then(Value::as_array_mut) {
        for entry in items.iter_mut().filter_map(Value::as_object_mut) {
            Kind::Attribute.to_model(entry);
        }
    }
}

fn to_table_model(collection: &mut Map<String, Value>) {
    rename(collection, "documentSecurity", "rowSecurity");
    rename(collection, "attributes", "columns");
    for (name, kind) in [("columns", Kind::Attribute), ("indexes", Kind::Index)] {
        if let Some(items) = collection.get_mut(name).and_then(Value::as_array_mut) {
            for entry in items.iter_mut().filter_map(Value::as_object_mut) {
                kind.to_table_model(entry);
            }
        }
    }
}

pub(crate) fn collection_missing(tables: bool, id: &str) -> Result<Response> {
    let (code, name) = if tables { ("table_not_found", "Table") } else { ("collection_not_found", "Collection") };
    http::error(404, code, &format!("{name} with the requested ID '{id}' could not be found."))
}

pub(crate) fn database_missing(id: &str) -> Result<Response> {
    http::error(404, "database_not_found", &format!("Database with the requested ID '{id}' could not be found."))
}

pub(crate) fn invalid_id(parameter: &str) -> Result<Response> {
    http::error(400, "general_argument_invalid", &format!("Invalid `{parameter}` param: Expected a valid identifier"))
}

fn rename(value: &mut Map<String, Value>, old: &str, new: &str) {
    if let Some(field) = value.remove(old) {
        value.insert(new.to_owned(), field);
    }
}

pub(crate) fn decode_id(value: &str) -> Option<std::borrow::Cow<'_, str>> {
    percent_decode_str(value).decode_utf8().ok().filter(|id| valid_id(id))
}

pub(crate) fn decode_key(value: &str) -> Option<std::borrow::Cow<'_, str>> {
    percent_decode_str(value).decode_utf8().ok().filter(|key| valid_key(key))
}

fn nonempty(value: &str) -> Option<&str> {
    (!value.is_empty()).then_some(value)
}
