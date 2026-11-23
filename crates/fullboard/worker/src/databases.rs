use percent_encoding::percent_decode_str;
use serde_json::Value;
use worker::{Env, Request, Response, Result, d1::D1Type};

use crate::{
    access::{self, Access, Scope},
    catalog_page::{self, Page},
    database_queries::Catalog,
    http,
};

pub fn lookup(path: &str) -> Option<&str> {
    let id = path.strip_prefix("/v1/databases/").or_else(|| path.strip_prefix("/v1/tablesdb/"))?;
    if id.is_empty() || id.contains('/') {
        return None;
    }
    Some(id)
}

pub async fn get(request: &Request, env: &Env, encoded_id: &str) -> Result<Response> {
    let project = match access::require(request, env, Scope::DatabasesRead).await? {
        Access::Granted { project, .. } => project,
        Access::Denied(denial) => return denial.response(),
    };
    let id = percent_decode_str(encoded_id).decode_utf8();
    let Some(id) = id.ok().filter(|id| valid_id(id)) else {
        return http::error(
            400,
            "general_argument_invalid",
            "Invalid `databaseId` param: Expected a valid database ID",
        );
    };
    let db = env.d1("PLATFORM")?;
    let item = db
        .prepare(
            "SELECT response FROM platform_database_catalog
             WHERE project_id = ?1 AND id = ?2 AND type IN ('legacy', 'tablesdb')",
        )
        .bind_refs([&D1Type::Text(&project), &D1Type::Text(&id)])?
        .first::<String>(Some("response"))
        .await?;
    match item {
        Some(item) => http::json_response(&serde_json::from_str::<Value>(&item)?),
        None => http::error(
            404,
            "database_not_found",
            &format!("Database with the requested ID '{id}' could not be found."),
        ),
    }
}

pub fn valid_id(id: &str) -> bool {
    id.len() <= 36
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

pub async fn list(request: &Request, env: &Env) -> Result<Response> {
    let project = match access::require(request, env, Scope::DatabasesRead).await? {
        Access::Granted { project, .. } => project,
        Access::Denied(denial) => return denial.response(),
    };
    let db = env.d1("PLATFORM")?;
    let source = "SELECT id AS cursor_key, response, coalesce(source_sequence, rowid) AS sequence,
                      type IN ('legacy', 'tablesdb') AS eligible
                  FROM platform_database_catalog WHERE project_id = ?1";
    match catalog_page::read(request, &db, Catalog::Databases, source, &[&project], "Database").await? {
        Page::Rows { total, documents } => {
            http::json_response(&serde_json::json!({ "total": total, "databases": documents }))
        }
        Page::Rejected(response) => Ok(response),
    }
}
