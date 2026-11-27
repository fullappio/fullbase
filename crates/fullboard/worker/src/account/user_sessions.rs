use serde::Deserialize;
use serde_json::{Value, json};
use worker::{
    Date, Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use super::{authenticate::country_code, invalid_parameter, iso, policy, sessions, users::no_content};
use crate::{
    access::{self, Access, Denial, Scope},
    collections::decode_id,
    http, identifiers, project, session,
};

/// The admin gate of every statement: `project::GRANTED` with `?3` the credential
/// proof (`{"key": digest}` for a project key, the console session proof in admin
/// mode), `?5`/`?6` the route's two scopes and `?4` the request time.
const KEY: project::GrantedAt = project::GrantedAt { proof: "?3", scopes: "json_array(?5, ?6)", now: "?4" };

enum Operation<'a> {
    Create,
    List,
    Delete(Option<&'a str>),
}

pub(crate) struct Route<'a> {
    user: &'a str,
    operation: Operation<'a>,
}

struct Grant<'a> {
    project: &'a str,
    user: &'a str,
    key: &'a str,
    names: &'static [&'static str],
}

impl Grant<'_> {
    fn bindings(&self, now: u64) -> [D1Type<'_>; 6] {
        [
            D1Type::Text(self.project),
            D1Type::Text(self.user),
            D1Type::Text(self.key),
            D1Type::Real(now as f64),
            D1Type::Text(self.names[0]),
            D1Type::Text(self.names[1]),
        ]
    }
}

#[derive(Deserialize)]
struct UserRow {
    profile: String,
    policy: String,
}

impl<'a> Route<'a> {
    pub fn lookup(method: &Method, path: &'a str) -> Option<Self> {
        let (user, rest) = path.strip_prefix("/v1/users/")?.split_once('/')?;
        let operation = match (method, rest) {
            (Method::Post, "sessions") => Operation::Create,
            (Method::Get, "sessions") => Operation::List,
            (Method::Delete, "sessions") => Operation::Delete(None),
            (Method::Delete, tail) => {
                let id = tail.strip_prefix("sessions/").filter(|id| !id.is_empty() && !id.contains('/'))?;
                Operation::Delete(Some(id))
            }
            _ => return None,
        };
        (!user.is_empty()).then_some(Self { user, operation })
    }

    pub async fn respond(self, request: &Request, env: &Env) -> Result<Response> {
        let scope =
            if matches!(self.operation, Operation::List) { Scope::UserSessionsRead } else { Scope::UserSessionsWrite };
        // A project key, or a console member in admin mode (the Console's user
        // page), like every other admin Users route.
        let (project, key) = match access::require(request, env, scope).await? {
            Access::Granted { project, session, key_digest } => {
                match project::granted_proof(request, &project, session.as_ref(), key_digest.as_deref())? {
                    Some(proof) => (project, proof),
                    None => return Denial::Unauthorized.response(),
                }
            }
            Access::Denied(denial) => return denial.response(),
        };
        let Some(user) = decode_id(self.user) else {
            return invalid_parameter("userId", "Value is not a valid identifier");
        };
        let grant = Grant { project: &project, user: &user, key: &key, names: scope.names() };
        let db = env.d1("PLATFORM")?;
        let row = db
            .prepare(format!(
                "SELECT u.account_profile AS profile, p.auth_policy AS policy
                 FROM platform_users u JOIN platform_projects p ON p.id = u.project_id
                 WHERE u.project_id = ?1 AND u.id = ?2 AND {KEY}",
            ))
            .bind_refs(grant.bindings(Date::now().as_millis()).iter())?
            .first::<UserRow>(None)
            .await?;
        let Some(row) = row else {
            return http::error(404, "user_not_found", "User with the requested ID could not be found.");
        };
        match self.operation {
            Operation::Create => create(request, env, &db, &grant, &row).await,
            Operation::List => list(request, env, &db, &grant).await,
            Operation::Delete(id) => {
                let id = match id.map(decode_id) {
                    Some(None) => return invalid_parameter("sessionId", "Value is not a valid identifier"),
                    Some(Some(id)) => Some(id),
                    None => None,
                };
                delete(&db, &grant, id.as_deref()).await
            }
        }
    }
}

async fn create(request: &Request, env: &Env, db: &D1Database, grant: &Grant<'_>, row: &UserRow) -> Result<Response> {
    let settings: policy::Policy = serde_json::from_str(&row.policy)?;
    let profile: Value = serde_json::from_str(&row.profile)?;
    let now = Date::now().as_millis();
    let stamp = iso(now as i64)?;
    let expires = now as i64 + i64::from(settings.duration()) * 1000;
    let id = identifiers::unique()?;
    let secret = identifiers::random_hex::<128>()?;
    let digest = session::digest(&secret);
    let locale = env.var("APP_LOCALE")?.to_string();
    let model = sessions::render(
        request,
        &locale,
        grant.user,
        profile["name"].as_str().unwrap_or_default(),
        serde_json::from_value(json!({
            "$id": id, "$createdAt": stamp, "$updatedAt": stamp, "expire": iso(expires)?,
            "provider": "server", "factors": ["server"], "ip": policy::client_ip(request)?,
            "countryCode": country_code(request),
        }))?,
        false,
    )?;
    let mut event_model = model.clone();
    event_model.as_object_mut().expect("session model is an object").remove("secret");
    let data = event_model.to_string();
    let insert = db.prepare(format!(
        "INSERT INTO platform_sessions (project_id, user_id, id, secret_digest, created_at_ms, expires_at_ms, factors, response)
         SELECT u.project_id, u.id, ?7, ?8, ?4, ?9, 1, ?10
         FROM platform_users u JOIN platform_projects p ON p.id = u.project_id
         WHERE u.project_id = ?1 AND u.id = ?2 AND p.auth_policy = ?11 AND {KEY} RETURNING id",
    )).bind_refs(grant.bindings(now).iter().chain([
        &D1Type::Text(&id), &D1Type::Text(&digest), &D1Type::Real(expires as f64),
        &D1Type::Text(&data), &D1Type::Text(&row.policy),
    ]))?;
    let event = db.prepare(
        "INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
         SELECT ?1, '', 'users.' || ?2 || '.sessions.' || ?3 || '.create', 'session.create', 'user/' || ?2, ?4, ?5
         WHERE EXISTS (SELECT 1 FROM platform_sessions WHERE project_id = ?1 AND user_id = ?2 AND id = ?3)",
    ).bind_refs([
        &D1Type::Text(grant.project), &D1Type::Text(grant.user), &D1Type::Text(&id),
        &D1Type::Text(&data), &D1Type::Text(&stamp),
    ])?;
    let result = db.batch(vec![insert, event]).await?;
    if result[0].results::<Value>()?.is_empty() {
        return Denial::Unauthorized.response();
    }
    // The reference returns `Store::encode()` of `{id: userId, secret}`
    // (Users/Http/Users/Sessions/Create.php), the same credential a client
    // presents as `a_session_<project>` or `X-Appwrite-Session`.
    let mut model = model;
    model["secret"] = json!(session::encode(grant.user, secret)?);
    sessions::private_json(&model, 201)
}

async fn list(request: &Request, env: &Env, db: &D1Database, grant: &Grant<'_>) -> Result<Response> {
    let total = match sessions::query_boolean(request, "total")? {
        Ok(total) => total.unwrap_or(true),
        Err(response) => return Ok(response),
    };
    let rows = db
        .prepare(format!(
            "SELECT s.id, s.created_at_ms, s.expires_at_ms, s.response, s.provider_credentials, s.secret_digest,
                coalesce(json_extract(u.account_profile, '$.name'), '') AS user_name
         FROM platform_sessions s JOIN platform_users u ON (u.project_id, u.id) = (s.project_id, s.user_id)
         WHERE s.project_id = ?1 AND s.user_id = ?2 AND {KEY}
         ORDER BY s.created_at_ms, s.rowid",
        ))
        .bind_refs(grant.bindings(Date::now().as_millis()).iter())?
        .all()
        .await?
        .results::<sessions::StoredSession>()?;
    let locale = env.var("APP_LOCALE")?.to_string();
    let count = if total { rows.len() } else { 0 };
    let sessions = rows
        .into_iter()
        // A key reads the provider tokens, as the reference's `credential`
        // rules send them outside impersonation (`Response.php:680-682`,
        // `app/controllers/shared/api.php:388-394`; owner decision 3, P-02), and
        // the stored secret, which the `sensitive` rule shows to a key
        // (`Model/Session.php:186-193`, `Response.php:669-677`): `XList.php:62`
        // lists the user's stored session documents, whose `secret` is the hash.
        .map(|mut row| {
            let digest = row.secret_digest.take();
            let mut model = sessions::render_with_provider_credentials(
                request,
                env,
                &locale,
                grant.project,
                grant.user,
                None,
                row,
            )?;
            if let Some(digest) = digest {
                model["secret"] = json!(digest);
            }
            Ok(model)
        })
        .collect::<Result<Vec<_>>>()?;
    sessions::private_json(&json!({"total": count, "sessions": sessions}), 200)
}

async fn delete(db: &D1Database, grant: &Grant<'_>, id: Option<&str>) -> Result<Response> {
    let now = Date::now().as_millis();
    let args = grant.bindings(now).into_iter().chain([id.map_or(D1Type::Null, D1Type::Text)]).collect::<Vec<_>>();
    let event = db.prepare(format!(
        r#"INSERT INTO platform_outbox (project_id, actor_id, event, audit_event, audit_resource, payload, created_at)
           SELECT ?1, '', 'users.' || ?2 || '.sessions' || iif(?7 IS NULL, '', '.' || ?7) || '.delete',
               'session.delete', 'user/' || ?2,
               CASE WHEN ?7 IS NULL THEN json_remove(u.account_profile, '$.targets') ELSE
                   json_set(json_remove(s.response, '$.secret', '$.providerAccessToken', '$.providerRefreshToken',
                                        '$.providerIdToken'),
                       '$."$id"', s.id, '$.userId', ?2, '$.userName', coalesce(json_extract(u.account_profile,'$.name'), ''))
               END, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
           FROM platform_users u LEFT JOIN platform_sessions s ON (u.project_id, u.id, ?7) = (s.project_id, s.user_id, s.id)
           WHERE u.project_id = ?1 AND u.id = ?2 AND (?7 IS NULL OR s.id IS NOT NULL) AND {KEY}"#,
    )).bind_refs(args.iter())?;
    let remove = db.prepare(format!(
        "DELETE FROM platform_sessions WHERE project_id = ?1 AND user_id = ?2 AND (?7 IS NULL OR id = ?7) AND {KEY} RETURNING id",
    )).bind_refs(args.iter())?;
    let results = db.batch(vec![event, remove]).await?;
    if id.is_some() && results[1].results::<Value>()?.is_empty() {
        return sessions::missing();
    }
    no_content()
}
