use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use worker::{
    Env, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{databases::Family, http};

const NOW_MS: &str = "CAST(unixepoch('subsec')*1000 AS INTEGER)";

/// Everything the cache key depends on besides the query itself.
pub(super) struct Context<'a> {
    pub db: &'a D1Database,
    pub env: &'a Env,
    pub project: &'a str,
    pub database: &'a str,
    pub collection: &'a str,
    pub family: Family,
    pub roles: &'a [String],
    pub privileged: bool,
    pub revision: &'a str,
    pub permissions: Option<&'a str>,
    pub document_security: Option<u8>,
    /// The page holds decrypted attributes or related rows (which may be decrypted): the
    /// row stores it sealed with the instance key, so no plaintext reaches
    /// `platform_list_cache` although the reference caches these lists like any other.
    pub seal: bool,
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

/// Builds one key for the documents and one for the total of a list response.
///
/// As the reference's `getListCacheField()` (`Databases/Action.php`), the key covers the
/// caller's roles (and privilege), the exact query list, the collection schema revision, and
/// the collection permissions/documentSecurity, so callers with different visibility and
/// collections whose shape or grants changed never share a row. The documents do not depend
/// on `total`: a list asked with and without it shares the cached page.
pub(super) fn keys(context: &Context<'_>, request: &Request) -> Result<Keys> {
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

/// A hit: the cached page, with the cached total (0 when the caller asked for none).
pub(super) fn hit(group: &str, total: u32, documents: Vec<Map<String, Value>>) -> Result<Response> {
    let mut response = http::json_response(&json!({ "total": total, group: documents }))?;
    response.headers_mut().set("X-Appwrite-Cache", "hit")?;
    Ok(response)
}

/// Caches the page a list read answered and marks it `miss`, or answers the cached page
/// (`hit`) with the total that read counted. The reference saves the documents only when
/// the page is not empty and the total whenever it was counted (`XList.php`).
pub(super) async fn finish(
    context: &Context<'_>,
    keys: &Keys,
    cached: Option<Vec<Map<String, Value>>>,
    mut response: Response,
    group: &str,
    ttl: u32,
    include_total: bool,
) -> Result<Response> {
    if response.status_code() != 200 {
        return Ok(response);
    }
    let headers = response.headers().clone();
    let bytes = response.bytes().await?;
    let Ok(Value::Object(mut body)) = serde_json::from_slice::<Value>(&bytes) else {
        return Ok(Response::from_bytes(bytes)?.with_status(200).with_headers(headers));
    };
    let total = body.get("total").and_then(Value::as_u64).map_or(0, |total| total as u32);
    let hit = cached.is_some();
    match cached {
        Some(documents) => {
            body.insert(group.to_owned(), Value::from(documents.into_iter().map(Value::Object).collect::<Vec<_>>()));
        }
        None => {
            let page = body
                .get(group)
                .and_then(Value::as_array)
                .and_then(|items| items.iter().map(|item| item.as_object().cloned()).collect::<Option<Vec<_>>>());
            if let Some(page) = page.filter(|page| !page.is_empty()) {
                store_documents(context, &keys.documents, &page, ttl).await;
            }
        }
    }
    if include_total {
        store_total(context, &keys.total, total, ttl).await;
    }
    let mut response = http::json_response(&Value::Object(body))?;
    response.headers_mut().set("X-Appwrite-Cache", if hit { "hit" } else { "miss" })?;
    Ok(response)
}

/// Drops every cached list of a collection with document security, as the reference's
/// `withPermissionPurge()` does around a write that sets document permissions: only such a
/// collection reads through document permissions, so only its cached pages can keep serving
/// a row whose read was revoked.
pub(super) async fn purge(db: &D1Database, project: &str, database: &str, collection: &str) -> Result<()> {
    db.prepare(
        "DELETE FROM platform_list_cache
         WHERE project_id = ?1 AND database_id = ?2 AND collection_id = ?3
           AND EXISTS (SELECT 1 FROM platform_collection_catalog c
                       WHERE c.project_id = ?1 AND c.database_id = ?2 AND c.id = ?3
                         AND json_extract(c.response, '$.documentSecurity'))",
    )
    .bind_refs([project, database, collection].map(D1Type::Text).iter())?
    .run()
    .await
    .map(|_| ())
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
            "documents" => cached.documents = row.documents.and_then(|documents| open(context, &documents)),
            "total" => cached.total = row.total,
            _ => {}
        }
    }
    Ok(cached)
}

/// A sealed page is stored as a one-element array holding the envelope, so the column keeps
/// its JSON-array CHECK; a plain page is an array of documents. An envelope that no longer
/// opens (rotated key) is a miss.
fn open(context: &Context<'_>, documents: &str) -> Option<Vec<Map<String, Value>>> {
    let mut items: Vec<Value> = serde_json::from_str(documents).ok()?;
    if let [Value::String(_)] = items.as_slice() {
        let envelope = items.pop()?;
        let Value::String(plain) = super::decrypt_value(context.env, &envelope).ok()? else { return None };
        return serde_json::from_str(&plain).ok();
    }
    items
        .into_iter()
        .map(|item| match item {
            Value::Object(document) => Some(document),
            _ => None,
        })
        .collect()
}

/// A write failure (including a row over the D1 size limit) leaves the response
/// untouched; the next list request recomputes and tries again.
async fn store_documents(context: &Context<'_>, key: &str, documents: &[Map<String, Value>], ttl: u32) {
    let Ok(mut documents) = serde_json::to_string(documents) else { return };
    if context.seal {
        let sealed = match super::encrypt_value(context.env, &Value::String(documents)) {
            Ok(sealed) => sealed,
            Err(error) => {
                worker::console_error!("Failed to seal a cached list response: {error}");
                return;
            }
        };
        let Ok(wrapped) = serde_json::to_string(&[sealed]) else { return };
        documents = wrapped;
    }
    if let Err(error) = store(context, key, "documents", Some(&documents), None, ttl).await {
        worker::console_error!("Failed to cache a list response: {error}");
    }
}

async fn store_total(context: &Context<'_>, key: &str, total: u32, ttl: u32) {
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
