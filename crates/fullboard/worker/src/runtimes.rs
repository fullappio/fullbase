use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::json;
use worker::{Env, Request, Response, Result};

use crate::{account::invalid_parameter, compute_runtime::catalog, http};

/// The response model exposes exactly these eight fields. Reference metadata the
/// model drops (`startCommand`, `services`, `deprecated`) is intentionally not
/// added here, while every reference version -- including deprecated and
/// sites-only entries -- stays in the catalog because `Runtimes::getAll()`
/// includes them by default.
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

/// Runtime name and version are architecture-independent, so an executor that
/// cannot run this runtime still receives the reference metadata instead of an
/// empty profile.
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

/// `GET /v1/functions/runtimes`. The profile and the installed allowlist come
/// from [`catalog`], the same source writes and execution validate against, so
/// the list can never advertise a runtime the other paths refuse.
pub(crate) fn list(request: &Request, env: &Env) -> Result<Response> {
    let Some(include_total) = include_total(request)? else {
        return invalid_parameter("total", "Value must be a valid boolean");
    };
    let profile = catalog::architecture(env);
    let allowed = catalog::allowlist(env, "_APP_FUNCTIONS_RUNTIMES");
    let runtimes: Vec<_> = CATALOG
        .iter()
        .filter(|runtime| {
            runtime.supports.contains(&profile) && (allowed.is_empty() || allowed.contains(&runtime.id))
        })
        .collect();
    let total = if include_total { runtimes.len() } else { 0 };
    http::json_response(&json!({"total":total,"runtimes":runtimes}))
}
