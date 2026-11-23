use percent_encoding::percent_decode_str;
use serde::Deserialize;
use serde_json::{Map, Value};
use worker::{
    Env, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{
    access::{self, Access, Scope},
    catalog_page::{self, Page},
    database_queries::Catalog,
    databases::valid_id,
    http,
};

pub struct Route<'a> {
    database: &'a str,
    collection: Option<&'a str>,
    tables: bool,
    child: Option<(Kind, Option<&'a str>)>,
}

#[derive(Clone, Copy)]
enum Kind {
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

    fn to_table_model(self, entry: &mut Map<String, Value>) {
        let (old, new) = match self {
            Self::Attribute => ("relatedCollection", "relatedTable"),
            Self::Index => ("attributes", "columns"),
        };
        rename(entry, old, new);
    }
}

impl<'a> Route<'a> {
    pub fn lookup(path: &'a str) -> Option<Self> {
        let mut segments = path.strip_prefix("/v1/")?.split('/');
        let (tables, parent_segment, field_segment) = match segments.next()? {
            "databases" => (false, "collections", "attributes"),
            "tablesdb" => (true, "tables", "columns"),
            _ => return None,
        };
        let database = nonempty(segments.next()?)?;
        if segments.next()? != parent_segment {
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
                    value if value == field_segment => Kind::Attribute,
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
        Some(Self { database, collection, tables, child })
    }

    fn scope(&self) -> Scope {
        match (self.tables, self.child) {
            (false, _) => Scope::CollectionsRead,
            (true, None) => Scope::TablesRead,
            (true, Some((Kind::Attribute, _))) => Scope::ColumnsRead,
            (true, Some((Kind::Index, _))) => Scope::IndexesRead,
        }
    }

    pub async fn respond(self, request: &Request, env: &Env) -> Result<Response> {
        let project = match access::require(request, env, self.scope()).await? {
            Access::Granted { project, .. } => project,
            Access::Denied(denial) => return denial.response(),
        };
        let Some(database) = decode_id(self.database) else {
            return invalid_id("databaseId");
        };
        let db = env.d1("PLATFORM")?;
        let Some(raw_collection) = self.collection else {
            return self.list(request, &db, &project, &database).await;
        };
        let Some(collection) = decode_id(raw_collection) else {
            return invalid_id(if self.tables { "tableId" } else { "collectionId" });
        };
        let parent_args = [&D1Type::Text(&project), &D1Type::Text(&database), &D1Type::Text(&collection)];
        if let Some((kind, key)) = self.child {
            let Some(encoded_key) = key else {
                return self.list_schema(request, &db, &project, &database, &collection, kind).await;
            };
            let Some(key) = decode_id(encoded_key) else {
                return invalid_id("key");
            };
            let row = db
                .prepare(
                    "SELECT c.id AS collection_id, coalesce(s.detail, s.definition) AS entry
                     FROM platform_database_catalog AS d
                     LEFT JOIN platform_collection_catalog AS c
                       ON c.project_id = d.project_id AND c.database_id = d.id AND c.id = ?3
                     LEFT JOIN platform_collection_schema AS s
                       ON s.project_id = c.project_id AND s.database_id = c.database_id
                      AND s.collection_id = c.id AND s.kind = ?4 AND s.key = ?5
                     WHERE d.project_id = ?1 AND d.id = ?2 AND d.type IN ('legacy', 'tablesdb')",
                )
                .bind_refs(parent_args.into_iter().chain([&D1Type::Text(kind.stored_name()), &D1Type::Text(&key)]))?
                .first::<SchemaRow>(None)
                .await?;
            let Some(row) = row else { return database_missing(&database) };
            if row.collection_id.is_none() {
                return self.collection_missing(&collection);
            }
            let Some(value) = row.entry else {
                let (code, name) = kind.not_found(self.tables);
                return http::error(404, code, &format!("{name} with the requested key '{key}' could not be found."));
            };
            let mut entry: Map<String, Value> = serde_json::from_str(&value)?;
            if self.tables {
                kind.to_table_model(&mut entry);
            }
            return http::json_response(&entry);
        }

        let parent = db
            .prepare(format!(
                "SELECT {COLLECTION_RESPONSE} AS response
                 FROM platform_database_catalog AS d
                 LEFT JOIN platform_collection_catalog AS c
                   ON c.project_id = d.project_id AND c.database_id = d.id AND c.id = ?3
                 WHERE d.project_id = ?1 AND d.id = ?2 AND d.type IN ('legacy', 'tablesdb')",
            ))
            .bind_refs(parent_args)?
            .first::<CollectionRow>(None)
            .await?;
        let Some(parent) = parent else { return database_missing(&database) };
        let Some(value) = parent.response else { return self.collection_missing(&collection) };
        let mut base: Map<String, Value> = serde_json::from_str(&value)?;
        if self.tables {
            to_table_model(&mut base);
        }
        http::json_response(&base)
    }

    async fn list(&self, request: &Request, db: &D1Database, project: &str, database: &str) -> Result<Response> {
        let exists = db
            .prepare(
                "SELECT 1 AS present FROM platform_database_catalog WHERE project_id = ?1
                      AND id = ?2 AND type IN ('legacy', 'tablesdb')",
            )
            .bind_refs([&D1Type::Text(project), &D1Type::Text(database)])?
            .first::<u8>(Some("present"))
            .await?
            .is_some();
        if !exists {
            return database_missing(database);
        }
        let source = format!(
            "SELECT c.id AS cursor_key, {COLLECTION_RESPONSE} AS response,
                    coalesce(c.source_sequence, c.rowid) AS sequence, 1 AS eligible
             FROM platform_collection_catalog AS c WHERE c.project_id = ?1 AND c.database_id = ?2"
        );
        let (catalog, entity, group) = if self.tables {
            (Catalog::Tables, "Table", "tables")
        } else {
            (Catalog::Collections, "Collection", "collections")
        };
        match catalog_page::read(request, db, catalog, &source, &[project, database], entity).await? {
            Page::Rows { total, mut documents } => {
                if self.tables {
                    for item in &mut documents {
                        to_table_model(item);
                    }
                }
                http::json_response(&serde_json::json!({ "total": total, group: documents }))
            }
            Page::Rejected(response) => Ok(response),
        }
    }

    async fn list_schema(
        &self,
        request: &Request,
        db: &D1Database,
        project: &str,
        database: &str,
        collection: &str,
        kind: Kind,
    ) -> Result<Response> {
        let parent = db
            .prepare(
                "SELECT c.id AS collection_id FROM platform_database_catalog AS d
                 LEFT JOIN platform_collection_catalog AS c
                   ON c.project_id = d.project_id AND c.database_id = d.id AND c.id = ?3
                 WHERE d.project_id = ?1 AND d.id = ?2 AND d.type IN ('legacy', 'tablesdb')",
            )
            .bind_refs([&D1Type::Text(project), &D1Type::Text(database), &D1Type::Text(collection)])?
            .first::<SchemaParent>(None)
            .await?;
        let Some(parent) = parent else { return database_missing(database) };
        if parent.collection_id.is_none() {
            return self.collection_missing(collection);
        }

        let source = "SELECT key AS cursor_key, definition AS response, position AS sequence, 1 AS eligible
                      FROM platform_collection_schema WHERE project_id = ?1 AND database_id = ?2
                      AND collection_id = ?3 AND kind = ?4";
        let (catalog, entity, group) = match (kind, self.tables) {
            (Kind::Attribute, false) => (Catalog::Attributes, "Attribute", "attributes"),
            (Kind::Attribute, true) => (Catalog::Attributes, "Column", "columns"),
            (Kind::Index, _) => (Catalog::Indexes, "Index", "indexes"),
        };
        match catalog_page::read(
            request,
            db,
            catalog,
            source,
            &[project, database, collection, kind.stored_name()],
            entity,
        )
        .await?
        {
            Page::Rows { total, mut documents } => {
                if self.tables {
                    for item in &mut documents {
                        kind.to_table_model(item);
                    }
                }
                http::json_response(&serde_json::json!({ "total": total, group: documents }))
            }
            Page::Rejected(response) => Ok(response),
        }
    }

    fn collection_missing(&self, id: &str) -> Result<Response> {
        collection_missing(self.tables, id)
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
    )))
)";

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

fn nonempty(value: &str) -> Option<&str> {
    (!value.is_empty()).then_some(value)
}
