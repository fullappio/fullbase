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
    http, project,
    session::{ACTIVE_ACCOUNT, SessionUser},
};

/// The admin gate (`auth: [ADMIN, KEY]`): `project::GRANTED` with `?2` the credential
/// proof (`{"key": digest}` for a project key, the console session proof in admin
/// mode), `?3` the route scope and `?4` the request time.
const KEY_ACTIVE: project::GrantedAt = project::GrantedAt { proof: "?2", scopes: "json_array(?3)", now: "?4" };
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
            Access::Granted { project, session, key_digest } if !self.account => {
                match project::granted_proof(request, &project, session.as_ref(), key_digest.as_deref())? {
                    Some(digest) => Grant::Key { project, digest, scope },
                    None => return Denial::Unauthorized.response(),
                }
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

async fn list(request: &Request, env: &Env, db: &D1Database, grant: &Grant) -> Result<Response> {
    // `access::require` has already substituted an impersonation target for the
    // actor, after checking the actor's session, its `impersonator` flag and
    // MFA, and the target's blocked and password-reset state. The target has
    // no session of its own, so the active-account check cannot apply to it;
    // the target row must still be active when the list is read.
    let impersonated = matches!(grant, Grant::Owner(user) if user.impersonated_by.is_some());
    let mut bindings = grant.bindings(Date::now().as_millis());
    if impersonated {
        bindings.truncate(2);
    }
    // The reference gives every identity `read(any)` (Account/Base.php), so
    // `XList.php` resolves a cursor among all of the project's identities and
    // only the listed page is the owner's: the owner restriction is the
    // `eligible` column, which the page and the total apply and the cursor
    // lookup does not.
    let (filter, eligible) = match grant {
        Grant::Owner(_) if impersonated => (
            "EXISTS (SELECT 1 FROM platform_users t
                 JOIN platform_projects p ON p.id=t.project_id
                 WHERE t.project_id=?1 AND t.id=?2 AND t.enabled=1 AND t.password_reset_required=0
                   AND p.rest_enabled=1 AND p.account_enabled=1)"
                .to_owned(),
            "i.user_id=?2",
        ),
        Grant::Owner(_) => (format!("EXISTS ({ACTIVE_ACCOUNT})"), "i.user_id=?2"),
        Grant::Key { .. } => (KEY_ACTIVE.to_string(), "1"),
    };
    // Provider credentials are sealed per identity record. The owner and a
    // project key read them, as the reference's `credential` rules send them
    // (`Model/Identity.php:61-83`, `Response.php:680-682`): `users.read` hides
    // credentials except for a key (`app/controllers/shared/api.php:388-394`).
    // An impersonating actor gets the rule defaults. Owner decision 3 (P-02).
    let response = if impersonated {
        "json_set(i.response,'$.providerAccessToken','','$.providerRefreshToken','','$.providerIdToken','')"
    } else {
        "json_set(i.response,'$._sealed',i.credentials)"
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
                i.provider_email AS identity_email,{response} AS response,({eligible}) AS eligible
         FROM platform_identities i WHERE i.project_id=?1 AND {filter}",
    );
    let entity = if matches!(grant, Grant::Owner(_)) { "Identity" } else { "User" };
    let (total, mut identities) =
        match catalog_page::read_bound(request, db, Catalog::Identities, &source, &bindings, entity).await? {
            Page::Rows { total, documents } => (total, documents),
            Page::Rejected(response) => return Ok(response),
        };
    for identity in &mut identities {
        let Some(Value::String(envelope)) = identity.remove("_sealed") else {
            // No sealed credentials: the model's required token rules default to ''.
            for field in CREDENTIALS {
                identity.entry(field).or_insert_with(|| json!(""));
            }
            continue;
        };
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
        Grant::Key { .. } => (KEY_ACTIVE.to_string(), "''"),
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
        // Another user's identity is readable (`read(any)`) but not deletable:
        // `Delete.php` finds it and `deleteDocument` fails its authorization,
        // which the reference reports as `user_unauthorized`.
        if let Grant::Owner(user) = grant {
            let foreign = db
                .prepare("SELECT 1 AS found FROM platform_identities WHERE project_id=?1 AND id=?2 AND user_id<>?3")
                .bind_refs([&D1Type::Text(&user.project_id), &D1Type::Text(id), &D1Type::Text(&user.user_id)])?
                .first::<u8>(Some("found"))
                .await?;
            if foreign.is_some() {
                return http::error(
                    401,
                    "user_unauthorized",
                    "The current user is not authorized to perform the requested action.",
                );
            }
        }
        return http::error(
            404,
            "user_identity_not_found",
            "The identity could not be found. Please sign in with OAuth provider to create identity first.",
        );
    }
    no_content()
}
