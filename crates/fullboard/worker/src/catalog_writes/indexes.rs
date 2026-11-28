use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Map, Value};
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
    js_sys::Date as JsDate,
};

use super::schema;
use crate::{
    access::Scope,
    collections::{collection_missing, database_missing, decode_id, decode_key, invalid_id},
    databases::{Family, Grant, valid_key},
    events, http, identifiers, project,
};

#[derive(Clone, Copy)]
pub(super) enum Action {
    Create,
    Delete,
}

pub(super) enum Route<'a> {
    Index {
        family: Family,
        database: &'a str,
        collection: &'a str,
        action: Action,
        key: Option<&'a str>,
    },
    /// `PATCH .../attributes/:key/relationship` and
    /// `PATCH .../columns/:key/relationship` are aliases of the canonical
    /// `.../attributes/relationship/:key` update. The canonical path is built
    /// here so the alias shares the existing relationship handler verbatim.
    Alias {
        canonical: String,
    },
}

#[derive(Deserialize)]
struct Parent {
    has_database: u8,
    has_collection: u8,
}

#[derive(Deserialize)]
struct Present {
    present: u8,
}

#[derive(Deserialize)]
struct Total {
    total: u32,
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

impl<'a> Route<'a> {
    pub(super) fn lookup(path: &'a str, method: &Method) -> Option<Self> {
        let path = path.strip_prefix("/v1/")?;
        let segments = path.split('/').collect::<Vec<_>>();
        let family = Family::from_namespace(segments.first()?)?;
        if matches!(family, Family::Documents | Family::Vectors) {
            if segments.len() >= 5
                && segments[2] == family.collection_segment()
                && segments[4] == "indexes"
                && segments.len() <= 6
                && !segments[1].is_empty()
                && !segments[3].is_empty()
                && segments.get(5).is_none_or(|key| !key.is_empty())
            {
                let key = segments.get(5).filter(|key| !key.is_empty()).copied();
                let action = match (matches!(method, Method::Post), matches!(method, Method::Delete), key) {
                    (true, false, None) => Action::Create,
                    (false, true, Some(_)) => Action::Delete,
                    _ => return None,
                };
                return Some(Self::Index { family, database: segments[1], collection: segments[3], action, key });
            }
            return None;
        }
        if matches!(family, Family::Legacy | Family::Tables) && matches!(method, Method::Patch) && segments.len() == 7 {
            let columns = if family == Family::Tables { "columns" } else { "attributes" };
            if segments[2] == family.collection_segment()
                && segments[4] == columns
                && segments[6] == "relationship"
                && !segments[1].is_empty()
                && !segments[3].is_empty()
                && !segments[5].is_empty()
            {
                return Some(Self::Alias {
                    canonical: format!(
                        "/v1/{}/{}/{}/{}/{}/relationship/{}",
                        segments[0], segments[1], segments[2], segments[3], segments[4], segments[5]
                    ),
                });
            }
        }
        None
    }

    pub(super) async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        match self {
            Self::Alias { canonical } => {
                let Some(route) = crate::schema_writes::Route::lookup(&canonical, Method::Patch) else {
                    return http::route_not_found();
                };
                route.respond(request, env).await
            }
            Self::Index { family, database, collection, action, key } => {
                respond_index(request, env, family, database, collection, action, key).await
            }
        }
    }
}

async fn respond_index(
    request: &mut Request,
    env: &Env,
    family: Family,
    database: &str,
    collection: &str,
    action: Action,
    key: Option<&str>,
) -> Result<Response> {
    let scope = match family {
        Family::Documents => Scope::DocumentsDbIndexesWrite,
        Family::Vectors => Scope::VectorsDbIndexesWrite,
        _ => return http::route_not_found(),
    };
    let db = env.d1("PLATFORM")?;
    let grant = match Grant::authenticate(request, env, &db, scope).await? {
        Ok(grant) => grant,
        Err(denial) => return denial.response(),
    };
    let Some(database) = decode_id(database) else {
        return invalid_id("databaseId");
    };
    let Some(collection) = decode_id(collection) else {
        return invalid_id("collectionId");
    };
    let (key, body) = match action {
        Action::Create => {
            let body = match request.json::<Map<String, Value>>().await {
                Ok(body) => body,
                Err(_) => return http::error(400, "general_argument_invalid", "Invalid JSON object"),
            };
            let Some(key) = body.get("key").and_then(Value::as_str).filter(|key| valid_key(key)) else {
                return invalid_id("key");
            };
            (key.to_owned(), Some(body))
        }
        Action::Delete => {
            let Some(key) = key.and_then(decode_key) else {
                return invalid_id("key");
            };
            (key.into_owned(), None)
        }
    };
    let types = family.allowed_types();
    let parent = db
        .prepare(format!(
            "SELECT EXISTS(SELECT 1 FROM platform_database_catalog
                 WHERE project_id=?1 AND id=?2 AND type IN {types}) AS has_database,
                EXISTS(SELECT 1 FROM platform_collection_catalog
                 WHERE project_id=?1 AND database_id=?2 AND id=?3) AS has_collection"
        ))
        .bind_refs([D1Type::Text(&grant.project), D1Type::Text(&database), D1Type::Text(&collection)].iter())?
        .first::<Parent>(None)
        .await?;
    let Some(parent) = parent else { return database_missing(&database) };
    if parent.has_database == 0 {
        return database_missing(&database);
    }
    if parent.has_collection == 0 {
        return collection_missing(false, &collection);
    }
    if !authorized(&db, &grant).await? {
        return crate::access::Denial::Unauthorized.response();
    }

    match action {
        Action::Create => {
            create(&db, env, family, &grant, &database, &collection, &key, body.unwrap_or_default()).await
        }
        Action::Delete => delete(&db, env, &grant, &database, &collection, &key).await,
    }
}

async fn authorized(db: &D1Database, grant: &Grant) -> Result<bool> {
    let gate = project::GRANTED;
    Ok(db
        .prepare(format!("SELECT 1 AS allowed WHERE {gate}"))
        .bind_refs(grant.args().map(D1Type::Text).iter())?
        .first::<u8>(Some("allowed"))
        .await?
        .is_some())
}

async fn create(
    db: &D1Database,
    env: &Env,
    family: Family,
    grant: &Grant,
    database: &str,
    collection: &str,
    key: &str,
    body: Map<String, Value>,
) -> Result<Response> {
    let types = family.allowed_types();
    let duplicate = db
        .prepare(
            "SELECT EXISTS(SELECT 1 FROM platform_collection_schema
               WHERE project_id=?1 AND database_id=?2 AND collection_id=?3 AND kind='index' AND key=?4) AS present",
        )
        .bind_refs(
            [D1Type::Text(&grant.project), D1Type::Text(database), D1Type::Text(collection), D1Type::Text(key)].iter(),
        )?
        .first::<Present>(None)
        .await?
        .map_or(0, |present| present.present);
    if duplicate != 0 {
        return duplicate_index(key);
    }
    let count = db
        .prepare(
            "SELECT count(*) AS total FROM platform_collection_schema
             WHERE project_id=?1 AND database_id=?2 AND collection_id=?3 AND kind='index'",
        )
        .bind_refs([D1Type::Text(&grant.project), D1Type::Text(database), D1Type::Text(collection)].iter())?
        .first::<Total>(None)
        .await?
        .map_or(0, |total| total.total);
    if count >= 100 {
        return http::error(
            400,
            "index_limit_exceeded",
            &format!("The maximum number of indexes for collection '{collection}' has been reached."),
        );
    }
    let columns = db
        .prepare(format!(
            "SELECT key, coalesce(json_extract(definition, '$.array'), 0) AS array,
                    coalesce(json_extract(definition, '$.type'), '') AS type
             FROM platform_collection_schema
             WHERE project_id=?1 AND database_id=?2 AND collection_id=?3 AND kind='attribute'
               AND coalesce(json_extract(definition, '$.status'), 'available') = 'available'"
        ))
        .bind_refs([D1Type::Text(&grant.project), D1Type::Text(database), D1Type::Text(collection)].iter())?
        .all()
        .await?;
    let known = columns
        .results::<Column>()?
        .into_iter()
        .map(|column| (column.key, schema::KnownAttribute { array: column.array != 0, kind: column.kind }))
        .collect::<BTreeMap<_, _>>();
    let clock = Date::now();
    let now = String::from(JsDate::from(clock).to_iso_string());
    let mut definition = match schema::index(&body, &known, 0, &now, family) {
        Ok(definition) => definition.definition,
        Err(problem) => return problem.response(),
    };
    definition.insert("status".to_owned(), Value::from("processing"));
    let payload = serde_json::to_string(&definition)?;
    if payload.len() > 2_000_000 {
        return http::error(413, "general_payload_too_large", "Schema exceeds D1's value size limit.");
    }
    let token = identifiers::mutation_token()?;
    let event = format!("databases.{database}.collections.{collection}.indexes.{key}.create");
    let resource = format!("database/{database}/collection/{collection}/index/{key}");
    let insert = db
        .prepare(format!(
            r#"INSERT INTO platform_collection_schema
                 (project_id, database_id, collection_id, kind, key, position, definition, mutation_token)
               SELECT ?1, ?2, ?3, 'index', ?4,
                 coalesce((SELECT max(position) FROM platform_collection_schema
                   WHERE project_id=?1 AND database_id=?2 AND collection_id=?3 AND kind='index'), -1) + 1,
                 json_set(?5, '$."$id"',
                   coalesce(d.source_sequence, d.rowid) || '_' || coalesce(c.source_sequence, c.rowid) || '_' || ?4),
                 ?6
               FROM platform_database_catalog d
               JOIN platform_collection_catalog c ON c.project_id=d.project_id AND c.database_id=d.id
               WHERE d.project_id=?1 AND d.id=?2 AND c.id=?3 AND d.type IN {types}
               ON CONFLICT (project_id, database_id, collection_id, kind, key) DO NOTHING"#,
        ))
        .bind_refs(
            [
                D1Type::Text(&grant.project),
                D1Type::Text(database),
                D1Type::Text(collection),
                D1Type::Text(key),
                D1Type::Text(&payload),
                D1Type::Text(&token),
            ]
            .iter(),
        )?;
    let job = db
        .prepare(
            "INSERT INTO platform_schema_jobs
               (id, project_id, database_id, collection_id, kind, key, action, tables, queued_at)
             SELECT ?5, ?1, ?2, ?3, 'index', ?4, 'create', 0, ?6 FROM platform_collection_schema
             WHERE project_id=?1 AND database_id=?2 AND collection_id=?3 AND kind='index' AND key=?4
               AND mutation_token=?5",
        )
        .bind_refs(
            [
                D1Type::Text(&grant.project),
                D1Type::Text(database),
                D1Type::Text(collection),
                D1Type::Text(key),
                D1Type::Text(&token),
                D1Type::Text(&now),
            ]
            .iter(),
        )?;
    let outbox = db
        .prepare(format!(
            "INSERT INTO platform_outbox
               (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
             SELECT ?1, ?2, ?3, 'index.create', ?4, definition,
                    strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             FROM platform_collection_schema
             WHERE project_id=?1 AND database_id=?5 AND collection_id=?6 AND kind='index' AND key=?7
               AND mutation_token=?8
             RETURNING payload"
        ))
        .bind_refs(
            [
                D1Type::Text(&grant.project),
                D1Type::Text(&grant.actor),
                D1Type::Text(&event),
                D1Type::Text(&resource),
                D1Type::Text(database),
                D1Type::Text(collection),
                D1Type::Text(key),
                D1Type::Text(&token),
            ]
            .iter(),
        )?;
    let results = db.batch(vec![insert, job, outbox]).await?;
    let payload = results.get(2).and_then(|result| result.results::<Event>().ok()).and_then(|mut rows| rows.pop());
    let Some(payload) = payload else { return duplicate_index(key) };
    events::announce_schema(env, token, true).await;
    Ok(http::json_response(&serde_json::from_str::<Value>(&payload.payload)?)?.with_status(202))
}

async fn delete(
    db: &D1Database,
    env: &Env,
    grant: &Grant,
    database: &str,
    collection: &str,
    key: &str,
) -> Result<Response> {
    let present = db
        .prepare(
            "SELECT EXISTS(SELECT 1 FROM platform_collection_schema
               WHERE project_id=?1 AND database_id=?2 AND collection_id=?3 AND kind='index' AND key=?4) AS present",
        )
        .bind_refs(
            [D1Type::Text(&grant.project), D1Type::Text(database), D1Type::Text(collection), D1Type::Text(key)].iter(),
        )?
        .first::<Present>(None)
        .await?
        .map_or(0, |present| present.present);
    if present == 0 {
        return index_missing(key);
    }
    let now = String::from(JsDate::from(Date::now()).to_iso_string());
    let token = identifiers::mutation_token()?;
    let event = format!("databases.{database}.collections.{collection}.indexes.{key}.update");
    let resource = format!("database/{database}/collection/{collection}/index/{key}");
    let mutate = db
        .prepare(
            "UPDATE platform_collection_schema
             SET mutation_token=?5,
                 definition=json_set(definition, '$.status', 'deleting', '$.\"$updatedAt\"', ?6),
                 detail=CASE WHEN detail IS NOT NULL
                   THEN json_set(detail, '$.status', 'deleting', '$.\"$updatedAt\"', ?6) END
             WHERE project_id=?1 AND database_id=?2 AND collection_id=?3 AND kind='index' AND key=?4",
        )
        .bind_refs(
            [
                D1Type::Text(&grant.project),
                D1Type::Text(database),
                D1Type::Text(collection),
                D1Type::Text(key),
                D1Type::Text(&token),
                D1Type::Text(&now),
            ]
            .iter(),
        )?;
    let job = db
        .prepare(
            "INSERT INTO platform_schema_jobs
               (id, project_id, database_id, collection_id, kind, key, action, tables, queued_at)
             SELECT ?5, ?1, ?2, ?3, 'index', ?4, 'delete', 0, ?6 FROM platform_collection_schema
             WHERE project_id=?1 AND database_id=?2 AND collection_id=?3 AND kind='index' AND key=?4
               AND mutation_token=?5",
        )
        .bind_refs(
            [
                D1Type::Text(&grant.project),
                D1Type::Text(database),
                D1Type::Text(collection),
                D1Type::Text(key),
                D1Type::Text(&token),
                D1Type::Text(&now),
            ]
            .iter(),
        )?;
    let outbox = db
        .prepare(format!(
            "INSERT INTO platform_outbox
               (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
             SELECT ?1, ?2, ?3, 'index.delete', ?4, definition,
                    strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
             FROM platform_collection_schema
             WHERE project_id=?1 AND database_id=?5 AND collection_id=?6 AND kind='index' AND key=?7
               AND mutation_token=?8
             RETURNING payload"
        ))
        .bind_refs(
            [
                D1Type::Text(&grant.project),
                D1Type::Text(&grant.actor),
                D1Type::Text(&event),
                D1Type::Text(&resource),
                D1Type::Text(database),
                D1Type::Text(collection),
                D1Type::Text(key),
                D1Type::Text(&token),
            ]
            .iter(),
        )?;
    let results = db.batch(vec![mutate, job, outbox]).await?;
    let event = results.get(2).and_then(|result| result.results::<Event>().ok()).and_then(|mut rows| rows.pop());
    if event.is_none() {
        return index_missing(key);
    }
    events::announce_schema(env, token, false).await;
    Ok(Response::empty()?.with_status(204))
}

fn duplicate_index(key: &str) -> Result<Response> {
    http::error(
        409,
        "index_already_exists",
        &format!("Index with the requested key '{key}' already exists. Try again with a different key."),
    )
}

fn index_missing(key: &str) -> Result<Response> {
    http::error(404, "index_not_found", &format!("Index with the requested key '{key}' could not be found."))
}
