use serde::Deserialize;
use serde_json::{Value, json};
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{invalid_parameter, iso, lifecycle, sessions::private_json, users::no_content};
use crate::{
    access::{self, Access, Denial, Scope},
    auth_secrets,
    catalog_page::{self, Page},
    collections::decode_id,
    database_queries::Catalog,
    http,
    session::{ACTIVE_ACCOUNT, SessionUser},
};

const KEY_ACTIVE: &str = "SELECT 1 FROM platform_project_keys k JOIN json_each(k.scopes) s
    WHERE k.project_id=?1 AND k.secret_digest=?2 AND s.value=?3
      AND (k.expires_at_ms IS NULL OR k.expires_at_ms>=?4)";
const CREDENTIALS: [&str; 3] = ["providerAccessToken", "providerRefreshToken", "providerIdToken"];
pub(crate) const OWNED_TABLES: [&str; 2] = ["platform_identities", "platform_legacy_identity_emails"];

pub(crate) struct Route<'a> {
    account: bool,
    id: Option<&'a str>,
}

enum Grant {
    Owner(SessionUser),
    Key { project: String, digest: String, scope: Scope },
}

impl Grant {
    fn bindings(&self, now: u64) -> Vec<D1Type<'_>> {
        match self {
            Self::Owner(user) => user.active_bindings(now).into(),
            Self::Key { project, digest, scope } => vec![
                D1Type::Text(project),
                D1Type::Text(digest),
                D1Type::Text(scope.names()[0]),
                D1Type::Real(now as f64),
            ],
        }
    }

    fn project(&self) -> &str {
        match self {
            Self::Owner(user) => &user.project_id,
            Self::Key { project, .. } => project,
        }
    }
}

impl<'a> Route<'a> {
    pub fn lookup(method: &Method, path: &'a str) -> Option<Self> {
        let (account, tail) = if let Some(tail) = path.strip_prefix("/v1/account/identities") {
            (true, tail)
        } else {
            (false, path.strip_prefix("/v1/users/identities")?)
        };
        let id = match method {
            Method::Get if tail.is_empty() => None,
            Method::Delete => Some(tail.strip_prefix('/').filter(|value| !value.is_empty() && !value.contains('/'))?),
            _ => return None,
        };
        Some(Self { account, id })
    }

    pub async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        let scope = match (self.account, self.id) {
            (true, _) => Scope::Account,
            (false, None) => Scope::UsersRead,
            (false, Some(_)) => Scope::UsersWrite,
        };
        let grant = match access::require(request, env, scope).await? {
            Access::Granted { session: Some(user), .. } if self.account => Grant::Owner(user),
            Access::Granted { project, key_digest: Some(digest), .. } if !self.account => {
                Grant::Key { project, digest, scope }
            }
            Access::Granted { .. } => return Denial::Unauthorized.response(),
            Access::Denied(denial) => return denial.response(),
        };
        let db = env.d1("PLATFORM")?;
        if let Some(raw) = self.id {
            if self.account
                && let Some(response) = lifecycle::reject_targeted_mutation(request).await?
            {
                return Ok(response);
            }
            let Some(id) = decode_id(raw) else {
                return invalid_parameter("identityId", "Value is not a valid identifier");
            };
            delete(&db, &grant, &id).await
        } else {
            list(request, env, &db, &grant).await
        }
    }
}

#[derive(Deserialize)]
struct Target {
    id: String,
    enabled: u8,
    password_reset_required: u8,
}

async fn target(request: &Request, db: &D1Database, user: &SessionUser) -> Result<Option<Target>> {
    if serde_json::from_str::<Value>(&user.account_profile)?["impersonator"] != true {
        return Ok(None);
    }
    let url = request.url()?;
    for (header, params, attribute) in [
        ("x-appwrite-impersonate-user-id", ["impersonateuserid", "impersonateUserId"], "id"),
        ("x-appwrite-impersonate-user-email", ["impersonateemail", "impersonateEmail"], "email"),
        (
            "x-appwrite-impersonate-user-phone",
            ["impersonatephone", "impersonatePhone"],
            "json_extract(account_profile,'$.phone')",
        ),
    ] {
        let query = || {
            params.iter().find_map(|param| {
                url.query_pairs()
                    .filter(|(key, value)| *param == key && !value.is_empty())
                    .last()
                    .map(|(_, value)| value.into_owned())
            })
        };
        let Some(value) = request.headers().get(header)?.or_else(query).filter(|value| !value.is_empty()) else {
            continue;
        };
        let value = if attribute == "email" { value.to_ascii_lowercase() } else { value };
        return db.prepare(format!(
            "SELECT id,enabled,password_reset_required FROM platform_users WHERE project_id=?1 AND {attribute}=?2 LIMIT 1",
        )).bind_refs([&D1Type::Text(&user.project_id), &D1Type::Text(&value)])?.first::<Target>(None).await;
    }
    Ok(None)
}

async fn list(request: &Request, env: &Env, db: &D1Database, grant: &Grant) -> Result<Response> {
    let selected = match grant {
        Grant::Owner(user) => target(request, db, user).await?,
        Grant::Key { .. } => None,
    };
    let mut bindings = grant.bindings(Date::now().as_millis());
    let filter = match (grant, &selected) {
        (Grant::Owner(user), Some(target)) => {
            if !user.has_session() {
                return Denial::MoreFactorsRequired.response();
            }
            if target.enabled == 0 {
                return Denial::Blocked.response();
            }
            if target.password_reset_required != 0 {
                return Denial::PasswordResetRequired.response();
            }
            bindings.push(D1Type::Text(&target.id));
            format!(
                "i.user_id=?7 AND EXISTS ({ACTIVE_ACCOUNT})
                 AND EXISTS (SELECT 1 FROM platform_users WHERE project_id=?1 AND id=?2
                    AND json_extract(account_profile,'$.impersonator')=1)
                 AND EXISTS (SELECT 1 FROM platform_users WHERE project_id=?1 AND id=?7
                    AND enabled=1 AND password_reset_required=0)"
            )
        }
        (Grant::Owner(_), None) => format!("i.user_id=?2 AND EXISTS ({ACTIVE_ACCOUNT})"),
        (Grant::Key { .. }, _) => format!("EXISTS ({KEY_ACTIVE})"),
    };
    // Privacy finding P-02: provider credentials are sealed per identity record.
    // Only the owning account session may decrypt them. An admin key gets the
    // identity shape with empty token fields; the reference scope for third-party
    // tokens is account ownership, never a project key such as users.read.
    let response = match (grant, selected.is_some()) {
        (Grant::Owner(_), false) => "json_set(i.response,'$._sealed',i.credentials)",
        (Grant::Owner(_), true) => "i.response",
        (Grant::Key { .. }, _) => {
            "json_set(i.response,'$.providerAccessToken','','$.providerRefreshToken','','$.providerIdToken','')"
        }
    };
    // The row columns are authoritative for the identity contract; a stored
    // response imported before those fields existed must not hide them.
    let response = format!(
        r#"json_set({response},'$."$id"',i.id,'$.userId',i.user_id,'$.provider',i.provider,
         '$.providerUid',i.provider_uid,'$.providerEmail',coalesce(i.provider_email,''))"#
    );
    let source = format!(
        "SELECT i.id AS cursor_key,coalesce(i.source_sequence,i.rowid) AS sequence,
                i.user_id AS identity_owner,i.provider AS identity_provider,i.provider_uid AS identity_uid,
                i.provider_email AS identity_email,{response} AS response,1 AS eligible
         FROM platform_identities i WHERE i.project_id=?1 AND {filter}",
    );
    let entity = if matches!(grant, Grant::Owner(_)) { "Identity" } else { "User" };
    let (total, mut identities) =
        match catalog_page::read_bound(request, db, Catalog::Identities, &source, &bindings, entity).await? {
            Page::Rows { total, documents } => (total, documents),
            Page::Rejected(response) => return Ok(response),
        };
    for identity in &mut identities {
        let Some(Value::String(envelope)) = identity.remove("_sealed") else { continue };
        let user = identity["userId"].as_str().unwrap_or_default();
        let id = identity["$id"].as_str().unwrap_or_default();
        let clear = auth_secrets::open(env, grant.project(), user, "identity", id, &envelope)?;
        let credentials: Value = serde_json::from_str(&clear)?;
        for field in CREDENTIALS {
            identity.insert(field.to_owned(), json!(credentials[field].as_str().unwrap_or_default()));
        }
    }
    private_json(&json!({"total":total,"identities":identities}), 200)
}

async fn delete(db: &D1Database, grant: &Grant, id: &str) -> Result<Response> {
    let (filter, actor) = match grant {
        Grant::Owner(_) => (format!("user_id=?2 AND EXISTS ({ACTIVE_ACCOUNT})"), "?2"),
        Grant::Key { .. } => (format!("EXISTS ({KEY_ACTIVE})"), "''"),
    };
    let now = Date::now().as_millis();
    let mut bindings = grant.bindings(now);
    bindings.push(D1Type::Text(id));
    let identity = bindings.len();
    let at = identity + 1;
    let condition = format!("project_id=?1 AND id=?{identity} AND {filter}");
    let audit = db
        .prepare(format!(
            "INSERT INTO platform_outbox(project_id,actor_id,event,audit_event,audit_resource,payload,created_at)
         SELECT project_id,{actor},'users.'||user_id||'.identities.'||id||'.delete','identity.delete',
            'identity/'||id,response,?{at} FROM platform_identities WHERE {condition}"
        ))
        .bind_refs(bindings.iter().chain([&D1Type::Text(&iso(now as i64)?)]))?;
    let remove = db
        .prepare(format!("DELETE FROM platform_identities WHERE {condition} RETURNING id"))
        .bind_refs(bindings.iter())?;
    let results = db.batch(vec![audit, remove]).await?;
    let [_, result] = results.as_slice() else {
        return Err(worker::Error::RustError("missing identity deletion result".into()));
    };
    if result.results::<Value>()?.is_empty() {
        return http::error(
            404,
            "user_identity_not_found",
            "The identity could not be found. Please sign in with OAuth provider to create identity first.",
        );
    }
    no_content()
}
