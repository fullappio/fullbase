use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use worker::{
    Method, Request, Result,
    d1::{D1Database, D1Type},
};

use crate::{
    database_queries::{Catalog, QueryPlan},
    databases::Family,
};

const NOW_MS: &str = "CAST(unixepoch('subsec')*1000 AS INTEGER)";

/// Everything the cache key depends on besides the query itself.
pub(super) struct Context<'a> {
    pub db: &'a D1Database,
    pub project: &'a str,
    pub database: &'a str,
    pub collection: &'a str,
    pub family: Family,
    pub roles: &'a [String],
    pub privileged: bool,
    pub revision: &'a str,
    pub permissions: Option<&'a str>,
    pub document_security: Option<u8>,
}

pub(super) struct Keys {
    pub documents: String,
    pub total: String,
}

#[derive(Default)]
pub(super) struct Cached {
    pub documents: Option<Vec<Map<String, Value>>>,
    pub total: Option<u32>,
}

#[derive(Deserialize)]
struct Row {
    kind: String,
    documents: Option<String>,
    total: Option<u32>,
}

#[derive(Deserialize)]
struct Total {
    total: u32,
}

/// Builds one key for the documents and one for the total of a list response.
///
/// The key covers the caller's roles and privilege, the exact query list, the
/// collection schema revision, and the collection permissions/documentSecurity,
/// so callers with different visibility and collections whose shape or grants
/// changed never share a row.
pub(super) fn keys(context: &Context<'_>, request: &Request, include_total: bool) -> Result<Keys> {
    let queries: Vec<(String, String)> = request
        .url()?
        .query_pairs()
        .filter(|(name, _)| !matches!(name.as_ref(), "ttl" | "total" | "transactionId"))
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect();
    let material = json!([
        "platform_list_cache",
        context.project,
        context.database,
        context.collection,
        context.family.name(),
        context.roles,
        context.privileged,
        queries,
        include_total,
        context.revision,
        context.permissions,
        context.document_security,
    ]);
    let material = serde_json::to_string(&material)?;
    Ok(Keys { documents: digest(&material, "documents"), total: digest(&material, "total") })
}

fn digest(material: &str, kind: &str) -> String {
    format!("{:x}", Sha256::digest(format!("{material}\n{kind}").as_bytes()))
}

/// A read failure is a miss: the request still gets a response from the database.
pub(super) async fn load(context: &Context<'_>, keys: &Keys) -> Cached {
    match read(context, keys).await {
        Ok(cached) => cached,
        Err(error) => {
            worker::console_error!("Failed to read a cached list response: {error}");
            Cached::default()
        }
    }
}

async fn read(context: &Context<'_>, keys: &Keys) -> Result<Cached> {
    let rows = context
        .db
        .prepare(format!(
            "SELECT kind, documents, total FROM platform_list_cache
             WHERE project_id = ?1 AND cache_key IN (?2, ?3) AND expires_at_ms > {NOW_MS}"
        ))
        .bind_refs([&D1Type::Text(context.project), &D1Type::Text(&keys.documents), &D1Type::Text(&keys.total)])?
        .all()
        .await?
        .results::<Row>()?;

    let mut cached = Cached::default();
    for row in rows {
        match row.kind.as_str() {
            "documents" => cached.documents = row.documents.and_then(|documents| serde_json::from_str(&documents).ok()),
            "total" => cached.total = row.total,
            _ => {}
        }
    }
    Ok(cached)
}

/// A write failure (including a row over the D1 size limit) leaves the response
/// untouched; the next list request recomputes and tries again.
pub(super) async fn store_documents(context: &Context<'_>, key: &str, documents: &[Map<String, Value>], ttl: u32) {
    let Ok(documents) = serde_json::to_string(documents) else { return };
    if let Err(error) = store(context, key, "documents", Some(&documents), None, ttl).await {
        worker::console_error!("Failed to cache a list response: {error}");
    }
}

pub(super) async fn store_total(context: &Context<'_>, key: &str, total: u32, ttl: u32) {
    if let Err(error) = store(context, key, "total", None, Some(total), ttl).await {
        worker::console_error!("Failed to cache a list total: {error}");
    }
}

async fn store(
    context: &Context<'_>,
    key: &str,
    kind: &str,
    documents: Option<&str>,
    total: Option<u32>,
    ttl: u32,
) -> Result<()> {
    let roles = serde_json::to_string(context.roles)?;
    let privileged = D1Type::Integer(if context.privileged { 1 } else { 0 });
    let documents = documents.map_or(D1Type::Null, D1Type::Text);
    let total = total.map_or(D1Type::Null, |total| D1Type::Integer(total as i32));
    let ttl = D1Type::Integer(ttl as i32);
    context
        .db
        .prepare(format!(
            "INSERT INTO platform_list_cache
               (project_id, cache_key, database_id, collection_id, family, kind, privileged, roles,
                documents, total, expires_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, '{kind}', ?6, ?7, ?8, ?9, {NOW_MS} + ?10 * 1000)
             ON CONFLICT (project_id, cache_key) DO UPDATE SET
               database_id = excluded.database_id, collection_id = excluded.collection_id,
               family = excluded.family, kind = excluded.kind, privileged = excluded.privileged,
               roles = excluded.roles, documents = excluded.documents, total = excluded.total,
               expires_at_ms = excluded.expires_at_ms"
        ))
        .bind_refs([
            &D1Type::Text(context.project),
            &D1Type::Text(key),
            &D1Type::Text(context.database),
            &D1Type::Text(context.collection),
            &D1Type::Text(context.family.name()),
            &privileged,
            &D1Type::Text(&roles),
            &documents,
            &total,
            &ttl,
        ])?
        .run()
        .await
        .map(|_| ())
}

/// The documents half of a list without the matching total count.
pub(super) fn documents_only(request: &Request) -> Result<Request> {
    let mut url = request.url()?;
    let pairs: Vec<(String, String)> =
        url.query_pairs().map(|(name, value)| (name.into_owned(), value.into_owned())).collect();
    url.set_query(None);
    {
        let mut params = url.query_pairs_mut();
        for (name, value) in pairs {
            if name != "total" {
                params.append_pair(&name, &value);
            }
        }
        params.append_pair("total", "false");
    }
    Request::new(url.as_str(), Method::Get)
}

/// Counts a list without fetching its page. `None` means the query cannot be
/// parsed, in which case the regular read reports the error to the caller.
pub(super) async fn count(
    request: &Request,
    db: &D1Database,
    catalog: Catalog<'_>,
    source: &str,
    fixed: &[&str],
) -> Result<Option<u32>> {
    let Ok(plan) = QueryPlan::parse(request, catalog, fixed.len()) else { return Ok(None) };
    let where_clause =
        std::iter::once("eligible").chain(plan.predicates.iter().map(String::as_str)).collect::<Vec<_>>().join(" AND ");
    let args: Vec<D1Type> =
        fixed.iter().copied().chain(plan.values.iter().map(String::as_str)).map(D1Type::Text).collect();
    let total = db
        .prepare(format!(
            "SELECT count(*) AS total FROM (
               SELECT 1 FROM ({source}) WHERE {where_clause} LIMIT 5000
             )"
        ))
        .bind_refs(args.iter())?
        .first::<Total>(None)
        .await?;
    Ok(Some(total.map_or(0, |total| total.total)))
}

pub(super) async fn prune(db: &D1Database) -> Result<()> {
    db.prepare(format!(
        "DELETE FROM platform_list_cache WHERE rowid IN (
           SELECT rowid FROM platform_list_cache WHERE expires_at_ms < {NOW_MS}
           ORDER BY expires_at_ms LIMIT 256)"
    ))
    .run()
    .await
    .map(|_| ())
}
