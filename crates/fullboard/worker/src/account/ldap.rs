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
    auth_policy: String,
}

#[derive(Deserialize)]
struct Input {
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: String,
    duration: Option<u32>,
}

#[derive(Deserialize)]
struct Policy {
    #[serde(default)]
    duration: Option<u32>,
}

pub(super) fn matches(method: &Method, path: &str) -> bool {
    *method == Method::Post && path == "/v1/account/sessions/ldap"
}

pub(super) async fn respond(request: &mut Request, env: &Env) -> Result<Response> {
    let project = match access::require(request, env, access::Scope::SessionsWrite).await? {
        Access::Granted { project, .. } => project,
        Access::Denied(denial) => return denial.response(),
    };
    let input = match super::input::<Input>(request).await? {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    if input.username.chars().count() > 256 {
        return super::invalid_parameter("username", "Value must be a valid string and no longer than 256 chars");
    }
    if input.password.is_empty() || input.password.chars().count() > 256 {
        return super::invalid_parameter(
            "password",
            "Value must contain between 1 and 256 characters",
        );
    }
    let db = env.d1("PLATFORM")?;
    let Some(project_row) = db
        .prepare("SELECT project_metadata, auth_policy FROM platform_projects WHERE id=?1")
        .bind_refs([&D1Type::Text(&project)])?
        .first::<Project>(None)
        .await?
    else {
        return access::Denial::ProjectNotFound.response();
    };
    let metadata: Value = serde_json::from_str(&project_row.project_metadata)?;
    let policy: Policy = serde_json::from_str(&project_row.auth_policy)?;
    // The framework validates `duration` before the handler reads the directory
    // settings, so an invalid request is an argument error even when LDAP is
    // unavailable.
    if let Some(duration) = input.duration {
        let maximum = policy.duration.unwrap_or(31_536_000);
        if !(60..=31_536_000).contains(&duration) {
            return super::invalid_parameter("duration", "Value must be between 60 and 31536000");
        }
        if duration > maximum {
            return super::invalid_parameter(
                "duration",
                &format!("Session duration cannot exceed the project maximum session length of {maximum} seconds."),
            );
        }
    }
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