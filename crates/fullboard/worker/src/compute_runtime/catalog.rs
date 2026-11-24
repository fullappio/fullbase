use std::sync::LazyLock;

use serde::Deserialize;
use worker::Env;

use crate::origin;

/// The pinned `appwrite/php-runtimes` descriptors, in declaration order. The
/// reference boots `Config::getParam('runtimes')` from this list after reducing
/// the host architecture, so writes and execution must see the same subset as
/// `/v1/functions/runtimes` and `/v1/sites/frameworks`.
#[derive(Deserialize)]
struct Runtime {
    #[serde(rename = "$id")]
    id: String,
    key: String,
    version: String,
    supports: Vec<String>,
}

static CATALOG: LazyLock<Vec<Runtime>> = LazyLock::new(|| {
    include_str!("../../../runtime_catalog.jsonl")
        .lines()
        .map(|line| serde_json::from_str(line).expect("valid pinned runtime descriptor"))
        .collect()
});

/// Mirrors `System::getArchEnum()`: the reference reduces `php_uname('m')` to
/// x86, arm64, armv7 or armv8 before filtering `supports`.
pub(crate) fn architecture(env: &Env) -> String {
    let profile = origin::variable(env, "APP_RUNTIME_ARCH").unwrap_or_default().trim().to_ascii_lowercase();
    if profile.is_empty() {
        "x86".to_owned()
    } else if profile.contains("x86") || profile.contains("i386") || profile.contains("i686") {
        "x86".to_owned()
    } else if profile.contains("arm64") || profile.contains("aarch64") {
        "arm64".to_owned()
    } else if profile.contains("armv7") {
        "armv7".to_owned()
    } else if profile.contains("armv8") {
        "armv8".to_owned()
    } else {
        profile
    }
}

/// A runtime the boot config exposes on this host architecture.
pub(crate) fn supported(env: &Env, id: &str) -> bool {
    let profile = architecture(env);
    CATALOG.iter().any(|runtime| runtime.id == id && runtime.supports.contains(&profile))
}

/// The installed allowlist for a runtime family. An empty list exposes the
/// whole architecture profile, like the reference `_APP_*_RUNTIMES` boot value.
pub(crate) fn allowlist(env: &Env, setting: &str) -> Vec<String> {
    origin::variable(env, setting)
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|id| !id.is_empty() && *id != "0")
        .map(str::to_owned)
        .collect()
}

/// A runtime exposed by the boot config and accepted by the installed
/// allowlist for its family.
pub(crate) fn available(env: &Env, setting: &str, id: &str) -> bool {
    if !supported(env, id) {
        return false;
    }
    let allowed = allowlist(env, setting);
    allowed.is_empty() || allowed.iter().any(|name| name == id)
}

/// Every runtime ID the boot config exposes on this host architecture, in
/// pinned catalog order (the reference `Config::getParam('runtimes')` keys).
pub(crate) fn ids(env: &Env) -> Vec<String> {
    let profile = architecture(env);
    CATALOG.iter().filter(|runtime| runtime.supports.contains(&profile)).map(|runtime| runtime.id.clone()).collect()
}

/// Runtime IDs of a `template-runtimes.php` family (NODE, PYTHON, ...) that the
/// host architecture supports, in pinned catalog order.
pub(crate) fn family(env: &Env, family: &str) -> Vec<String> {
    let profile = architecture(env);
    CATALOG
        .iter()
        .filter(|runtime| runtime.key.eq_ignore_ascii_case(family) && runtime.supports.contains(&profile))
        .map(|runtime| format!("{}-{}", runtime.key, runtime.version))
        .collect()
}
