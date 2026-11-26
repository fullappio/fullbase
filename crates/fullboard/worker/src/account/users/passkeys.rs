use serde_json::{Value, json};
use worker::{
    Date, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{Grant, missing};
use crate::{
    account::{input_fields, invalid_parameter, iso, sessions::private_json},
    catalog_page::{self, Page},
    collections::decode_id,
    database_queries::Catalog,
    http,
    project::GrantedAt,
};

const MODEL: &str = r#"json_object('$id',id,'$createdAt',json_extract(document,'$."$createdAt"'),
     '$updatedAt',json_extract(document,'$."$updatedAt"'),'name',coalesce(json_extract(document,'$.name'),''),
     'accessedAt',coalesce(json_extract(document,'$.accessedAt'),''))"#;
/// `project::GRANTED` with `?3` the caller's credential proof, `?4` the scope
/// and `?5` the request time.
const KEY: GrantedAt = GrantedAt { proof: "?3", scopes: "json_array(?4)", now: "?5" };

// The reference exposes no admin create route: passkey registration is the
// account self-service flow under `/v1/account/passkeys`.
pub(crate) enum Operation<'a> {
    List,
    Get(&'a str),
    Update(&'a str),
    Delete(&'a str),
}

impl<'a> Operation<'a> {
    pub(super) fn lookup(method: &Method, path: &'a str) -> Option<Self> {
        if path == "passkeys" {
            return (*method == Method::Get).then_some(Self::List);
        }
        let id = path.strip_prefix("passkeys/").filter(|id| !id.is_empty() && !id.contains('/'))?;
        match method {
            Method::Get => Some(Self::Get(id)),
            Method::Patch => Some(Self::Update(id)),
            Method::Delete => Some(Self::Delete(id)),
            _ => None,
        }
    }

    pub(super) async fn respond(
        self,
        request: &mut Request,
        db: &D1Database,
        grant: &Grant,
        user: &str,
    ) -> Result<Response> {
        let (id, name) = match self {
            Self::List => (None, None),
            Self::Get(raw) | Self::Delete(raw) => {
                let Some(id) = decode_id(raw) else {
                    return invalid_parameter("passkeyId", "Value is not a valid identifier");
                };
                (Some(id), None)
            }
            Self::Update(raw) => {
                let Some(id) = decode_id(raw) else {
                    return invalid_parameter("passkeyId", "Value is not a valid identifier");
                };
                let input = match input_fields(request, &["name"]).await? {
                    Ok(input) => input,
                    Err(response) => return Ok(response),
                };
                let Some(name) = input
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|name| name.chars().count() <= 128 && !name.contains('\0'))
                else {
                    return invalid_parameter("name", "Value must be at most 128 characters");
                };
                (Some(id), Some(name.to_owned()))
            }
        };
        if !exists(db, grant, user).await? {
            return missing();
        }
        match self {
            Self::List => list(request, db, grant, user).await,
            Self::Get(_) => get(db, grant, user, id.as_deref().expect("passkey id is decoded")).await,
            Self::Update(_) => {
                update(
                    db,
                    grant,
                    user,
                    id.as_deref().expect("passkey id is decoded"),
                    name.as_deref().expect("passkey name is validated"),
                )
                .await
            }
            Self::Delete(_) => delete(db, grant, user, id.as_deref().expect("passkey id is decoded")).await,
        }
    }
}

fn bindings<'a>(grant: &'a Grant, user: &'a str) -> [D1Type<'a>; 5] {
    [
        D1Type::Text(&grant.project),
        D1Type::Text(user),
        D1Type::Text(&grant.credential),
        D1Type::Text(grant.scope),
        D1Type::Real(grant.now.parse::<i64>().unwrap_or_default() as f64),
    ]
}

async fn exists(db: &D1Database, grant: &Grant, user: &str) -> Result<bool> {
    Ok(db
        .prepare(format!(
            "SELECT 1 AS present FROM platform_users
             WHERE project_id = ?1 AND id = ?2 AND (?3 = '' OR {KEY})",
        ))
        .bind_refs(bindings(grant, user).iter())?
        .first::<u8>(Some("present"))
        .await?
        .is_some())
}

async fn list(request: &Request, db: &D1Database, grant: &Grant, user: &str) -> Result<Response> {
    let source = format!(
        "SELECT id AS cursor_key, rowid AS sequence, {MODEL} AS response, verified AS eligible
         FROM platform_passkeys WHERE project_id = ?1 AND user_id = ?2 AND (?3 = '' OR {KEY})",
    );
    match catalog_page::read_bound(request, db, Catalog::Passkeys, &source, &bindings(grant, user), "Passkey").await? {
        Page::Rows { total, documents } => private_json(&json!({"total": total, "passkeys": documents}), 200),
        Page::Rejected(response) => Ok(response),
    }
}

async fn get(db: &D1Database, grant: &Grant, user: &str, id: &str) -> Result<Response> {
    let args = bindings(grant, user);
    let response = db
        .prepare(format!(
            "SELECT {MODEL} AS response FROM platform_passkeys
             WHERE project_id = ?1 AND user_id = ?2 AND id = ?6 AND verified = 1 AND (?3 = '' OR {KEY})",
        ))
        .bind_refs(args.iter().chain([&D1Type::Text(id)]))?
        .first::<String>(Some("response"))
        .await?;
    match response {
        Some(response) => private_json(&serde_json::from_str(&response)?, 200),
        None => passkey_missing(),
    }
}

async fn update(db: &D1Database, grant: &Grant, user: &str, id: &str, name: &str) -> Result<Response> {
    let stamp = iso(Date::now().as_millis() as i64)?;
    let args = bindings(grant, user);
    let change = db
        .prepare(format!(
            r#"UPDATE platform_passkeys
               SET document = json_set(document, '$.name', ?6, '$."$updatedAt"', ?7)
               WHERE project_id = ?1 AND user_id = ?2 AND id = ?8 AND verified = 1 AND (?3 = '' OR {KEY})
               RETURNING {MODEL} AS response"#,
        ))
        .bind_refs(args.iter().chain([&D1Type::Text(name), &D1Type::Text(&stamp), &D1Type::Text(id)]))?;
    let audit = audit(db, grant, user, id, "passkey.update", &stamp)?;
    let results = db.batch(vec![change, audit]).await?;
    let Some(row) = results.first() else {
        return Err(worker::Error::RustError("missing Users passkey update result".into()));
    };
    #[derive(serde::Deserialize)]
    struct Row {
        response: String,
    }
    let Some(row) = row.results::<Row>()?.into_iter().next() else {
        return passkey_missing();
    };
    private_json(&serde_json::from_str(&row.response)?, 200)
}

async fn delete(db: &D1Database, grant: &Grant, user: &str, id: &str) -> Result<Response> {
    let stamp = iso(Date::now().as_millis() as i64)?;
    let args = bindings(grant, user);
    let remove = db
        .prepare(format!(
            "DELETE FROM platform_passkeys
             WHERE project_id = ?1 AND user_id = ?2 AND id = ?6 AND (?3 = '' OR {KEY})
             RETURNING id",
        ))
        .bind_refs(args.iter().chain([&D1Type::Text(id)]))?;
    let audit = audit(db, grant, user, id, "passkey.delete", &stamp)?;
    let results = db.batch(vec![remove, audit]).await?;
    let Some(row) = results.first() else {
        return Err(worker::Error::RustError("missing Users passkey delete result".into()));
    };
    if row.results::<Value>()?.is_empty() {
        return passkey_missing();
    }
    Ok(Response::empty()?.with_status(204))
}

fn audit(
    db: &D1Database,
    grant: &Grant,
    user: &str,
    passkey: &str,
    action: &str,
    stamp: &str,
) -> Result<worker::d1::D1PreparedStatement> {
    Ok(db
        .prepare(
            "INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
             SELECT ?1, '', '', ?4, 'user/' || ?2, json_object('$id', ?3), ?5 WHERE changes() = 1",
        )
        .bind_refs([
            &D1Type::Text(&grant.project),
            &D1Type::Text(user),
            &D1Type::Text(passkey),
            &D1Type::Text(action),
            &D1Type::Text(stamp),
        ])?)
}

fn passkey_missing() -> Result<Response> {
    http::error(404, "user_passkey_not_found", "Passkey with the requested ID could not be found on the current user.")
}
