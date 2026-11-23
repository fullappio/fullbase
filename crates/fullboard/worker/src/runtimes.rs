use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::json;
use worker::{Env, Request, Response, Result};

use crate::{account::invalid_parameter, http, origin};

#[derive(Deserialize, Serialize)]
struct Runtime {
    #[serde(rename = "$id")]
    id: String,
    key: String,
    name: String,
    version: String,
    base: String,
    image: String,
    logo: String,
    supports: Vec<String>,
}

const DESCRIPTORS: &str = include_str!("../../runtime_catalog.jsonl");
static CATALOG: LazyLock<Vec<Runtime>> = LazyLock::new(|| {
    DESCRIPTORS.lines().map(|line| serde_json::from_str(line).expect("valid pinned runtime descriptor")).collect()
});

pub(crate) fn contains(id: &str) -> bool {
    describe(id).is_some()
}

pub(crate) fn describe(id: &str) -> Option<(&'static str, &'static str)> {
    CATALOG.iter().find(|runtime| runtime.id == id).map(|runtime| (runtime.name.as_str(), runtime.version.as_str()))
}

pub(crate) fn include_total(request: &Request) -> Result<Option<bool>> {
    let total =
        request.url()?.query_pairs().filter(|(key, _)| key == "total").last().map(|(_, value)| value.into_owned());
    Ok(match total.as_deref() {
        None | Some("true" | "1") => Some(true),
        Some("false" | "0") => Some(false),
        _ => None,
    })
}

pub(crate) fn list(request: &Request, env: &Env) -> Result<Response> {
    let Some(include_total) = include_total(request)? else {
        return invalid_parameter("total", "Value must be a valid boolean");
    };
    let architecture = origin::variable(env, "APP_RUNTIME_ARCH").unwrap_or_else(|| "x86".to_owned());
    let allowlist = origin::variable(env, "_APP_FUNCTIONS_RUNTIMES").unwrap_or_default();
    let allowed: Vec<_> = allowlist.split(',').filter(|id| !id.is_empty() && *id != "0").collect();
    let runtimes: Vec<_> = CATALOG
        .iter()
        .filter(|runtime| {
            runtime.supports.contains(&architecture) && (allowed.is_empty() || allowed.contains(&runtime.id.as_str()))
        })
        .collect();
    let total = if include_total { runtimes.len() } else { 0 };
    http::json_response(&json!({"total":total,"runtimes":runtimes}))
}
