use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{
    Date, Env, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{
    Actor, BucketAction, bucket_missing, grant_error, grants, invalid_parameter, object, optional_text,
    select_rejected, select_requested, time,
};
use crate::{
    access::Denial,
    catalog_page::{self, Page},
    database_queries::Catalog,
    databases::valid_id,
    http, identifiers, project,
};

pub(super) const DEFAULT_LIMIT: u64 = 30_000_000;
/// Bucket writes re-prove the caller in the statement: `?3` is the credential
/// proof (`{"key": digest}` or the admin console session) that must hold
/// `buckets.write` through `project::GRANTED`, `?4` the request time.
const WRITE_GRANTED: project::GrantedAt =
    project::GrantedAt { proof: "?3", scopes: r#"'["buckets.write"]'"#, now: "?4" };

#[derive(Deserialize)]
pub(super) struct BucketSettings {
    pub generation: String,
    pub revision: String,
    pub response: String,
    pub granted: u8,
    pub enabled: u8,
    pub file_security: u8,
    pub transformations: u8,
}

pub(super) async fn policy(
    db: &D1Database,
    project: &str,
    bucket: &str,
    grants: &str,
) -> Result<Option<BucketSettings>> {
    db.prepare(
        r#"SELECT generation, CAST(policy_revision AS TEXT) AS revision, response,
                    EXISTS (SELECT 1 FROM json_each(b.response, '$."$permissions"') p
                            JOIN json_each(?3) a ON a.value = p.value) AS granted,
                    coalesce(json_extract(b.response, '$.enabled'), 0) AS enabled,
                    coalesce(json_extract(b.response, '$.fileSecurity'), 0) AS file_security,
                    coalesce(json_extract(b.response, '$.transformations'), 1) AS transformations
                  FROM platform_storage_buckets b WHERE project_id = ?1 AND id = ?2"#,
    )
    .bind_refs([project, bucket, grants].map(D1Type::Text).iter())?
    .first::<BucketSettings>(None)
    .await
}

pub(super) async fn respond(
    action: BucketAction,
    request: &mut Request,
    env: &Env,
    actor: &Actor,
    id: Option<&str>,
) -> Result<Response> {
    let db = env.d1("PLATFORM")?;
    if matches!(action, BucketAction::List) {
        if select_requested(request)? {
            return select_rejected();
        }
        // Same predicate as the reference collection read: a key bypasses
        // permissions, while a role only sees buckets whose own `read` grants
        // match it. The filter is inside the page/count source so hidden
        // buckets never affect the cursor or `total`.
        let read = actor.role_permissions("read")?;
        let source = r#"SELECT b.id AS cursor_key, b.response,
                        CAST(coalesce(b.source_sequence, b.rowid) AS INTEGER) AS sequence, 1 AS eligible
                      FROM platform_storage_buckets b
                      WHERE b.project_id = ?1
                        AND (?2 = '1' OR EXISTS (
                          SELECT 1 FROM json_each(b.response, '$."$permissions"') p
                          JOIN json_each(?3) a ON a.value = p.value))"#;
        return match catalog_page::read(
            request,
            &db,
            Catalog::Buckets,
            source,
            &[&actor.project, actor.bypass(), &read],
            "Bucket",
        )
        .await?
        {
            Page::Rejected(response) => Ok(response),
            Page::Rows { total, documents } => http::json_response(&json!({ "total": total, "buckets": documents })),
        };
    }
    if matches!(action, BucketAction::Get) {
        let Some(id) = id else {
            return bucket_missing();
        };
        return match policy(&db, &actor.project, id, "[]").await? {
            Some(bucket) => http::json_response(&serde_json::from_str::<Value>(&bucket.response)?),
            None => bucket_missing(),
        };
    }
    let Some(proof) = actor.proof.clone() else {
        return Denial::Unauthorized.response();
    };
    let gate = format!("(?2 <> '' AND {WRITE_GRANTED})");
    let now = Date::now().as_millis().to_string();
    if matches!(action, BucketAction::Delete) {
        let Some(id) = id else {
            return bucket_missing();
        };
        return delete(&db, &gate, [&actor.project, id, &proof, &now]).await;
    }
    let creating = matches!(action, BucketAction::Create);
    let body = match request.json::<Map<String, Value>>().await {
        Ok(body) => body,
        Err(_) => return http::error(400, "general_argument_invalid", "Invalid JSON object"),
    };
    let generated;
    let id = match id.or_else(|| body.get("bucketId").and_then(Value::as_str)) {
        Some("unique()") if creating => {
            generated = identifiers::unique()?;
            generated.as_str()
        }
        Some(id) if valid_id(id) => id,
        _ => return invalid_parameter("bucketId"),
    };
    let defaults = match settings(&body, creating) {
        Ok(settings) => settings,
        Err(field) => return invalid_parameter(field),
    };
    let mut data = defaults;
    if let Some(value) = body.get("permissions").filter(|value| !value.is_null()) {
        match grants(value, actor, true) {
            Ok(grants) => {
                data.insert("$permissions".to_owned(), Value::from(grants));
            }
            Err(error) => return grant_error(error, actor),
        }
    } else if creating {
        data.insert("$permissions".to_owned(), json!([]));
    }
    let timestamp = time();
    let mut args = [actor.project.as_str(), id, &proof, &now].into_iter().map(D1Type::Text).collect::<Vec<_>>();
    if creating {
        data.insert("$id".to_owned(), Value::from(id));
        data.insert("$createdAt".to_owned(), Value::from(timestamp.as_str()));
        data.insert("$updatedAt".to_owned(), Value::from(timestamp.as_str()));
        data.insert("totalSize".to_owned(), Value::from(0));
    }
    let payload = serde_json::to_string(&data)?;
    args.push(D1Type::Text(&payload));
    let generation = if creating { identifiers::mutation_token()? } else { timestamp };
    args.push(D1Type::Text(&generation));
    let sql = if creating {
        format!(
            "INSERT INTO platform_storage_buckets (project_id, id, generation, response, policy_revision)
                 SELECT ?1, ?2, ?6, ?5, 1 WHERE {gate}
                 ON CONFLICT (project_id, id) DO NOTHING RETURNING response"
        )
    } else {
        format!(
            r#"UPDATE platform_storage_buckets
                   SET response = CASE WHEN json_patch(response, ?5) = response THEN response
                                      ELSE json_set(json_patch(response, ?5), '$."$updatedAt"', ?6) END,
                       policy_revision = policy_revision + 1
                   WHERE project_id = ?1 AND id = ?2 AND {gate} RETURNING response"#
        )
    };
    let result = db.prepare(sql).bind_refs(args.iter())?.first::<String>(Some("response")).await?;
    match result {
        Some(result) => Ok(http::json_response(&serde_json::from_str::<Value>(&result)?)?.with_status(if creating {
            201
        } else {
            200
        })),
        None if !key_valid(&db, &gate, [&actor.project, id, &proof, &now]).await? => Denial::Unauthorized.response(),
        None if creating => http::error(
            409,
            "storage_bucket_already_exists",
            "A storage bucket with the requested ID already exists. Try again with a different ID or use ID.unique() to generate a unique ID.",
        ),
        None => bucket_missing(),
    }
}

fn settings(body: &Map<String, Value>, creating: bool) -> std::result::Result<Map<String, Value>, &'static str> {
    let name = optional_text(body, "name", 1, 128).map_err(|_| "name")?.ok_or("name")?;
    let mut data = object(json!({ "name": name }));
    if let Some(description) =
        optional_text(body, "description", 0, 1024).map_err(|_| "description")?.or(creating.then_some(""))
    {
        data.insert("description".to_owned(), Value::from(description));
    }
    for (field, default) in [
        ("fileSecurity", false),
        ("enabled", true),
        ("encryption", true),
        ("antivirus", true),
        ("transformations", true),
        ("stripMetadata", false),
    ] {
        let value = match body.get(field) {
            None | Some(Value::Null) if field == "stripMetadata" && !creating => continue,
            Some(Value::Null) if !creating && field == "encryption" => continue,
            None => default,
            Some(Value::Bool(value)) => *value,
            _ => return Err(field),
        };
        data.insert(field.to_owned(), Value::Bool(value));
    }
    match body.get("maximumFileSize") {
        Some(Value::Null) if !creating => {}
        None => {
            data.insert("maximumFileSize".to_owned(), Value::from(DEFAULT_LIMIT));
        }
        Some(value) => {
            let limit = value.as_u64().filter(|value| (1..=DEFAULT_LIMIT).contains(value)).ok_or("maximumFileSize")?;
            data.insert("maximumFileSize".to_owned(), Value::from(limit));
        }
    }
    match body.get("compression") {
        Some(Value::Null) if !creating => {}
        None => {
            data.insert("compression".to_owned(), Value::from("none"));
        }
        Some(value) => {
            let mode = value.as_str().filter(|mode| matches!(*mode, "none" | "gzip" | "zstd")).ok_or("compression")?;
            data.insert("compression".to_owned(), Value::from(mode));
        }
    }
    let extensions = match body.get("allowedFileExtensions") {
        None => json!([]),
        Some(Value::Array(values))
            if values.len() <= 100
                && values.iter().all(|value| {
                    value.as_str().is_some_and(|value| !value.is_empty() && value.chars().count() <= 64)
                }) =>
        {
            Value::from(values.clone())
        }
        _ => return Err("allowedFileExtensions"),
    };
    data.insert("allowedFileExtensions".to_owned(), extensions);
    Ok(data)
}

async fn key_valid(db: &D1Database, gate: &str, args: [&str; 4]) -> Result<bool> {
    let result = db
        .prepare(format!("SELECT {gate} AS permitted"))
        .bind_refs(args.map(D1Type::Text).iter())?
        .first::<u8>(Some("permitted"))
        .await?;
    Ok(result == Some(1))
}

async fn delete(db: &D1Database, gate: &str, args: [&str; 4]) -> Result<Response> {
    let target = format!("project_id = ?1 AND id = ?2 AND {gate}");
    let values = args.map(D1Type::Text);
    let event = db
        .prepare(format!(
        "INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
         SELECT ?1, '', 'buckets.' || ?2 || '.delete', 'bucket.delete', 'bucket/' || ?2,
            response, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
         FROM platform_storage_buckets WHERE {target} RETURNING payload",
    ))
        .bind_refs(values.iter())?;
    let deletion =
        db.prepare(format!("DELETE FROM platform_storage_buckets WHERE {target}")).bind_refs(values.iter())?;
    let result = db.batch(vec![event, deletion]).await?;
    let Some(log) = result.first() else {
        return Err(worker::Error::RustError("missing bucket deletion result".to_owned()));
    };
    if log.results::<Map<String, Value>>()?.is_empty() {
        return if key_valid(db, gate, args).await? { bucket_missing() } else { Denial::Unauthorized.response() };
    }
    Ok(Response::empty()?.with_status(204))
}
