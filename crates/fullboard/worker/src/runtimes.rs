use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::json;
use worker::{Env, Request, Response, Result};

use crate::{account::invalid_parameter, http, origin};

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

/// Answers the reference `WhiteList(array_keys(Config::getParam('runtimes')))`
/// membership used by function and site writes.
pub(crate) fn contains(id: &str) -> bool {
    describe(id).is_some()
}

/// Runtime name and version are architecture-independent, so an executor that
/// cannot run this runtime still receives the reference metadata instead of an
/// empty profile.
pub(crate) fn describe(id: &str) -> Option<(&'static str, &'static str)> {
    CATALOG.iter().find(|runtime| runtime.id == id).map(|runtime| (runtime.name.as_str(), runtime.version.as_str()))
}

/// Mirrors `System::getArchEnum()`: the reference reduces `php_uname('m')` to
/// these four values before filtering `supports`. Accepting the host spellings
/// here keeps an `APP_RUNTIME_ARCH` set from `uname -m` equivalent to the
/// reference instead of silently producing an empty catalog.
fn architecture(env: &Env) -> String {
    let profile = origin::variable(env, "APP_RUNTIME_ARCH").unwrap_or_default().trim().to_ascii_lowercase();
    let architecture = if profile.is_empty() {
        "x86"
    } else if profile.contains("x86") || profile.contains("i386") || profile.contains("i686") {
        "x86"
    } else if profile.contains("arm64") || profile.contains("aarch64") {
        "arm64"
    } else if profile.contains("armv7") {
        "armv7"
    } else if profile.contains("armv8") {
        "armv8"
    } else {
        return profile;
    };
    architecture.to_owned()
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
    let profile = architecture(env);
    let allowlist = origin::variable(env, "_APP_FUNCTIONS_RUNTIMES").unwrap_or_default();
    let allowed: Vec<_> = allowlist.split(',').filter(|id| !id.is_empty() && *id != "0").collect();
    let runtimes: Vec<_> = CATALOG
        .iter()
        .filter(|runtime| {
            runtime.supports.contains(&profile) && (allowed.is_empty() || allowed.contains(&runtime.id.as_str()))
        })
        .collect();
    let total = if include_total { runtimes.len() } else { 0 };
    http::json_response(&json!({"total":total,"runtimes":runtimes}))
}
