use serde_json::{Map, Value};
use worker::{Date, Env, Method, Request, Response, Result, js_sys::Date as JsDate};

use crate::{
    access::{self, Access, Denial, Scope},
    collections::decode_id,
    http, permissions, project,
    session::SessionUser,
};

mod buckets;
mod files;
pub(crate) use files::encryption;
pub(crate) use files::upload::sanitize_svg;
mod gc;
pub(crate) mod keys;
pub(crate) mod push;
pub(crate) mod tokens;

pub use gc::collect as collect_garbage;

#[derive(Clone, Copy)]
pub(crate) enum BucketAction {
    List,
    Create,
    Get,
    Update,
    Delete,
}

#[derive(Clone, Copy)]
pub(crate) enum FileAction {
    List,
    Create,
    Get,
    Update,
    Delete,
    Download,
    View,
    Preview,
}

pub(crate) enum Route<'a> {
    Buckets(BucketAction, Option<&'a str>),
    Files(FileAction, &'a str, Option<&'a str>),
}

struct Actor {
    project: String,
    session: Option<SessionUser>,
    key: Option<String>,
    /// A console session in admin mode whose organization membership
    /// `access::require` proved through `project::GRANTED`. Like a project key it
    /// manages the project with bucket and file ACLs disabled, as in the
    /// reference (`AuthType::ADMIN`); bucket writes re-prove it in SQL.
    admin: bool,
    /// The credential proof `project::GRANTED` re-checks in a write statement.
    proof: Option<String>,
    roles: Vec<String>,
}

impl Actor {
    fn role_permissions(&self, action: &str) -> Result<String> {
        let grants = self.roles.iter().map(|role| permissions::format(action, role)).collect::<Vec<_>>();
        Ok(serde_json::to_string(&grants)?)
    }

    fn privileged(&self) -> bool {
        self.key.is_some() || self.admin
    }

    fn bypass(&self) -> &'static str {
        if self.privileged() { "1" } else { "0" }
    }

    fn user_id(&self) -> &str {
        self.session.as_ref().map_or("", |session| session.user_id.as_str())
    }
}

impl<'a> Route<'a> {
    pub fn lookup(path: &'a str, method: Method) -> Option<Self> {
        let path = path.strip_prefix("/v1/storage/buckets")?;
        if path.is_empty() {
            return match method {
                Method::Get => Some(Self::Buckets(BucketAction::List, None)),
                Method::Post => Some(Self::Buckets(BucketAction::Create, None)),
                _ => None,
            };
        }
        let parts = path.strip_prefix('/')?.split('/').collect::<Vec<_>>();
        match (method, parts.as_slice()) {
            (Method::Get, [bucket]) if !bucket.is_empty() => Some(Self::Buckets(BucketAction::Get, Some(bucket))),
            (Method::Put, [bucket]) if !bucket.is_empty() => Some(Self::Buckets(BucketAction::Update, Some(bucket))),
            (Method::Delete, [bucket]) if !bucket.is_empty() => Some(Self::Buckets(BucketAction::Delete, Some(bucket))),
            (Method::Get, [bucket, "files"]) if !bucket.is_empty() => Some(Self::Files(FileAction::List, bucket, None)),
            (Method::Post, [bucket, "files"]) if !bucket.is_empty() => {
                Some(Self::Files(FileAction::Create, bucket, None))
            }
            (Method::Get, [bucket, "files", file]) if !bucket.is_empty() && !file.is_empty() => {
                Some(Self::Files(FileAction::Get, bucket, Some(file)))
            }
            (Method::Put, [bucket, "files", file]) if !bucket.is_empty() && !file.is_empty() => {
                Some(Self::Files(FileAction::Update, bucket, Some(file)))
            }
            (Method::Delete, [bucket, "files", file]) if !bucket.is_empty() && !file.is_empty() => {
                Some(Self::Files(FileAction::Delete, bucket, Some(file)))
            }
            (Method::Get, [bucket, "files", file, "download"]) if !bucket.is_empty() && !file.is_empty() => {
                Some(Self::Files(FileAction::Download, bucket, Some(file)))
            }
            (Method::Get, [bucket, "files", file, "view"]) if !bucket.is_empty() && !file.is_empty() => {
                Some(Self::Files(FileAction::View, bucket, Some(file)))
            }
            (Method::Get, [bucket, "files", file, "preview"]) if !bucket.is_empty() && !file.is_empty() => {
                Some(Self::Files(FileAction::Preview, bucket, Some(file)))
            }
            _ => None,
        }
    }

    pub async fn respond(self, request: &mut Request, env: &Env) -> Result<Response> {
        let scope = match self {
            Self::Buckets(BucketAction::List | BucketAction::Get, _) => Scope::BucketsRead,
            Self::Buckets(_, _) => Scope::BucketsWrite,
            Self::Files(FileAction::Create | FileAction::Update | FileAction::Delete, _, _) => Scope::FilesWrite,
            Self::Files(_, _, _) => Scope::FilesRead,
        };
        let actor = match caller(request, env, scope).await? {
            Ok(actor) => actor,
            Err(denial) => return denial.response(),
        };
        match self {
            Self::Buckets(action, bucket) => {
                let decoded = bucket.and_then(decode_id);
                if bucket.is_some() && decoded.is_none() {
                    return invalid_parameter("bucketId");
                }
                buckets::respond(action, request, env, &actor, decoded.as_deref()).await
            }
            Self::Files(action, bucket, file) => {
                let Some(bucket) = decode_id(bucket) else {
                    return invalid_parameter("bucketId");
                };
                let decoded = file.and_then(decode_id);
                if file.is_some() && decoded.is_none() {
                    return invalid_parameter("fileId");
                }
                files::respond(action, request, env, &actor, &bucket, decoded.as_deref()).await
            }
        }
    }
}

async fn caller(request: &Request, env: &Env, scope: Scope) -> Result<std::result::Result<Actor, Denial>> {
    match access::require(request, env, scope).await? {
        Access::Granted { project, session, key_digest } => {
            let roles = permissions::caller_roles(session.as_ref())?;
            let proof = project::granted_proof(request, &project, session.as_ref(), key_digest.as_deref())?;
            let admin = key_digest.is_none() && proof.is_some();
            Ok(Ok(Actor { project, session, key: key_digest, admin, proof, roles }))
        }
        Access::Denied(denial) => Ok(Err(denial)),
    }
}

fn time() -> String {
    String::from(JsDate::from(Date::now()).to_iso_string())
}

fn bucket_missing() -> Result<Response> {
    http::error(404, "storage_bucket_not_found", "Storage bucket with the requested ID could not be found.")
}

fn file_missing() -> Result<Response> {
    http::error(404, "storage_file_not_found", "The requested file could not be found.")
}

fn invalid_parameter(field: &str) -> Result<Response> {
    http::error(400, "general_argument_invalid", &format!("Invalid `{field}` param."))
}

fn unsupported(message: &str) -> Result<Response> {
    http::error(501, "general_service_unsupported", message)
}

/// The reference's Storage list validators do not register the `select`
/// method for buckets or files, so a select filter is a malformed query (400
/// `general_query_invalid`), not an unported D1 method. The catalog planner
/// answers every unregistered method with 501, so the two Storage lists
/// reject `select` before they reach it.
fn select_requested(request: &Request) -> Result<bool> {
    for (key, value) in request.url()?.query_pairs() {
        if (key == "queries" || (key.starts_with("queries[") && key.ends_with(']')))
            && serde_json::from_str::<Value>(&value)
                .ok()
                .and_then(|wire| wire.get("method").and_then(Value::as_str).map(str::to_owned))
                .as_deref()
                == Some("select")
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn select_rejected() -> Result<Response> {
    http::error(400, "general_query_invalid", "Invalid query: `select` is not supported for buckets or files.")
}

fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(value) => value,
        _ => unreachable!("storage models are JSON objects"),
    }
}

enum GrantError {
    Invalid,
    Forbidden,
}

fn grants(values: &Value, actor: &Actor, allow_create: bool) -> std::result::Result<Vec<String>, GrantError> {
    let values = values.as_array().filter(|values| values.len() <= 100).ok_or(GrantError::Invalid)?;
    let mut grants = Vec::new();
    for value in values {
        let (action, role) =
            value.as_str().and_then(|value| permissions::parse(value, allow_create)).ok_or(GrantError::Invalid)?;
        if actor.key.is_none() && !actor.roles.iter().any(|owned| owned == role) {
            return Err(GrantError::Forbidden);
        }
        let actions: &[&str] = if action == "write" {
            if allow_create { &["create", "update", "delete"] } else { &["update", "delete"] }
        } else {
            &[action]
        };
        for action in actions {
            let permission = permissions::format(action, role);
            if !grants.contains(&permission) {
                grants.push(permission);
            }
        }
    }
    Ok(grants)
}

fn grant_error(error: GrantError, actor: &Actor) -> Result<Response> {
    match error {
        GrantError::Invalid => invalid_parameter("permissions"),
        GrantError::Forbidden => {
            http::error(401, "user_unauthorized", &permissions::ungranted_roles_message(&actor.roles))
        }
    }
}

fn optional_text<'a>(
    data: &'a Map<String, Value>,
    field: &str,
    min: usize,
    max: usize,
) -> std::result::Result<Option<&'a str>, ()> {
    data.get(field)
        .filter(|value| !value.is_null())
        .map(|value| value.as_str().filter(|value| (min..=max).contains(&value.chars().count())).ok_or(()))
        .transpose()
}
