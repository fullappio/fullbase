use serde::{Deserialize, Serialize};
use worker::{Date, Env, Method, Request, Response, Result, Url};

use crate::{
    access::{self, Access, Scope},
    collections::decode_id,
    databases::valid_id,
    http,
    jwt::Keys,
    origin::variable,
};

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Claims<'a> {
    project_id: &'a str,
    bucket_id: &'a str,
    file_id: &'a str,
    exp: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    iat: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    nbf: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    internal: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    disposition: Option<&'a str>,
}

pub(crate) fn signed_url(
    env: &Env,
    request: &Request,
    project: &str,
    bucket: &str,
    file: &str,
    delivery_seconds: i64,
) -> Result<String> {
    if ![project, bucket, file].iter().all(|id| valid_id(id)) {
        return Err(worker::Error::RustError("invalid file capability resource".into()));
    }
    let token = Keys::current(env)?.encode(&Claims {
        project_id: project,
        bucket_id: bucket,
        file_id: file,
        iat: Some(Date::now().as_millis() as i64 / 1000),
        exp: delivery_seconds + 15 * 24 * 60 * 60,
        nbf: None,
        internal: None,
        disposition: None,
    })?;
    let mut url = if let Some(domain) = variable(env, "_APP_DOMAIN") {
        let scheme =
            if variable(env, "_APP_OPTIONS_FORCE_HTTPS").as_deref() == Some("disabled") { "http" } else { "https" };
        Url::parse(&format!("{scheme}://{domain}/"))?
    } else {
        request.url()?
    };
    url.set_path(&format!("/v1/storage/buckets/{bucket}/files/{file}/push"));
    url.set_query(None);
    url.set_fragment(None);
    url.query_pairs_mut().append_pair("project", project).append_pair("jwt", &token);
    Ok(url.to_string())
}

pub(crate) struct Route<'a>(&'a str, &'a str);

impl<'a> Route<'a> {
    pub(crate) fn lookup(path: &'a str, method: Method) -> Option<Self> {
        if method != Method::Get {
            return None;
        }
        let path = path.strip_prefix("/v1/storage/buckets/")?.strip_suffix("/push")?;
        let (bucket, file) = path.split_once("/files/")?;
        (!bucket.is_empty() && !file.is_empty() && !bucket.contains('/') && !file.contains('/'))
            .then_some(Self(bucket, file))
    }

    pub(crate) async fn respond(self, request: &Request, env: &Env) -> Result<Response> {
        let Some(bucket) = decode_id(self.0) else { return super::invalid_parameter("bucketId") };
        let Some(file) = decode_id(self.1) else { return super::invalid_parameter("fileId") };
        let project = access::request_project(request)?;
        let url = request.url()?;
        let token = url.query_pairs().filter(|(name, _)| name == "jwt").last().map(|(_, value)| value);
        let Some(payload) = token.as_deref().and_then(|token| Keys::accepted(env).verify(token, 2048)) else {
            return unauthorized();
        };
        let Ok(claims) = serde_json::from_slice::<Claims<'_>>(&payload) else { return unauthorized() };
        let now = Date::now().as_millis() as i64 / 1000;
        if (claims.project_id, claims.bucket_id, claims.file_id) != (project.as_str(), &bucket, &file)
            || claims.exp <= now
            || claims.nbf.is_some_and(|nbf| nbf > now)
            || claims.iat.is_some_and(|iat| iat > now)
        {
            return unauthorized();
        }
        let privileged = match access::require_project(request, env, Scope::Public, &project).await? {
            Access::Granted { key_digest, .. } => key_digest.is_some(),
            Access::Denied(denial) => return denial.response(),
        };
        let storage_project = if claims.internal == Some(true) { "console" } else { &project };
        super::files::push(
            request,
            env,
            storage_project,
            &bucket,
            &file,
            privileged,
            claims.disposition == Some("attachment"),
        )
        .await
    }
}

fn unauthorized() -> Result<Response> {
    http::error(401, "user_unauthorized", "The current user is not authorized to perform the requested action.")
}
