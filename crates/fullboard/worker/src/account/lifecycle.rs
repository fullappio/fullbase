use serde::Deserialize;
use serde_json::Value;
use worker::{Date, Env, Request, Response, Result, d1::D1Type};

use super::{input_fields, iso, sessions::private_json};
use crate::{
    access::Denial,
    http,
    session::{self, ACTIVE_ACCOUNT, SessionUser},
};

const SELECTOR_FIELDS: &[&str] = &[
    "impersonateUserId",
    "impersonateEmail",
    "impersonatePhone",
    "impersonateuserid",
    "impersonateemail",
    "impersonatephone",
];

#[derive(Deserialize)]
struct Updated {
    profile: String,
}

pub(super) async fn block(request: &mut Request, env: &Env, user: &SessionUser) -> Result<Response> {
    if let Some(response) = reject_targeted_mutation(request).await? {
        return Ok(response);
    }
    let db = env.d1("PLATFORM")?;
    let now = Date::now().as_millis();
    let stamp = iso(now as i64)?;
    let changed = db
        .prepare(format!(
            r#"UPDATE platform_users
        SET enabled=0, account_profile=json_set(account_profile,'$.status',json('false'),'$."$updatedAt"',?7)
        WHERE project_id=?1 AND id=?2 AND EXISTS ({ACTIVE_ACCOUNT})
        RETURNING account_profile AS profile"#,
        ))
        .bind_refs(user.active_bindings(now).iter().chain([&D1Type::Text(&stamp)]))?;
    let log = db
        .prepare(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
         SELECT ?1,?2,'users.'||?2||'.update.status','user.update','user/'||?2,account_profile,?3
         FROM platform_users WHERE project_id=?1 AND id=?2 AND changes()=1",
        )
        .bind_refs([user.project_id.as_str(), &user.user_id, &stamp].map(D1Type::Text).iter())?;
    let results = db.batch(vec![changed, log]).await?;
    let [changed, _] = results.as_slice() else {
        return Err(worker::Error::RustError("unexpected account block result".into()));
    };
    let Some(row) = changed.results::<Updated>()?.into_iter().next() else {
        return Denial::Unauthorized.response();
    };
    let mut response = private_json(&serde_json::from_str::<Value>(&row.profile)?, 200)?;
    session::headers(&mut response, request, &user.project_id, None, 0)?;
    Ok(response)
}

pub(super) async fn delete(request: &mut Request, env: &Env, user: &SessionUser) -> Result<Response> {
    if let Some(response) = reject_targeted_mutation(request).await? {
        return Ok(response);
    }
    let db = env.d1("PLATFORM")?;
    let now = Date::now().as_millis();
    let stamp = iso(now as i64)?;
    let args = user.active_bindings(now);
    let log = db
        .prepare(format!(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
         SELECT ?1,?2,'','user.delete','user/'||?2,account_profile,?7
         FROM platform_users WHERE project_id=?1 AND id=?2 AND EXISTS ({ACTIVE_ACCOUNT})",
        ))
        .bind_refs(args.iter().chain([&D1Type::Text(&stamp)]))?;
    let removed = db
        .prepare(format!(
            "DELETE FROM platform_users WHERE project_id=?1 AND id=?2 AND EXISTS ({ACTIVE_ACCOUNT}) RETURNING id",
        ))
        .bind_refs(args.iter())?;
    let results = db.batch(vec![log, removed]).await?;
    let [_, removed] = results.as_slice() else {
        return Err(worker::Error::RustError("unexpected account deletion result".into()));
    };
    if removed.results::<Value>()?.is_empty() {
        return Denial::Unauthorized.response();
    }
    Ok(Response::empty()?.with_status(204))
}

/// Refuses an account mutation that names an impersonation target. The body
/// is probed through a clone so the caller can still read its own input.
pub(super) async fn reject_targeted_mutation(request: &Request) -> Result<Option<Response>> {
    for header in
        ["x-appwrite-impersonate-user-id", "x-appwrite-impersonate-user-email", "x-appwrite-impersonate-user-phone"]
    {
        if request.headers().get(header)?.is_some_and(|value| !value.is_empty()) {
            return Ok(Some(read_only()?));
        }
    }
    if request.url()?.query_pairs().any(|(field, value)| SELECTOR_FIELDS.contains(&field.as_ref()) && !value.is_empty())
    {
        return Ok(Some(read_only()?));
    }
    let content_type = request.headers().get("content-type")?.unwrap_or_default();
    let media = content_type.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    if matches!(media.as_str(), "application/json" | "application/x-www-form-urlencoded" | "multipart/form-data") {
        let fields = match input_fields(&mut request.clone()?, SELECTOR_FIELDS).await? {
            Ok(fields) => fields,
            Err(response) => return Ok(Some(response)),
        };
        if SELECTOR_FIELDS
            .iter()
            .any(|name| fields.get(*name).is_some_and(|value| !value.is_null() && value.as_str() != Some("")))
        {
            return Ok(Some(read_only()?));
        }
    }
    Ok(None)
}

pub(super) fn read_only() -> Result<Response> {
    http::error(403, "user_impersonation_read_only", "This account action is not allowed while impersonating a user.")
}
