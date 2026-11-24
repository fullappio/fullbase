use serde::Deserialize;
use serde_json::Value;
use worker::{Env, Method, Request, Response, Result, d1::D1Type};

use crate::{
    access::{self, Access},
    http,
};

#[derive(Deserialize)]
struct Project {
    project_metadata: String,
}

pub(super) fn matches(method: &Method, path: &str) -> bool {
    *method == Method::Post && path == "/v1/account/sessions/ldap"
}

pub(super) async fn respond(request: &mut Request, env: &Env) -> Result<Response> {
    let project = match access::require(request, env, access::Scope::SessionsWrite).await? {
        Access::Granted { project, .. } => project,
        Access::Denied(denial) => return denial.response(),
    };
    let metadata: Value = env
        .d1("PLATFORM")?
        .prepare("SELECT project_metadata FROM platform_projects WHERE id=?1")
        .bind_refs([&D1Type::Text(&project)])?
        .first::<Project>(None)
        .await?
        .map(|row| serde_json::from_str(&row.project_metadata))
        .transpose()?
        .unwrap_or(Value::Null);
    let ldap = &metadata["ldap"];
    let configured = ldap["hosts"].as_array().is_some_and(|hosts| !hosts.is_empty())
        && ldap["baseDn"].as_str().is_some_and(|base| !base.is_empty());
    if configured {
        // The Worker runtime has no LDAP transport. The project test route answers
        // the same explicit 501 rather than a successful bind that never happened.
        return http::error(
            501,
            "general_service_unsupported",
            "LDAP sign-in requires a directory transport, which this Worker runtime does not provide.",
        );
    }
    http::error(501, "user_auth_method_unsupported", "LDAP is not configured for this project")
}
