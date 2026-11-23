mod writes;

use serde_json::Value;
use worker::{
    Env, Method, Request, Response, Result,
    d1::{D1Database, D1Type},
};

use crate::{
    access::Scope, account::invalid_parameter, catalog_page, collections::decode_id, database_queries::Catalog, http,
};

use super::{Grant, json_response, page};

#[derive(Clone, Copy)]
pub(crate) enum Route<'a> {
    List(&'a str),
    Get(&'a str, &'a str),
    Create(&'a str),
    Update(&'a str, &'a str),
    Delete(&'a str, &'a str),
    RegisterPush,
    UpdatePush(&'a str),
    DeletePush(&'a str),
}

impl<'a> Route<'a> {
    pub(crate) fn lookup(method: &Method, path: &'a str) -> Option<Self> {
        if *method == Method::Post && path == "/v1/account/targets/push" {
            return Some(Self::RegisterPush);
        }
        if let Some(id) = path
            .strip_prefix("/v1/account/targets/")
            .and_then(|path| path.strip_suffix("/push"))
            .filter(|id| !id.is_empty() && !id.contains('/'))
        {
            return match method {
                Method::Put => Some(Self::UpdatePush(id)),
                Method::Delete => Some(Self::DeletePush(id)),
                _ => None,
            };
        }
        let (user, tail) = path.strip_prefix("/v1/users/")?.split_once('/')?;
        if user.is_empty() {
            return None;
        }
        if tail == "targets" {
            return match method {
                Method::Get => Some(Self::List(user)),
                Method::Post => Some(Self::Create(user)),
                _ => None,
            };
        }
        let id = tail.strip_prefix("targets/").filter(|id| !id.is_empty() && !id.contains('/'))?;
        match method {
            Method::Get => Some(Self::Get(user, id)),
            Method::Patch => Some(Self::Update(user, id)),
            Method::Delete => Some(Self::Delete(user, id)),
            _ => None,
        }
    }

    pub(crate) async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        let (scope, routed_user, target) = match self {
            Self::List(user) => (Scope::UsersRead, Some(user), None),
            Self::Get(user, target) => (Scope::UsersRead, Some(user), Some(target)),
            Self::Create(user) => (Scope::UsersWrite, Some(user), None),
            Self::Update(user, target) | Self::Delete(user, target) => (Scope::UsersWrite, Some(user), Some(target)),
            Self::RegisterPush => (Scope::TargetsWrite, None, None),
            Self::UpdatePush(target) | Self::DeletePush(target) => (Scope::TargetsWrite, None, Some(target)),
        };
        let db = env.d1("PLATFORM")?;
        let grant = match Grant::authenticate(request, env, &db, scope).await? {
            Ok(grant) => grant,
            Err(denial) => return denial.response(),
        };
        let user_id = if let Some(user) = routed_user {
            let Some(id) = decode_id(user) else { return invalid_parameter("userId", "Value must be a valid UID") };
            id
        } else {
            std::borrow::Cow::Borrowed(&*grant.actor)
        };
        let target = match target {
            Some(id) => {
                let Some(id) = decode_id(id) else { return invalid_parameter("targetId", "Value must be a valid UID") };
                Some(id)
            }
            None => None,
        };
        match self {
            Self::List(_) | Self::Get(..) => read(request, &db, &grant, &user_id, target.as_deref()).await,
            _ => writes::write(self, request, &db, &grant, &user_id, target.as_deref()).await,
        }
    }
}

async fn read(request: &Request, db: &D1Database, grant: &Grant, user: &str, target: Option<&str>) -> Result<Response> {
    let gate = grant.gate();
    let args = grant.bindings();
    let owner = D1Type::Text(user);
    let exists = db
        .prepare(format!(
            "SELECT 1 AS present FROM platform_users WHERE project_id=?1 AND id=?4 AND ?3 IS NOT NULL AND ({gate})"
        ))
        .bind_refs(args.iter().chain([&owner]))?
        .first::<i32>(Some("present"))
        .await?;
    if exists.is_none() {
        return user_missing();
    }
    let source = format!(
        "SELECT id AS cursor_key,sequence,user_id,provider_type,provider_id,identifier,response,1 AS eligible
         FROM platform_messaging_targets WHERE project_id=?1 AND user_id=?4 AND ?3 IS NOT NULL AND ({gate})"
    );
    if let Some(target) = target {
        let stored = db
            .prepare(format!("SELECT response FROM ({source}) WHERE cursor_key=?5"))
            .bind_refs(args.iter().chain([&owner, &D1Type::Text(target)]))?
            .first::<String>(Some("response"))
            .await?;
        let Some(response) = stored else { return target_missing() };
        return json_response(&serde_json::from_str::<Value>(&response)?, 200);
    }
    let args: Vec<_> = args.into_iter().chain([owner]).collect();
    page(catalog_page::read_bound(request, db, Catalog::Targets, &source, &args, "Target").await?, "targets")
}

fn user_missing() -> Result<Response> {
    http::error(404, "user_not_found", "User with the requested ID could not be found.")
}

fn target_missing() -> Result<Response> {
    http::error(404, "user_target_not_found", "The target could not be found.")
}

pub(crate) async fn prune_expired(env: &Env) -> Result<()> {
    env.d1("PLATFORM")?
        .prepare(
            r#"WITH affected AS MATERIALIZED (
            SELECT u.rowid FROM platform_users u
            WHERE EXISTS (SELECT 1 FROM json_each(u.account_profile,'$.targets') entry
                          WHERE entry.type='object' AND json_extract(entry.value,'$.expired')=1)
            ORDER BY u.rowid LIMIT 100
        )
        UPDATE platform_users
        SET account_profile=json_set(account_profile,'$.targets',json((
            SELECT json_group_array(json(kept.value)) FROM (
                SELECT entry.value FROM json_each(platform_users.account_profile,'$.targets') entry
                WHERE entry.type='object' AND coalesce(json_extract(entry.value,'$.expired'),0)<>1
                ORDER BY CAST(entry.key AS INTEGER)
            ) kept
        )))
        WHERE rowid IN (SELECT rowid FROM affected)"#,
        )
        .run()
        .await?;
    Ok(())
}
