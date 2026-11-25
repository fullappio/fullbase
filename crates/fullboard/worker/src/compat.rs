//! Legacy `X-Appwrite-Response-Format` negotiation and the reference filter chain.
//!
//! Every API request may carry `X-Appwrite-Response-Format`. When it is absent the server
//! falls back to `_APP_SYSTEM_RESPONSE_FORMAT`; the value selects one request filter and one
//! response filter per backward bound (`app/controllers/general.php:1053-1178`). A filter is a
//! backward mapper, so a client asking for `1.9.5` gets `V30`, `V29`, `V28` and `V27` applied
//! in that order; a client asking for `1.3.0` gets all fifteen.
//!
//! [`Plan::negotiate`] reproduces the reference selection, including its two edge cases:
//!
//! - a value PHP's `version_compare` reads as newer than the server adds
//!   `X-Appwrite-Warning` and still applies the filters below the server version;
//! - a value that is not a dotted version (`version_compare` compares it as a string, which
//!   sorts above every numeric bound) applies **no** filter and still emits the warning.
//!
//! [`shape_response`] and [`shape_request`] then port `src/Appwrite/Utopia/Response/Filters/V*.php`
//! and `src/Appwrite/Utopia/Request/Filters/V*.php` over `serde_json::Value`. They keep the
//! current shape untouched: with no requested format the plan has no filters and both
//! functions return immediately.
//!
//! The response chain covers every model in the reference's 44-model union — deployments,
//! executions, functions, sites, variables, users, accounts, sessions, tokens, memberships,
//! webhooks, projects, runtimes, proxy rules, migrations, provider repositories, template
//! variables, platforms, documents, rows, email templates, mock numbers, ephemeral keys and the
//! OAuth2 OIDC provider, plus each list variant. Families no reference filter touches (teams,
//! files, buckets, messages, collections, tables) pass through unchanged.
//!
//! ## Wiring
//!
//! This module is deliberately free of `worker` types so it can be compiled and tested on its
//! own (`migration/fixtures/compat-proof.sh`). The call sites are owned elsewhere; the exact
//! lines at this snapshot are:
//!
//! 0. `src/lib.rs:8` (module list): add `mod compat;`.
//!
//! 1. `src/lib.rs:96-123` (`handle_request`): after `cors::Cors::inspect` and before the
//!    `dispatch` call on line 117, build the plan once:
//!
//!    ```ignore
//!    let plan = compat::Plan::negotiate(
//!        request.headers().get("x-appwrite-response-format")?.as_deref(),
//!        env.var("_APP_SYSTEM_RESPONSE_FORMAT").ok().map(|value| value.to_string()).as_deref(),
//!        http::API_VERSION,
//!    );
//!    ```
//!
//!    Set `plan.warning` on the final response (`response.headers_mut().set("X-Appwrite-Warning", …)`)
//!    next to `cors.apply` at `src/lib.rs:123`. The reference adds it for every matched route,
//!    not for its own 404 early return (`general.php:1056-1060`).
//!
//! 2. `src/http.rs:44-48` (`json_response`): shape before serializing, e.g.
//!    `json_response(&plan, "deploymentList", &context, &data)`, calling
//!    [`shape_response`]. Every endpoint must pass the reference model name (`deployment`,
//!    `deploymentList`, `userList`, … — `src/Appwrite/Utopia/Response.php:26-385`). List bodies
//!    already use the reference envelope (`{"total": n, "<itemsKey>": [...]}`).
//!
//! 3. Request filters run per route, after params are read and before validation, with the
//!    reference action id (`functions.create`, `project.createStandardKey`, …). The highest
//!    impact call sites:
//!    - `project/keys.rs:221-230` → `project.createStandardKey`
//!    - `project/compute/variables.rs:466` (create), `:151-158` (id) → `functions.createVariable`
//!    - `migrations/transfer.rs:103,173` → `migrations.createCSVImport` / `createJSONImport`
//!    - `project/templates.rs:208` → `project.updateEmailTemplate`
//!    - `webhooks.rs:479,653` → `webhooks.create` / `webhooks.update`
//!    - `project/compute/downloads.rs:50-55` → `functions.getDeploymentDownload`
//!    - `account/jwts.rs:188-204` → `users.createJWT`
//!    - `project/compute.rs` (create/update) → `functions.create` / `sites.update`
//!    - `project/directory.rs` (projects.create) → `projects.create`
//!    - every list route → the matching `*.list*` id for `V17`/`V19`/`V20`
//!
//!    For `/v1/projects` and `/v1/project`, `project/model.rs::legacy_project` and
//!    `project/directory.rs::project_model`/`legacy_assets` already expand `< 1.9.5`; the
//!    project owner consolidates those two paths with [`shape_response`] (`project` +
//!    [`Context::projects`]). Do not run both: [`v26`] re-derives the whole legacy project from
//!    raw attributes and would overwrite the owner's `platforms`/`keys`.

// The wiring call sites (`lib.rs`, `http.rs` and the per-route request shaping) belong to other
// owners; until they land, part of the API below has no caller. Remove this allow with the
// wiring change.
#![allow(dead_code)]

use std::cmp::Ordering;

use serde_json::{Map, Value, json};

/// The response filter added by each backward bound, newest first.
const RESPONSE_BOUNDS: &[(Version, ResponseFilter)] = &[
    (Version::release(2, 8, 0), ResponseFilter::V30),
    (Version::release(2, 4, 0), ResponseFilter::V29),
    (Version::release(2, 3, 0), ResponseFilter::V28),
    (Version::release(2, 0, 0), ResponseFilter::V27),
    (Version::release(1, 9, 5), ResponseFilter::V26),
    (Version::release(1, 9, 4), ResponseFilter::V25),
    (Version::release(1, 9, 3), ResponseFilter::V24),
    (Version::release(1, 9, 2), ResponseFilter::V23),
    (Version::release(1, 9, 1), ResponseFilter::V22),
    (Version::release(1, 9, 0), ResponseFilter::V21),
    (Version::release(1, 8, 0), ResponseFilter::V20),
    (Version::release(1, 7, 0), ResponseFilter::V19),
    (Version::release(1, 6, 0), ResponseFilter::V18),
    (Version::release(1, 5, 0), ResponseFilter::V17),
    (Version::release(1, 4, 0), ResponseFilter::V16),
];

/// The request filter added by each backward bound, oldest first (`general.php:1062-1099`).
const REQUEST_BOUNDS: &[(Version, RequestFilter)] = &[
    (Version::release(1, 4, 0), RequestFilter::V16),
    (Version::release(1, 5, 0), RequestFilter::V17),
    (Version::release(1, 6, 0), RequestFilter::V18),
    (Version::release(1, 7, 0), RequestFilter::V19),
    (Version::release(1, 8, 0), RequestFilter::V20),
    (Version::release(1, 9, 0), RequestFilter::V21),
    (Version::release(1, 9, 1), RequestFilter::V22),
    (Version::release(1, 9, 2), RequestFilter::V23),
    (Version::release(1, 9, 3), RequestFilter::V24),
    (Version::release(1, 9, 4), RequestFilter::V25),
    (Version::release(1, 9, 5), RequestFilter::V26),
    (Version::release(2, 0, 0), RequestFilter::V27),
];

/// A response filter (`src/Appwrite/Utopia/Response/Filters/V*.php`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResponseFilter {
    V16,
    V17,
    V18,
    V19,
    V20,
    V21,
    V22,
    V23,
    V24,
    V25,
    V26,
    V27,
    V28,
    V29,
    V30,
}

/// A request filter (`src/Appwrite/Utopia/Request/Filters/V*.php`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestFilter {
    V16,
    V17,
    V18,
    V19,
    V20,
    V21,
    V22,
    V23,
    V24,
    V25,
    V26,
    V27,
}

/// A version as PHP's `version_compare` reads it: up to four numeric components, where a
/// missing component sorts below `0` (`2.8 < 2.8.0`), and a `-suffix` sorts below its release.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Version {
    parts: [u32; 4],
    len: u8,
    prerelease: bool,
}

impl Version {
    /// A release version, for the compile-time bounds.
    const fn release(major: u32, minor: u32, patch: u32) -> Self {
        Self { parts: [major, minor, patch, 0], len: 3, prerelease: false }
    }

    /// Reads `raw` the way `version_compare(raw, …)` does for dotted numeric versions.
    ///
    /// `None` means the value cannot be compared hierarchically (`beta`, `2.7.x`, …
    /// `version_compare` would fall back to a string comparison, which sorts above every
    /// numeric bound). Build metadata (`+sha`) is ignored and a pre-release suffix only makes
    /// the version older; the reference orders suffixes (`alpha < beta < rc < release`).
    pub fn parse(raw: &str) -> Option<Self> {
        let core = raw.split('+').next().unwrap_or_default();
        let (core, prerelease) = match core.split_once('-') {
            Some((core, _)) => (core, true),
            None => (core, false),
        };
        let mut parts = [0; 4];
        let mut len = 0usize;
        for part in core.split('.') {
            if len == parts.len() || part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            parts[len] = part.parse().ok()?;
            len += 1;
        }
        (len > 0).then_some(Self { parts, len: len as u8, prerelease })
    }

    /// The `major.minor.patch` tuple call sites compare against the legacy bounds.
    /// A value parsed with fewer components reads the missing ones as `0`.
    pub fn components(self) -> (u32, u32, u32) {
        (self.parts[0], self.parts[1], self.parts[2])
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        let left = self.parts.iter().take(self.len as usize);
        let right = other.parts.iter().take(other.len as usize);
        for (left, right) in left.zip(right) {
            match left.cmp(right) {
                Ordering::Equal => (),
                order => return order,
            }
        }
        // A missing component is PHP's `#`: lower than any number.
        match (self.len as usize).cmp(&(other.len as usize)) {
            Ordering::Equal => other.prerelease.cmp(&self.prerelease),
            order => order,
        }
    }
}

/// Everything one request's format value selects.
#[derive(Clone, Debug, Default)]
pub struct Plan {
    /// The value negotiation used: the header, else the configured default.
    pub requested: Option<String>,
    /// The parsed value; `None` when nothing was requested or the value is not a version.
    pub version: Option<Version>,
    /// Set when a value was requested but is not a dotted numeric version.
    pub unknown: bool,
    /// Selected response filters, newest first, in application order.
    pub response_filters: Vec<ResponseFilter>,
    /// Selected request filters, oldest first, in application order.
    pub request_filters: Vec<RequestFilter>,
    /// The `X-Appwrite-Warning` value, when the requested format is newer than the server.
    pub warning: Option<String>,
}

impl Plan {
    /// Selects the filters for `header`, falling back to `default` (`_APP_SYSTEM_RESPONSE_FORMAT`).
    ///
    /// `server_version` is `APP_VERSION_STABLE` (`http::API_VERSION`).
    pub fn negotiate(header: Option<&str>, default: Option<&str>, server_version: &str) -> Self {
        let requested = header
            .map(str::to_owned)
            .filter(|value| !value.is_empty())
            .or_else(|| default.map(str::to_owned).filter(|value| !value.is_empty()));
        let Some(requested) = requested else {
            return Self::default();
        };
        let warning = Version::parse(server_version).map(|_| warning_message(&requested, server_version));
        let Some(version) = Version::parse(&requested) else {
            // `version_compare` reads an unknown value as a string, which sorts above every
            // numeric bound: no filter runs, but the format is still newer than the server.
            return Self {
                warning,
                requested: Some(requested),
                version: None,
                unknown: true,
                response_filters: Vec::new(),
                request_filters: Vec::new(),
            };
        };
        let response_filters =
            RESPONSE_BOUNDS.iter().filter(|(bound, _)| version < *bound).map(|(_, filter)| *filter).collect();
        let request_filters =
            REQUEST_BOUNDS.iter().filter(|(bound, _)| version < *bound).map(|(_, filter)| *filter).collect();
        Self {
            warning: (version > Version::parse(server_version).unwrap_or(version))
                .then(|| warning_message(&requested, server_version)),
            requested: Some(requested),
            version: Some(version),
            unknown: false,
            response_filters,
            request_filters,
        }
    }

    /// Whether any response filter runs; `false` leaves the current shape untouched.
    pub fn shapes_response(&self) -> bool {
        !self.response_filters.is_empty()
    }

    /// Whether any request filter runs.
    pub fn shapes_request(&self) -> bool {
        !self.request_filters.is_empty()
    }

    /// Whether `filter` runs for this request.
    pub fn has_response(&self, filter: ResponseFilter) -> bool {
        self.response_filters.contains(&filter)
    }

    /// Whether `filter` runs for this request.
    pub fn has_request(&self, filter: RequestFilter) -> bool {
        self.request_filters.contains(&filter)
    }

    /// The filter selection as a `Copy` value, for call sites that carry the negotiated
    /// format alongside a legacy version tuple.
    pub fn selection(&self) -> Selection {
        Selection::capture(self)
    }
}

/// A compact, `Copy` selection of the filters one request runs.
///
/// [`Plan`] owns the negotiated strings and vectors; the request path also carries the
/// selection by value through the existing legacy `Format` tuple, so it fits in two masks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    response: u16,
    request: u16,
}

impl Selection {
    /// The filters `plan` selects.
    pub fn capture(plan: &Plan) -> Self {
        let mut selection = Self::default();
        for filter in &plan.response_filters {
            selection.response |= 1 << (*filter as u8);
        }
        for filter in &plan.request_filters {
            selection.request |= 1 << (*filter as u8);
        }
        selection
    }

    /// Whether any response filter runs; `false` leaves the current shape untouched.
    pub fn shapes_response(self) -> bool {
        self.response != 0
    }

    /// Whether any request filter runs.
    pub fn shapes_request(self) -> bool {
        self.request != 0
    }

    /// Whether `filter` runs for this request.
    pub fn has_response(self, filter: ResponseFilter) -> bool {
        self.response & (1 << (filter as u8)) != 0
    }

    /// Whether `filter` runs for this request.
    pub fn has_request(self, filter: RequestFilter) -> bool {
        self.request & (1 << (filter as u8)) != 0
    }
}

/// The reference `X-Appwrite-Warning` value (`general.php:1170-1177`).
fn warning_message(requested: &str, server_version: &str) -> String {
    format!(
        "The current SDK is built for Appwrite {requested}. However, the current Appwrite server version is \
         {server_version}. Please downgrade your SDK to match the Appwrite version: https://appwrite.io/docs/sdks"
    )
}

/// Raw project attributes the `< 1.9.5` expansion needs and the current model drops.
#[derive(Clone, Copy, Debug, Default)]
pub struct ProjectRaw<'a> {
    /// The project id the response item has (`$id`).
    pub id: &'a str,
    /// The project document metadata: `description`, `logo`, `url`, `legalName`,
    /// `legalCountry`, `legalState`, `legalCity`, `legalAddress`, `legalTaxId`, and
    /// `oAuthProviders`. The store keeps provider settings either flat (`<id>Appid`,
    /// `<id>Enabled`, the reference raw document) or nested (`{"<id>": {"appId", "enabled"}}`);
    /// both are read.
    pub metadata: Option<&'a Value>,
    /// The project `auths` policy document (the reference raw attribute).
    pub auths: Option<&'a Value>,
    /// The project's platform documents, as stored.
    pub platforms: &'a [Value],
    /// The project's webhook documents, as stored (either the reference raw `security`/`httpUser`
    /// or the current `tls`/`authUsername` names).
    pub webhooks: &'a [Value],
    /// The project's key documents, as stored.
    pub keys: &'a [Value],
}

/// The per-request context a few filters need because the current model no longer carries it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Context<'a> {
    /// Raw project attributes, matched to `project`/`projectList` items by `$id` (V26).
    pub projects: &'a [ProjectRaw<'a>],
    /// The project id a V24 ephemeral-key response reports; the caller decodes its own JWT.
    pub ephemeral_project_id: Option<&'a str>,
    /// `key.*` relationship selects V20 appends to a document select (empty when the caller
    /// cannot read the collection schema, which matches the reference's failure path).
    pub relationships: &'a [&'a str],
    /// The caller's scopes; V26 exposes key secrets only with `keys.write`.
    pub scopes: &'a [&'a str],
    /// The request time in Unix milliseconds; V16 derives a function's
    /// `schedulePrevious`/`scheduleNext` from it.
    pub now_ms: i64,
}

impl<'a> Context<'a> {
    fn project(&self, id: &str) -> Option<ProjectRaw<'a>> {
        self.projects.iter().find(|project| project.id == id).copied()
    }
}

/// Applies the selected response filters to `value`, in the reference order.
///
/// `model` is the reference model name (`project`, `projectList`, `user`, `userList`, …).
/// Items the filter chain has no rule for keep the current shape.
pub fn shape_response(plan: &Plan, model: &str, value: &mut Value, context: &Context<'_>) {
    shape_response_selected(plan.selection(), model, value, context);
}

/// [`shape_response`] for a [`Selection`] instead of a whole [`Plan`].
pub fn shape_response_selected(selection: Selection, model: &str, value: &mut Value, context: &Context<'_>) {
    for filter in [
        ResponseFilter::V30,
        ResponseFilter::V29,
        ResponseFilter::V28,
        ResponseFilter::V27,
        ResponseFilter::V26,
        ResponseFilter::V25,
        ResponseFilter::V24,
        ResponseFilter::V23,
        ResponseFilter::V22,
        ResponseFilter::V21,
        ResponseFilter::V20,
        ResponseFilter::V19,
        ResponseFilter::V18,
        ResponseFilter::V17,
        ResponseFilter::V16,
    ] {
        if !selection.has_response(filter) {
            continue;
        }
        match filter {
            ResponseFilter::V30 => v30(model, value),
            ResponseFilter::V29 => v29(model, value),
            ResponseFilter::V28 => v28(model, value),
            ResponseFilter::V27 => v27(model, value),
            ResponseFilter::V26 => v26(model, value, context),
            ResponseFilter::V25 => v25(model, value),
            ResponseFilter::V24 => v24(model, value, context),
            ResponseFilter::V23 => v23(model, value),
            ResponseFilter::V22 => v22(model, value),
            ResponseFilter::V21 => v21(model, value),
            ResponseFilter::V20 => (),
            ResponseFilter::V19 => v19(model, value),
            ResponseFilter::V18 => v18(model, value),
            ResponseFilter::V17 => v17(model, value),
            ResponseFilter::V16 => v16(model, value, context),
        }
    }
}

// ---------------------------------------------------------------------------------------
// Response filters. Each function ports one `src/Appwrite/Utopia/Response/Filters/V*.php`.
// ---------------------------------------------------------------------------------------

/// `V30`: drop the `ldap` auth method below 2.8.0.
fn v30(model: &str, value: &mut Value) {
    match model {
        "project" => drop_auth_method(value, "ldap"),
        "projectList" => handle_list(value, "projects", |project| drop_auth_method(project, "ldap")),
        _ => (),
    }
}

/// `V29`: drop the `passkey` auth method below 2.4.0.
fn v29(model: &str, value: &mut Value) {
    match model {
        "project" => drop_auth_method(value, "passkey"),
        "projectList" => handle_list(value, "projects", |project| drop_auth_method(project, "passkey")),
        _ => (),
    }
}

fn drop_auth_method(project: &mut Value, id: &str) {
    if let Some(methods) = project.get_mut("authMethods").and_then(Value::as_array_mut) {
        methods.retain(|method| method["$id"].as_str() != Some(id));
    }
}

/// `V28`: older project models carry `devKeys: []`.
fn v28(model: &str, value: &mut Value) {
    match model {
        "project" => set_dev_keys(value),
        "projectList" => handle_list(value, "projects", set_dev_keys),
        _ => (),
    }
}

fn set_dev_keys(project: &mut Value) {
    if let Some(object) = project.as_object_mut() {
        object.insert("devKeys".to_owned(), json!([]));
    }
}

/// `V27`: executions report `functionId` and migrations flatten their resource.
fn v27(model: &str, value: &mut Value) {
    match model {
        "execution" => v27_execution(value),
        "executionList" => handle_list(value, "executions", v27_execution),
        "migration" => v27_migration(value),
        "migrationList" => handle_list(value, "migrations", v27_migration),
        _ => (),
    }
}

fn v27_execution(execution: &mut Value) {
    let Some(object) = execution.as_object_mut() else { return };
    if let Some(id) = object.remove("resourceId").filter(|value| !value.is_null()) {
        object.insert("functionId".to_owned(), id);
    }
    object.remove("resourceType");
}

fn v27_migration(migration: &mut Value) {
    let Some(object) = migration.as_object_mut() else { return };
    let parent_id = object.get("parentResourceId").and_then(Value::as_str).unwrap_or_default();
    let child_id = object.get("resourceId").and_then(Value::as_str).unwrap_or_default();
    if !parent_id.is_empty() && !child_id.is_empty() {
        object.insert("resourceId".to_owned(), json!(format!("{parent_id}:{child_id}")));
    }
    if let Some(kind) = object.get("parentResourceType").filter(|value| value.as_str().is_some_and(|v| !v.is_empty())) {
        let kind = kind.clone();
        object.insert("resourceType".to_owned(), kind);
    }
    for key in [
        "resourceInternalId",
        "parentResourceId",
        "parentResourceInternalId",
        "parentResourceType",
        "destinationResourceId",
        "destinationResourceInternalId",
        "destinationResourceType",
    ] {
        object.remove(key);
    }
}

/// `V26`: expand a project to its `< 1.9.5` shape from the raw attributes.
fn v26(model: &str, value: &mut Value, context: &Context<'_>) {
    match model {
        "project" => {
            let id = value["$id"].as_str().unwrap_or_default().to_owned();
            v26_project(value, context.project(&id), context.scopes);
        }
        "projectList" => handle_list(value, "projects", |project| {
            let id = project["$id"].as_str().unwrap_or_default().to_owned();
            v26_project(project, context.project(&id), context.scopes);
        }),
        _ => (),
    }
}

fn v26_project(project: &mut Value, raw: Option<ProjectRaw<'_>>, scopes: &[&str]) {
    let Some(object) = project.as_object_mut() else { return };
    let raw = raw.unwrap_or_default();
    let auths = raw.auths.and_then(Value::as_object);
    expand_auth_methods(object);
    expand_services(object);
    expand_protocols(object);
    for key in ["authMethods", "services", "protocols"] {
        object.remove(key);
    }

    for (source, target, default) in [
        ("limit", "authLimit", json!(0)),
        ("duration", "authDuration", json!(31_536_000)),
        ("maxSessions", "authSessionsLimit", json!(0)),
        ("passwordHistory", "authPasswordHistory", json!(0)),
        ("passwordDictionary", "authPasswordDictionary", json!(false)),
        ("personalDataCheck", "authPersonalDataCheck", json!(false)),
        ("disposableEmails", "authDisposableEmails", json!(false)),
        ("canonicalEmails", "authCanonicalEmails", json!(false)),
        ("freeEmails", "authFreeEmails", json!(false)),
        ("corporateEmails", "authCorporateEmails", json!(false)),
        ("mockNumbers", "authMockNumbers", json!([])),
        ("sessionAlerts", "authSessionAlerts", json!(false)),
        ("membershipsUserName", "authMembershipsUserName", json!(false)),
        ("membershipsUserEmail", "authMembershipsUserEmail", json!(false)),
        ("membershipsMfa", "authMembershipsMfa", json!(false)),
        ("membershipsUserId", "authMembershipsUserId", json!(false)),
        ("membershipsUserPhone", "authMembershipsUserPhone", json!(false)),
        ("membershipsUserAccessedAt", "authMembershipsUserAccessedAt", json!(false)),
        ("invalidateSessions", "authInvalidateSessions", json!(true)),
    ] {
        let value = auths.and_then(|auths| auths.get(source)).cloned().unwrap_or(default);
        object.insert(target.to_owned(), value);
    }

    let metadata = raw.metadata.and_then(Value::as_object);
    for key in [
        "description",
        "logo",
        "url",
        "legalName",
        "legalCountry",
        "legalState",
        "legalCity",
        "legalAddress",
        "legalTaxId",
    ] {
        let value = metadata.and_then(|metadata| metadata.get(key)).cloned().unwrap_or_else(|| json!(""));
        object.insert(key.to_owned(), value);
    }

    let providers = metadata.and_then(|metadata| metadata.get("oAuthProviders"));
    object.insert("oAuthProviders".to_owned(), expand_oauth_providers(providers));
    object.insert("platforms".to_owned(), Value::Array(raw.platforms.iter().map(v26_platform).collect()));
    object.insert("webhooks".to_owned(), Value::Array(raw.webhooks.iter().map(v26_webhook).collect()));
    let keys_write = ["organization.projects.keys.write", "keys.write"].iter().any(|scope| scopes.contains(scope));
    object.insert("keys".to_owned(), Value::Array(raw.keys.iter().map(|key| v26_key(key, keys_write)).collect()));
}

/// `expandAuthMethods`; the config order is `app/config/auth.php`'s order.
fn expand_auth_methods(project: &mut Map<String, Value>) {
    let enabled = flags(project, "authMethods");
    for (id, key) in AUTH_METHODS {
        if let Some(enabled) = enabled.get(*id) {
            project.insert(format!("auth{}", ucfirst(key)), json!(enabled));
        }
    }
}

/// `expandServices`; only optional services get a `serviceStatusFor*` flag.
fn expand_services(project: &mut Map<String, Value>) {
    let enabled = flags(project, "services");
    for id in OPTIONAL_SERVICES {
        let value = enabled.get(*id).copied().unwrap_or(true);
        project.insert(format!("serviceStatusFor{}", ucfirst(id)), json!(value));
    }
}

/// `expandProtocols`.
fn expand_protocols(project: &mut Map<String, Value>) {
    let enabled = flags(project, "protocols");
    for id in PROTOCOLS {
        let value = enabled.get(*id).copied().unwrap_or(true);
        project.insert(format!("protocolStatusFor{}", ucfirst(id)), json!(value));
    }
}

fn flags(project: &Map<String, Value>, key: &str) -> std::collections::BTreeMap<String, bool> {
    project
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|flag| Some((flag["$id"].as_str()?.to_owned(), flag["enabled"].as_bool().unwrap_or(true))))
        .collect()
}

fn v26_platform(platform: &Value) -> Value {
    let kind = platform["type"].as_str().unwrap_or_default();
    let key = platform["key"].as_str().unwrap_or_default();
    let mut model = json!({
        "$id": platform["$id"].as_str().unwrap_or_default(),
        "$createdAt": platform["$createdAt"].as_str().unwrap_or_default(),
        "$updatedAt": platform["$updatedAt"].as_str().unwrap_or_default(),
        "name": platform["name"].as_str().unwrap_or_default(),
        "type": kind,
    });
    let native = match kind {
        "android" => Some("applicationId"),
        "apple" => Some("bundleIdentifier"),
        "linux" => Some("packageName"),
        "windows" => Some("packageIdentifierName"),
        _ => None,
    };
    match native {
        Some(field) => model[field] = json!(key),
        None => {
            model["hostname"] = json!(platform["hostname"].as_str().unwrap_or_default());
            model["key"] = json!(key);
        }
    }
    model
}

fn v26_webhook(webhook: &Value) -> Value {
    let security = webhook.get("security").or_else(|| webhook.get("tls"));
    let user = webhook.get("httpUser").or_else(|| webhook.get("authUsername"));
    json!({
        "$id": webhook["$id"].as_str().unwrap_or_default(),
        "$createdAt": webhook["$createdAt"].as_str().unwrap_or_default(),
        "$updatedAt": webhook["$updatedAt"].as_str().unwrap_or_default(),
        "name": webhook["name"].as_str().unwrap_or_default(),
        "url": webhook["url"].as_str().unwrap_or_default(),
        "events": webhook["events"].as_array().cloned().unwrap_or_default(),
        "tls": security.and_then(Value::as_bool).unwrap_or(true),
        "authUsername": user.and_then(Value::as_str).unwrap_or_default(),
        // Write-only, matching the current webhook model.
        "authPassword": "",
        "secret": "",
        "enabled": webhook["enabled"].as_bool().unwrap_or(true),
        "logs": webhook["logs"].as_str().unwrap_or_default(),
        "attempts": webhook["attempts"].as_u64().unwrap_or_default(),
    })
}

fn v26_key(key: &Value, visible: bool) -> Value {
    json!({
        "$id": key["$id"].as_str().unwrap_or_default(),
        "$createdAt": key["$createdAt"].as_str().unwrap_or_default(),
        "$updatedAt": key["$updatedAt"].as_str().unwrap_or_default(),
        "name": key["name"].as_str().unwrap_or_default(),
        "expire": key["expire"].as_str().unwrap_or_default(),
        "scopes": key["scopes"].as_array().cloned().unwrap_or_default(),
        "secret": if visible { key["secret"].as_str().unwrap_or_default() } else { "" },
        "accessedAt": key["accessedAt"].as_str().unwrap_or_default(),
        "sdks": key["sdks"].as_array().cloned().unwrap_or_default(),
    })
}

/// Reads a provider setting from the reference flat key (`githubAppid`) or the store's nested
/// object (`{"github": {"appId": …}}`).
fn provider_field(providers: &Value, id: &str, flat: &str, nested: &str) -> Option<Value> {
    providers
        .get(format!("{id}{flat}"))
        .or_else(|| providers.get(id).and_then(|provider| provider.get(nested)))
        .cloned()
}

fn expand_oauth_providers(providers: Option<&Value>) -> Value {
    let providers = providers.unwrap_or(&Value::Null);
    Value::Array(
        OAUTH_PROVIDERS
            .iter()
            .map(|(id, name)| {
                json!({
                    "key": id,
                    "name": name,
                    "appId": provider_field(providers, id, "Appid", "appId").and_then(|value| value.as_str().map(str::to_owned)).unwrap_or_default(),
                    "secret": "",
                    "enabled": provider_field(providers, id, "Enabled", "enabled").and_then(|value| value.as_bool()).unwrap_or(false),
                })
            })
            .collect(),
    )
}

/// `V25`: OIDC URL casing.
fn v25(model: &str, value: &mut Value) {
    match model {
        "oAuth2Oidc" => v25_oidc(value),
        "oAuth2ProviderList" => handle_list(value, "providers", |provider| {
            if provider["$id"].as_str() == Some("oidc") {
                v25_oidc(provider);
            }
        }),
        _ => (),
    }
}

fn v25_oidc(provider: &mut Value) {
    let Some(object) = provider.as_object_mut() else { return };
    for (source, target) in [("tokenURL", "tokenUrl"), ("userInfoURL", "userInfoUrl")] {
        if let Some(value) = object.remove(source).filter(|value| !value.is_null()) {
            object.insert(target.to_owned(), value);
        }
    }
}

/// `V24`: an ephemeral key is `{jwt, projectId}` below 1.9.3.
fn v24(model: &str, value: &mut Value, context: &Context<'_>) {
    if model != "ephemeralKey" {
        return;
    }
    let Some(object) = value.as_object_mut() else { return };
    for key in ["$id", "$createdAt", "$updatedAt", "name", "expire", "sdks", "accessedAt"] {
        object.remove(key);
    }
    let secret = object.remove("secret").and_then(|secret| secret.as_str().map(str::to_owned)).unwrap_or_default();
    object.insert("projectId".to_owned(), json!(context.ephemeral_project_id.unwrap_or_default()));
    object.insert("jwt".to_owned(), json!(secret));
}

/// `V23`: memberships, projects, email templates and mock numbers.
fn v23(model: &str, value: &mut Value) {
    match model {
        "membership" => drop_field(value, "userPhone"),
        "membershipList" => handle_list(value, "memberships", |membership| drop_field(membership, "userPhone")),
        "project" => v23_project(value),
        "projectList" => handle_list(value, "projects", v23_project),
        "emailTemplate" => v23_email_template(value),
        "mockNumber" => v23_mock_number(value),
        _ => (),
    }
}

fn v23_project(project: &mut Value) {
    let Some(object) = project.as_object_mut() else { return };
    for key in ["authMembershipsUserId", "authMembershipsUserPhone"] {
        object.remove(key);
    }
    if let Some(reply_to) = object.remove("smtpReplyToEmail").filter(|value| !value.is_null()) {
        object.insert("smtpReplyTo".to_owned(), reply_to);
    }
    object.remove("smtpReplyToName");
}

fn v23_email_template(template: &mut Value) {
    let Some(object) = template.as_object_mut() else { return };
    for (source, target) in [("templateId", "type"), ("replyToEmail", "replyTo")] {
        if let Some(value) = object.remove(source).filter(|value| !value.is_null()) {
            object.insert(target.to_owned(), value);
        }
    }
    for key in ["replyToName", "custom"] {
        object.remove(key);
    }
}

fn v23_mock_number(number: &mut Value) {
    let Some(object) = number.as_object_mut() else { return };
    for key in ["$createdAt", "$updatedAt"] {
        object.remove(key);
    }
    if let Some(value) = object.remove("number").filter(|value| !value.is_null()) {
        object.insert("phone".to_owned(), value);
    }
}

/// `V22`: webhooks and the per-protocol project flags.
fn v22(model: &str, value: &mut Value) {
    match model {
        "project" => v22_project(value),
        "webhook" => v22_webhook(value),
        "webhookList" => handle_list(value, "webhooks", v22_webhook),
        _ => (),
    }
}

fn v22_project(project: &mut Value) {
    if let Some(object) = project.as_object_mut() {
        for key in ["protocolStatusForRest", "protocolStatusForGraphql", "protocolStatusForWebsocket"] {
            object.remove(key);
        }
    }
}

fn v22_webhook(webhook: &mut Value) {
    let Some(object) = webhook.as_object_mut() else { return };
    for (source, target, default) in [
        ("tls", "security", json!(true)),
        ("authUsername", "httpUser", json!("")),
        ("authPassword", "httpPass", json!("")),
        ("secret", "signatureKey", json!("")),
    ] {
        let value = take_or(object, source, default);
        object.insert(target.to_owned(), value);
    }
}

/// `V21`: platforms, users/accounts, functions/sites and document sequences.
fn v21(model: &str, value: &mut Value) {
    match model {
        "platformWeb" | "platformApple" | "platformAndroid" | "platformWindows" | "platformLinux" => {
            v21_platform(value);
        }
        "platformList" => handle_list(value, "platforms", v21_platform),
        "project" => v21_project_platforms(value),
        "projectList" => handle_list(value, "projects", v21_project_platforms),
        "user" | "account" => v21_user(value),
        "userList" => handle_list(value, "users", v21_user),
        "site" | "function" => v21_specification(value),
        "siteList" => handle_list(value, "sites", v21_specification),
        "functionList" => handle_list(value, "functions", v21_specification),
        "document" | "row" => cast_sequence(value),
        "documentList" => handle_list(value, "documents", cast_sequence),
        "rowList" => handle_list(value, "rows", cast_sequence),
        _ => (),
    }
}

fn v21_user(user: &mut Value) {
    if let Some(object) = user.as_object_mut() {
        object.remove("impersonator");
        object.remove("impersonatorUserId");
    }
}

fn v21_specification(model: &mut Value) {
    let Some(object) = model.as_object_mut() else { return };
    let specification = ["buildSpecification", "specification"]
        .iter()
        .find_map(|key| object.get(*key).filter(|value| !value.is_null()).cloned())
        .unwrap_or(Value::Null);
    object.insert("specification".to_owned(), specification);
    object.remove("buildSpecification");
    object.remove("runtimeSpecification");
}

fn v21_project_platforms(project: &mut Value) {
    if let Some(platforms) = project.get_mut("platforms").and_then(Value::as_array_mut) {
        for platform in platforms {
            v21_platform(platform);
        }
    }
}

fn v21_platform(platform: &mut Value) {
    let Some(object) = platform.as_object_mut() else { return };
    let key = ["bundleIdentifier", "applicationId", "packageIdentifierName", "packageName", "key"]
        .iter()
        .find_map(|field| object.get(*field).and_then(Value::as_str).filter(|value| !value.is_empty()))
        .unwrap_or_default()
        .to_owned();
    for field in ["bundleIdentifier", "applicationId", "packageIdentifierName", "packageName"] {
        object.remove(field);
    }
    object.insert("key".to_owned(), json!(key));
    object.entry("store").or_insert_with(|| json!(""));
    object.entry("hostname").or_insert_with(|| json!(""));
}

fn cast_sequence(document: &mut Value) {
    let Some(object) = document.as_object_mut() else { return };
    if let Some(sequence) = object.get("$sequence") {
        let cast = match sequence {
            Value::Number(number) => number.as_i64().unwrap_or_default(),
            // PHP's `is_numeric` + `(int)` truncates a numeric string (`"7.9"` becomes `7`).
            Value::String(text) => text
                .parse::<i64>()
                .or_else(|_| text.parse::<f64>().map(|value| value.trunc() as i64))
                .unwrap_or_default(),
            _ => 0,
        };
        object.insert("$sequence".to_owned(), json!(cast));
    }
    for (_, value) in object.iter_mut() {
        if value.get("$id").is_some() {
            cast_sequence(value);
            continue;
        }
        match value {
            Value::Array(items) => {
                for item in items.iter_mut() {
                    if item.get("$id").is_some() {
                        cast_sequence(item);
                    }
                }
            }
            Value::Object(fields) => {
                for item in fields.values_mut() {
                    if item.get("$id").is_some() {
                        cast_sequence(item);
                    }
                }
            }
            _ => (),
        }
    }
}

/// `V19`: functions, deployments, proxy rules, migrations, variables, provider repositories.
fn v19(model: &str, value: &mut Value) {
    match model {
        "function" => v19_function(value),
        "functionList" => handle_list(value, "functions", v19_function),
        "deployment" => v19_deployment(value),
        "deploymentList" => handle_list(value, "deployments", v19_deployment),
        "proxyRule" => v19_proxy_rule(value),
        "proxyRuleList" => handle_list(value, "rules", v19_proxy_rule),
        "migration" => drop_field(value, "resourceId"),
        "migrationList" => handle_list(value, "migrations", |migration| drop_field(migration, "resourceId")),
        "project" => drop_field(value, "devKeys"),
        "projectList" => handle_list(value, "projects", |project| drop_field(project, "devKeys")),
        "providerRepository" => drop_field(value, "runtime"),
        "templateVariable" => drop_field(value, "secret"),
        "variable" => drop_field(value, "secret"),
        "variableList" => handle_list(value, "variables", |variable| drop_field(variable, "secret")),
        _ => (),
    }
}

fn v19_function(function: &mut Value) {
    let Some(object) = function.as_object_mut() else { return };
    let deployment = take_or(object, "deploymentId", json!(""));
    object.insert("deployment".to_owned(), deployment);
    for key in ["deploymentCreatedAt", "latestDeploymentId", "latestDeploymentCreatedAt", "latestDeploymentStatus"] {
        object.remove(key);
    }
}

fn v19_deployment(deployment: &mut Value) {
    let Some(object) = deployment.as_object_mut() else { return };
    let size = take_or(object, "sourceSize", json!(""));
    object.insert("size".to_owned(), size);
    let build_time = take_or(object, "buildDuration", json!(""));
    object.insert("buildTime".to_owned(), build_time);
    for key in ["totalSize", "screenshotLight", "screenshotDark"] {
        object.remove(key);
    }
}

fn v19_proxy_rule(rule: &mut Value) {
    let Some(object) = rule.as_object_mut() else { return };
    let kind = take_or(object, "deploymentResourceType", json!(""));
    object.insert("resourceType".to_owned(), kind);
    let id = take_or(object, "deploymentResourceId", json!(""));
    object.insert("resourceId".to_owned(), id);
    for key in ["type", "trigger", "triggerData", "redirectStatusCode", "deploymentId", "deploymentVcsProviderBranch"] {
        object.remove(key);
    }
}

/// `V18`: execution status, functions, projects and runtimes below 1.6.0.
fn v18(model: &str, value: &mut Value) {
    match model {
        "function" => {
            drop_field(value, "scopes");
            drop_field(value, "specification");
        }
        "execution" => {
            if let Some(object) = value.as_object_mut() {
                let completed = object.get("status").and_then(Value::as_str) == Some("completed");
                let status = object.get("statusCode").and_then(Value::as_i64).unwrap_or_default();
                if completed && (400..500).contains(&status) {
                    object.insert("status".to_owned(), json!("failed"));
                }
                object.remove("scheduledAt");
            }
        }
        "project" => {
            drop_field(value, "authMockNumbers");
            drop_field(value, "authSessionAlerts");
        }
        "runtime" => drop_field(value, "key"),
        _ => (),
    }
}

/// `V17`: project providers, users, memberships, sessions, webhooks and tokens.
fn v17(model: &str, value: &mut Value) {
    match model {
        "project" => v17_project(value),
        "projectList" => handle_list(value, "projects", v17_project),
        "user" => v17_user(value),
        "userList" => handle_list(value, "users", v17_user),
        "membership" => drop_field(value, "mfa"),
        "membershipList" => handle_list(value, "memberships", |membership| drop_field(membership, "mfa")),
        "session" => v17_session(value),
        "sessionList" => handle_list(value, "sessions", v17_session),
        "webhook" => v17_webhook(value),
        "webhookList" => handle_list(value, "webhooks", v17_webhook),
        "token" => drop_field(value, "phrase"),
        _ => (),
    }
}

fn v17_project(project: &mut Value) {
    let Some(object) = project.as_object_mut() else { return };
    let providers = take_or(object, "oAuthProviders", Value::Null);
    object.insert("providers".to_owned(), providers);
}

fn v17_user(user: &mut Value) {
    if let Some(object) = user.as_object_mut() {
        object.remove("targets");
        object.remove("mfa");
    }
}

fn v17_session(session: &mut Value) {
    if let Some(object) = session.as_object_mut() {
        object.remove("factors");
        object.remove("secret");
    }
}

fn v17_webhook(webhook: &mut Value) {
    if let Some(object) = webhook.as_object_mut() {
        for key in ["enabled", "logs", "attempts"] {
            object.remove(key);
        }
    }
}

/// `V16`: deployments, executions, functions, projects and variables below 1.4.0.
fn v16(model: &str, value: &mut Value, context: &Context<'_>) {
    match model {
        "deployment" => v16_deployment(value),
        "deploymentList" => handle_list(value, "deployments", v16_deployment),
        "execution" => v16_execution(value),
        "executionList" => handle_list(value, "executions", v16_execution),
        "function" => v16_function(value, context.now_ms),
        "functionList" => handle_list(value, "functions", |function| v16_function(function, context.now_ms)),
        "project" => v16_project(value),
        "projectList" => handle_list(value, "projects", v16_project),
        "variable" => v16_variable(value),
        "variableList" => handle_list(value, "variables", v16_variable),
        _ => (),
    }
}

fn v16_deployment(deployment: &mut Value) {
    let Some(object) = deployment.as_object_mut() else { return };
    if let Some(logs) = object.remove("buildLogs").filter(|value| !value.is_null()) {
        object.insert("buildStderr".to_owned(), json!(""));
        object.insert("buildStdout".to_owned(), logs);
    }
    if let Some(size) = object.remove("buildSize").filter(|value| !value.is_null()) {
        let total = object.get("size").and_then(Value::as_i64).unwrap_or_default() + size.as_i64().unwrap_or_default();
        object.insert("size".to_owned(), json!(total));
    }
}

fn v16_execution(execution: &mut Value) {
    let Some(object) = execution.as_object_mut() else { return };
    for (source, target) in
        [("responseStatusCode", "statusCode"), ("responseBody", "response"), ("logs", "stdout"), ("errors", "stderr")]
    {
        if let Some(value) = object.remove(source) {
            object.insert(target.to_owned(), value);
        }
    }
}

fn v16_function(function: &mut Value, now_ms: i64) {
    let Some(object) = function.as_object_mut() else { return };
    let schedule = object.get("schedule").and_then(Value::as_str).unwrap_or_default();
    let (previous, next) = LegacyCron::parse(schedule)
        .and_then(|cron| Some((cron.previous(now_ms)?, cron.next(now_ms)?)))
        .map(|(previous, next)| (format_utc(previous), format_utc(next)))
        .unwrap_or_default();
    object.insert("schedulePrevious".to_owned(), json!(previous));
    object.insert("scheduleNext".to_owned(), json!(next));
}

/// The five-field subset of `dragonmantank/cron-expression` the reference calls in V16.
///
/// `getRunDate` truncates the current time to the minute and excludes it (`allowCurrentDate`
/// is false), so both directions start one minute away from `now`. Day-of-month and
/// day-of-week are ORed when both are restricted, as the reference does by merging the two
/// run-date lists. Expressions the Worker's own validator rejects (six fields, `L`, `W`, `#`,
/// a step on a single value) parse to `None`, and V16 keeps the empty strings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LegacyCron {
    minutes: u64,
    hours: u64,
    days: u64,
    months: u64,
    weekdays: u64,
    dom_restricted: bool,
    dow_restricted: bool,
}

impl LegacyCron {
    fn parse(expression: &str) -> Option<Self> {
        let expression = expression.trim().to_ascii_lowercase();
        let expression = match expression.as_str() {
            "@yearly" | "@annually" => "0 0 1 1 *",
            "@monthly" => "0 0 1 * *",
            "@weekly" => "0 0 * * 0",
            "@daily" | "@midnight" => "0 0 * * *",
            "@hourly" => "0 * * * *",
            expression => expression,
        };
        let fields: Vec<&str> = expression.split_whitespace().collect();
        let [minute, hour, day, month, weekday] = fields.as_slice() else { return None };
        let (days, dom_restricted) = day_field(day, 1, 31, &[])?;
        let (weekdays, dow_restricted) = day_field(weekday, 0, 7, &["sun", "mon", "tue", "wed", "thu", "fri", "sat"])?;
        Some(Self {
            minutes: field(minute, 0, 59, &[])?,
            hours: field(hour, 0, 23, &[])?,
            days,
            months: field(month, 1, 12, &["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"])?,
            // Cron accepts 7 for Sunday.
            weekdays: if weekdays & (1 << 7) != 0 { weekdays | 1 } else { weekdays },
            dom_restricted,
            dow_restricted,
        })
    }

    /// The last run minute before `now_ms`.
    fn previous(&self, now_ms: i64) -> Option<i64> {
        self.run(now_ms, true)
    }

    /// The first run minute after `now_ms`.
    fn next(&self, now_ms: i64) -> Option<i64> {
        self.run(now_ms, false)
    }

    fn run(&self, now_ms: i64, backwards: bool) -> Option<i64> {
        let current = now_ms.div_euclid(60_000);
        let start = if backwards { current - 1 } else { current + 1 };
        let mut day = start.div_euclid(1_440);
        let mut of_day = start.rem_euclid(1_440);
        for _ in 0..(366 * 12) {
            let (_year, month, date) = civil_from_days(day);
            if self.months & (1 << month) != 0 && self.matches_day(day, date) {
                if let Some(minute) = self.scan_day(of_day, backwards) {
                    return Some((day * 1_440 + minute) * 60_000);
                }
            }
            if backwards {
                day -= 1;
                of_day = 1_439;
            } else {
                day += 1;
                of_day = 0;
            }
        }
        None
    }

    /// The candidate minute within a day, starting at `of_day` and searching away from it.
    fn scan_day(&self, of_day: i64, backwards: bool) -> Option<i64> {
        let start_hour = (of_day / 60) as u32;
        let start_minute = (of_day % 60) as u32;
        if backwards {
            for hour in (0..=start_hour).rev() {
                if self.hours & (1 << hour) == 0 {
                    continue;
                }
                let allowed = if hour == start_hour {
                    self.minutes & ((1u64 << (start_minute + 1)) - 1)
                } else {
                    self.minutes
                };
                if allowed != 0 {
                    return Some(i64::from(hour * 60 + 63 - allowed.leading_zeros()));
                }
            }
        } else {
            for hour in start_hour..24 {
                if self.hours & (1 << hour) == 0 {
                    continue;
                }
                let allowed = if hour == start_hour {
                    self.minutes & !((1u64 << start_minute) - 1)
                } else {
                    self.minutes
                };
                if allowed != 0 {
                    return Some(i64::from(hour * 60 + allowed.trailing_zeros()));
                }
            }
        }
        None
    }

    fn matches_day(&self, day: i64, date: u32) -> bool {
        let dom = self.days & (1 << date) != 0;
        let dow = self.weekdays & (1 << ((day + 4).rem_euclid(7))) != 0;
        if self.dom_restricted && self.dow_restricted { dom || dow } else { dom && dow }
    }
}

/// One cron field as a bitmask, with `?` read as `*` and `N/step` read from `N` to the max.
fn field(raw: &str, min: u32, max: u32, names: &[&str]) -> Option<u64> {
    let mut values = 0u64;
    for part in raw.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => (range, number(step, 0, &[])?),
            None => (part, 1),
        };
        let (low, high) = if range == "*" || range == "?" {
            (min, max)
        } else if let Some((low, high)) = range.split_once('-') {
            (number(low, min, names)?, number(high, min, names)?)
        } else {
            let value = number(range, min, names)?;
            (value, if step == 1 { value } else { max })
        };
        if low < min || low > high || high > max {
            return None;
        }
        for value in (low..=high).step_by(step as usize) {
            values |= 1 << value;
        }
    }
    Some(values)
}

fn day_field(raw: &str, min: u32, max: u32, names: &[&str]) -> Option<(u64, bool)> {
    Some((field(raw, min, max, names)?, !matches!(raw, "*" | "?")))
}

fn number(raw: &str, min: u32, names: &[&str]) -> Option<u32> {
    if !raw.is_empty() && raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return raw.parse().ok();
    }
    names.iter().position(|name| *name == raw).map(|position| min + position as u32)
}

/// Days since 1970-01-01 to a proleptic Gregorian date (Howard Hinnant's `civil_from_days`).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let date = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, date)
}

/// A run minute in the reference's `DateTime::formatTz(DateTime::format(...))` shape.
fn format_utc(ms: i64) -> String {
    let minutes = ms.div_euclid(60_000);
    let (year, month, date) = civil_from_days(minutes.div_euclid(1_440));
    let of_day = minutes.rem_euclid(1_440);
    format!("{year:04}-{month:02}-{date:02}T{:02}:{:02}:00.000+00:00", of_day / 60, of_day % 60)
}

fn v16_project(project: &mut Value) {
    let Some(object) = project.as_object_mut() else { return };
    if let Some(Value::Array(providers)) = object.get_mut("oAuthProviders") {
        for provider in providers.iter_mut() {
            let name = provider["key"].as_str().map(ucfirst).unwrap_or_default();
            if let Some(provider) = provider.as_object_mut() {
                provider.remove("key");
                provider.insert("name".to_owned(), json!(name));
            }
        }
    }
    object.insert("domains".to_owned(), json!([]));
}

fn v16_variable(variable: &mut Value) {
    let Some(object) = variable.as_object_mut() else { return };
    if let Some(id) = object.remove("resourceId").filter(|value| !value.is_null()) {
        object.insert("functionId".to_owned(), id);
    }
}

// ---------------------------------------------------------------------------------------
// Request filters. Each function ports one `src/Appwrite/Utopia/Request/Filters/V*.php`.
// ---------------------------------------------------------------------------------------

/// A request filter rejection; the endpoint maps it to `general_query_invalid`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestError {
    /// `GENERAL_QUERY_INVALID` with the message the reference propagates.
    InvalidQuery(String),
}

/// Applies the selected request filters to `params` for the reference action id.
///
/// `action` is the reference method id (`functions.create`, `databases.listDocuments`,
/// `project.createStandardKey`, `migrations.createCSVImport`, …), not the Worker route.
pub fn shape_request(
    plan: &Plan,
    action: &str,
    params: &mut Map<String, Value>,
    context: &Context<'_>,
) -> Result<(), RequestError> {
    shape_request_selected(plan.selection(), action, params, context)
}

/// [`shape_request`] for a [`Selection`] instead of a whole [`Plan`].
pub fn shape_request_selected(
    selection: Selection,
    action: &str,
    params: &mut Map<String, Value>,
    context: &Context<'_>,
) -> Result<(), RequestError> {
    for filter in [
        RequestFilter::V16,
        RequestFilter::V17,
        RequestFilter::V18,
        RequestFilter::V19,
        RequestFilter::V20,
        RequestFilter::V21,
        RequestFilter::V22,
        RequestFilter::V23,
        RequestFilter::V24,
        RequestFilter::V25,
        RequestFilter::V26,
        RequestFilter::V27,
    ] {
        if !selection.has_request(filter) {
            continue;
        }
        match filter {
            RequestFilter::V16 => request_v16(action, params),
            RequestFilter::V17 => request_v17(action, params)?,
            RequestFilter::V18 => request_v18(action, params),
            RequestFilter::V19 => request_v19(action, params),
            RequestFilter::V20 => request_v20(action, params, context.relationships)?,
            RequestFilter::V21 => request_v21(action, params),
            RequestFilter::V22 => request_v22(action, params),
            RequestFilter::V23 => request_v23(action, params),
            RequestFilter::V24 => {
                if action == "project.createStandardKey" {
                    fill(params, "keyId");
                    default_scopes(params);
                }
            }
            RequestFilter::V25 => {
                if matches!(action, "functions.createVariable" | "sites.createVariable") {
                    fill(params, "variableId");
                }
            }
            RequestFilter::V26 => {
                if action == "projects.create" {
                    for key in [
                        "description",
                        "logo",
                        "url",
                        "legalName",
                        "legalCountry",
                        "legalState",
                        "legalCity",
                        "legalAddress",
                        "legalTaxId",
                    ] {
                        params.remove(key);
                    }
                }
            }
            RequestFilter::V27 => request_v27(action, params),
        }
    }
    Ok(())
}

/// `V16`: function commands and the execution `data` field.
fn request_v16(action: &str, params: &mut Map<String, Value>) {
    match action {
        "functions.create" | "functions.update" => {
            let runtime = params.get("runtime").and_then(Value::as_str).unwrap_or_default();
            params.insert("commands".to_owned(), json!(runtime_commands(runtime)));
        }
        "functions.createExecution" => {
            let data = params.remove("data").unwrap_or_else(|| json!(""));
            params.insert("body".to_owned(), data);
        }
        _ => (),
    }
}

fn runtime_commands(runtime: &str) -> &'static str {
    const COMMANDS: &[(&str, &str)] = &[
        ("node", "npm install"),
        ("python", "pip install --no-cache-dir -r requirements.txt"),
        ("dart", "dart pub get"),
        ("php", "composer update --no-interaction --ignore-platform-reqs --optimize-autoloader --prefer-dist --no-dev"),
        ("ruby", "bundle install"),
        ("swift", "swift package resolve"),
        ("dotnet", "dotnet restore"),
    ];
    COMMANDS.iter().find_map(|(prefix, commands)| runtime.starts_with(prefix).then_some(*commands)).unwrap_or_default()
}

/// The 26 query-list endpoints V17 rewrites, plus `account.updateRecovery`.
const LEGACY_QUERY_ACTIONS: &[&str] = &[
    "account.listIdentities",
    "account.listLogs",
    "databases.list",
    "databases.listLogs",
    "databases.listCollections",
    "databases.listCollectionLogs",
    "databases.listAttributes",
    "databases.listIndexes",
    "databases.listDocuments",
    "databases.getDocument",
    "databases.listDocumentLogs",
    "functions.list",
    "functions.listDeployments",
    "functions.listExecutions",
    "migrations.list",
    "projects.list",
    "proxy.listRules",
    "storage.listBuckets",
    "storage.listFiles",
    "teams.list",
    "teams.listMemberships",
    "teams.listLogs",
    "users.list",
    "users.listLogs",
    "users.listIdentities",
    "vcs.listInstallations",
];

/// `V17`: the pre-1.5 query grammar and the duplicated recovery password.
fn request_v17(action: &str, params: &mut Map<String, Value>) -> Result<(), RequestError> {
    if action == "account.updateRecovery" {
        params.remove("passwordAgain");
        return Ok(());
    }
    if !LEGACY_QUERY_ACTIONS.contains(&action) {
        return Ok(());
    }
    let Some(Value::Array(queries)) = params.get("queries") else {
        return Ok(());
    };
    let mut parsed = Vec::with_capacity(queries.len());
    for query in queries {
        let Some(query) = query.as_str() else {
            parsed.push(query.clone());
            continue;
        };
        let value = parse_legacy_query(query).map_err(RequestError::InvalidQuery)?;
        parsed.push(json!(Value::Object(value).to_string()));
    }
    params.insert("queries".to_owned(), Value::Array(parsed));
    Ok(())
}

/// `V17::parseQuery`: turns `equal("name", "value")` into the JSON query wire form.
fn parse_legacy_query(filter: &str) -> Result<Map<String, Value>, String> {
    let chars: Vec<char> = filter.chars().collect();
    let params_start = chars.iter().position(|char| *char == '(').ok_or_else(|| "Invalid query".to_owned())?;
    let name: String = chars[..params_start].iter().collect();
    if name.contains('.') {
        return Err("Invalid query method".to_owned());
    }
    let Some(method) = QUERY_METHODS.iter().find(|method| **method == name) else {
        return Ok(Map::from_iter([("method".to_owned(), json!(name))]));
    };
    let params_end = chars.len().saturating_sub(1);
    let mut params: Vec<Value> = Vec::new();
    let mut current = String::new();
    let mut array: Vec<String> = Vec::new();
    let mut stack = 0usize;
    let mut string = None;
    let mut index = params_start + 1;
    while index < params_end {
        let char = chars[index];
        let in_string = string.is_some();
        let in_array = !in_string && stack > 0;
        if char == '\\' {
            if let Some(next) = chars.get(index + 1).copied() {
                if !matches!(next, ',' | ']' | '[' | '"' | '\'') {
                    current.push(char);
                }
                current.push(next);
            }
            index += 2;
            continue;
        }
        let escaped =
            chars.get(index.wrapping_sub(1)) == Some(&'\\') && chars.get(index.wrapping_sub(2)) != Some(&'\\');
        if matches!(char, '"' | '\'') && !escaped {
            match string {
                Some(open) if open == char => string = None,
                Some(_) => (),
                None => string = Some(char),
            }
            current.push(char);
            index += 1;
            continue;
        }
        if !in_string {
            match char {
                '[' => {
                    stack += 1;
                    index += 1;
                    continue;
                }
                ']' => {
                    stack = stack.saturating_sub(1);
                    if !current.is_empty() {
                        array.push(std::mem::take(&mut current));
                    }
                    params.push(json!(std::mem::take(&mut array)));
                    index += 1;
                    continue;
                }
                ',' => {
                    if in_array {
                        array.push(std::mem::take(&mut current));
                    } else if array.is_empty() && !current.is_empty() {
                        params.push(json!(std::mem::take(&mut current)));
                    }
                    index += 1;
                    continue;
                }
                ' ' => {
                    index += 1;
                    continue;
                }
                _ => (),
            }
        }
        current.push(char);
        index += 1;
    }
    if !current.is_empty() {
        params.push(json!(current));
    }
    let parsed: Vec<Value> = params
        .into_iter()
        .map(|param| match param {
            Value::Array(items) => Value::Array(
                items.into_iter().map(|item| parse_query_value(item.as_str().unwrap_or_default())).collect(),
            ),
            Value::String(text) => parse_query_value(&text),
            other => other,
        })
        .collect();
    Ok(legacy_query(method, &parsed))
}

/// `V17::parseValue`.
fn parse_query_value(value: &str) -> Value {
    let value = value.trim();
    match value {
        "false" => Value::Bool(false),
        "true" => Value::Bool(true),
        "null" => Value::Null,
        _ => {
            if let Ok(integer) = value.parse::<i64>() {
                return json!(integer);
            }
            if let Ok(float) = value.parse::<f64>()
                && float.is_finite()
            {
                return json!(float);
            }
            if value.starts_with('"') || value.starts_with('\'') {
                let inner = &value[1..];
                return Value::String(inner.strip_suffix(['"', '\'']).unwrap_or(inner).to_owned());
            }
            Value::String(value.to_owned())
        }
    }
}

/// `V17::toQuery`, serialized the way `Query::toArray()` + `array_filter()` leave it.
fn legacy_query(method: &str, params: &[Value]) -> Map<String, Value> {
    let mut query = Map::new();
    query.insert("method".to_owned(), json!(method));
    let attribute = params.first().map(php_string).unwrap_or_default();
    match method {
        "equal" | "notEqual" | "lessThan" | "lessThanEqual" | "greaterThan" | "greaterThanEqual" | "contains"
        | "search" | "isNull" | "isNotNull" | "startsWith" | "endsWith" => {
            if !attribute.is_empty() {
                query.insert("attribute".to_owned(), json!(attribute));
            }
            if let Some(value) = params.get(1) {
                let values = match value {
                    Value::Array(items) => items.clone(),
                    other => vec![other.clone()],
                };
                query.insert("values".to_owned(), json!(values));
            }
        }
        "between" => {
            if !attribute.is_empty() {
                query.insert("attribute".to_owned(), json!(attribute));
            }
            query.insert(
                "values".to_owned(),
                json!([params.get(1).cloned().unwrap_or(Value::Null), params.get(2).cloned().unwrap_or(Value::Null)]),
            );
        }
        "select" => {
            if let Some(values) = params.first() {
                query.insert("values".to_owned(), values.clone());
            }
        }
        "orderAsc" | "orderDesc" => {
            if !attribute.is_empty() {
                query.insert("attribute".to_owned(), json!(attribute));
            }
        }
        "limit" | "offset" | "cursorAfter" | "cursorBefore" => {
            if let Some(value) = params.first() {
                query.insert("values".to_owned(), json!([value]));
            }
        }
        _ => (),
    }
    // `array_filter()` drops empty values: an empty `values` list or a null select target.
    query.retain(|_, value| match value {
        Value::Null => false,
        Value::Array(items) => !items.is_empty(),
        _ => true,
    });
    query
}

/// PHP string cast of a parsed query value.
fn php_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(true) => "1".to_owned(),
        _ => String::new(),
    }
}

/// Every `Utopia\Query\Method` name (`crates/utopia/validators/src/query.rs:315-404`); a name
/// outside this list is kept as `{"method": name}` so validation rejects it, as the reference
/// does for methods that predate the enum.
const QUERY_METHODS: &[&str] = &[
    "equal",
    "notEqual",
    "lessThan",
    "lessThanEqual",
    "greaterThan",
    "greaterThanEqual",
    "contains",
    "containsAny",
    "notContains",
    "search",
    "notSearch",
    "isNull",
    "isNotNull",
    "between",
    "notBetween",
    "startsWith",
    "notStartsWith",
    "endsWith",
    "notEndsWith",
    "regex",
    "exists",
    "notExists",
    "crosses",
    "notCrosses",
    "distanceEqual",
    "distanceNotEqual",
    "distanceGreaterThan",
    "distanceLessThan",
    "intersects",
    "notIntersects",
    "overlaps",
    "notOverlaps",
    "touches",
    "notTouches",
    "vectorDot",
    "vectorCosine",
    "vectorEuclidean",
    "select",
    "orderDesc",
    "orderAsc",
    "orderRandom",
    "limit",
    "offset",
    "cursorAfter",
    "cursorBefore",
    "and",
    "or",
    "containsAll",
    "elemMatch",
    "relationship",
    "count",
    "countDistinct",
    "sum",
    "avg",
    "min",
    "max",
    "stddev",
    "stddevPop",
    "stddevSamp",
    "variance",
    "varPop",
    "varSamp",
    "bitAnd",
    "bitOr",
    "bitXor",
    "groupBy",
    "groupByTimeBucket",
    "having",
    "distinct",
    "join",
    "leftJoin",
    "rightJoin",
    "crossJoin",
    "fullOuterJoin",
    "naturalJoin",
    "on",
    "union",
    "unionAll",
    "jsonContains",
    "jsonNotContains",
    "jsonOverlaps",
    "jsonPath",
    "orderVectorDistance",
    "covers",
    "notCovers",
    "spatialEquals",
    "notSpatialEquals",
    "raw",
];

/// `V18`: recovery OTP and the function template branch rename.
fn request_v18(action: &str, params: &mut Map<String, Value>) {
    match action {
        "account.deleteMfaAuthenticator" => {
            params.remove("otp");
        }
        "functions.create" => {
            let version = params.remove("templateBranch").unwrap_or_else(|| json!(""));
            params.insert("templateVersion".to_owned(), version);
        }
        _ => (),
    }
}

/// `V19`: renamed query attributes, template fields, variable secrets and the build download.
fn request_v19(action: &str, params: &mut Map<String, Value>) {
    match action {
        "functions.list" => rename_query_attribute(params, "deployment", "deploymentId"),
        "functions.listDeployments" => rename_query_attribute(params, "size", "deploymentSize"),
        "proxy.listRules" => {
            rename_query_attribute(params, "resourceType", "deploymentResourceType");
            rename_query_attribute(params, "resourceId", "deploymentResourceId");
        }
        "functions.create" => {
            for key in ["templateRepository", "templateOwner", "templateRootDirectory", "templateVersion"] {
                params.remove(key);
            }
        }
        "functions.listExecutions" => {
            params.remove("search");
        }
        "project.createVariable"
        | "project.listVariables"
        | "functions.createVariable"
        | "functions.updateVariable" => {
            params.insert("secret".to_owned(), json!(false));
        }
        "functions.getDeploymentDownload" => {
            params.insert("type".to_owned(), json!("output"));
        }
        _ => (),
    }
}

fn rename_query_attribute(params: &mut Map<String, Value>, old: &str, new: &str) {
    let Some(Value::Array(queries)) = params.get_mut("queries") else { return };
    for query in queries {
        let Some(text) = query.as_str() else { continue };
        let Ok(mut decoded) = serde_json::from_str::<Value>(text) else { continue };
        if decoded["attribute"].as_str() == Some(old) {
            decoded["attribute"] = json!(new);
            *query = json!(decoded.to_string());
        }
    }
}

/// `V20`: 1.7 clients keep every related document unless they select fields.
fn request_v20(action: &str, params: &mut Map<String, Value>, relationships: &[&str]) -> Result<(), RequestError> {
    if !matches!(action, "databases.getDocument" | "databases.listDocuments") {
        return Ok(());
    }
    let queries = match params.get_mut("queries") {
        Some(Value::Array(queries)) => std::mem::take(queries),
        Some(_) => return Ok(()),
        None => Vec::new(),
    };
    let mut parsed = Vec::with_capacity(queries.len());
    for query in queries {
        let value = match &query {
            Value::String(text) if text.trim().is_empty() => continue,
            Value::String(text) => serde_json::from_str::<Value>(text)
                .map_err(|_| RequestError::InvalidQuery("Invalid query".to_owned()))?,
            Value::Object(object) if object.is_empty() => continue,
            value => value.clone(),
        };
        parsed.push(value);
    }
    let selects: Vec<usize> =
        parsed.iter().enumerate().filter(|(_, query)| query["method"] == "select").map(|(index, _)| index).collect();
    let wildcard = selects
        .iter()
        .any(|index| parsed[*index]["values"].as_array().is_some_and(|values| values.iter().any(|value| value == "*")));
    if selects.is_empty() || wildcard {
        let mut selections = vec![json!("*")];
        selections.extend(relationships.iter().map(|relationship| json!(relationship)));
        parsed.retain(|query| query["method"] != "select");
        parsed.push(json!({"method": "select", "values": selections}));
    }
    let queries = parsed.into_iter().map(|query| json!(query.to_string())).collect();
    params.insert("queries".to_owned(), Value::Array(queries));
    Ok(())
}

/// `V21`: platform ids, keys, variables, template versions and compute specifications.
fn request_v21(action: &str, params: &mut Map<String, Value>) {
    match action {
        "project.createWebPlatform" => {
            fill(params, "platformId");
            params.remove("store");
        }
        "project.updateWebPlatform" => {
            params.remove("store");
        }
        "project.createApplePlatform"
        | "project.createAndroidPlatform"
        | "project.createWindowsPlatform"
        | "project.createLinuxPlatform" => {
            fill(params, "platformId");
            params.remove("store");
            replace_platform_key(action, params);
        }
        "project.updateApplePlatform"
        | "project.updateAndroidPlatform"
        | "project.updateWindowsPlatform"
        | "project.updateLinuxPlatform" => {
            params.remove("store");
            replace_platform_key(action, params);
        }
        "project.listPlatforms" => {
            params.entry("queries").or_insert_with(|| json!([{"method": "limit", "values": [5000]}]));
        }
        "webhooks.create" => fill(params, "webhookId"),
        "project.createKey" | "organization.createProjectKey" => fill(params, "keyId"),
        "project.createVariable" => fill(params, "variableId"),
        "project.listVariables" => {
            params.entry("queries").or_insert_with(|| json!([{"method": "limit", "values": [1000]}]));
        }
        "functions.createTemplateDeployment" | "sites.createTemplateDeployment" => {
            if params.get("version").and_then(Value::as_str).is_some_and(|version| !version.is_empty()) {
                let version = params.remove("version").unwrap_or(Value::Null);
                params.insert("type".to_owned(), json!("tag"));
                params.insert("reference".to_owned(), version);
            }
        }
        "functions.create" | "sites.create" | "functions.update" | "sites.update" => {
            if let Some(specification) = params
                .get("specification")
                .filter(|value| value.as_str().is_some_and(|value| !value.is_empty()))
                .cloned()
            {
                params.insert("buildSpecification".to_owned(), specification.clone());
                params.insert("runtimeSpecification".to_owned(), specification);
                params.remove("specification");
            }
        }
        _ => (),
    }
}

fn replace_platform_key(action: &str, params: &mut Map<String, Value>) {
    let field = if action.contains("Apple") {
        "bundleIdentifier"
    } else if action.contains("Android") {
        "applicationId"
    } else if action.contains("Windows") {
        "packageIdentifierName"
    } else {
        "packageName"
    };
    let value = params
        .get(field)
        .filter(|value| !value.is_null())
        .or_else(|| params.get("key").filter(|value| !value.is_null()))
        .cloned()
        .unwrap_or(Value::Null);
    params.remove("key");
    params.remove("hostname");
    params.insert(field.to_owned(), value);
}

/// `V22`: service/protocol status, key scopes and webhook transport fields.
fn request_v22(action: &str, params: &mut Map<String, Value>) {
    match action {
        "project.updateService" => {
            rename(params, "service", "serviceId");
            rename(params, "status", "enabled");
        }
        "project.updateProtocol" => {
            rename(params, "api", "protocolId");
            rename(params, "status", "enabled");
            if params.get("protocolId").and_then(Value::as_str) == Some("realtime") {
                params.insert("protocolId".to_owned(), json!("websocket"));
            }
        }
        "project.createKey"
        | "project.updateKey"
        | "organization.createProjectKey"
        | "organization.updateProjectKey" => {
            default_scopes(params);
        }
        "webhooks.create" | "webhooks.update" => {
            for (source, target) in [("security", "tls"), ("httpUser", "authUsername"), ("httpPass", "authPassword")] {
                if let Some(value) = params.remove(source) {
                    params.insert(target.to_owned(), value);
                }
            }
        }
        _ => (),
    }
}

/// `V23`: policies, email templates and auth methods below 1.9.2.
fn request_v23(action: &str, params: &mut Map<String, Value>) {
    match action {
        "project.getEmailTemplate" | "project.deleteEmailTemplate" => rename(params, "type", "templateId"),
        "project.updateEmailTemplate" => {
            rename(params, "type", "templateId");
            rename(params, "replyTo", "replyToEmail");
        }
        "project.updateSMTP" => rename(params, "replyTo", "replyToEmail"),
        "project.updateMembershipPrivacyPolicy" => {
            params.insert("userId".to_owned(), json!(false));
            params.insert("userPhone".to_owned(), json!(false));
            rename(params, "mfa", "userMFA");
        }
        "project.updateSessionAlertPolicy" => rename(params, "alerts", "enabled"),
        "project.updateUserLimitPolicy"
        | "project.updatePasswordHistoryPolicy"
        | "project.updateSessionLimitPolicy" => {
            if let Some(limit) = params.remove("limit") {
                params.insert("total".to_owned(), if limit.as_i64() == Some(0) { Value::Null } else { limit });
            }
        }
        "project.updateAuthMethod" => {
            rename(params, "status", "enabled");
            rename(params, "method", "methodId");
        }
        _ => (),
    }
}

/// `V27`: migration `resourceId` and the `recent` JWT keyword.
fn request_v27(action: &str, params: &mut Map<String, Value>) {
    match action {
        "migrations.createCSVImport"
        | "migrations.createCSVExport"
        | "migrations.createJSONImport"
        | "migrations.createJSONExport" => migration_resource(params),
        "users.createJWT" if params.get("sessionId").and_then(Value::as_str) == Some("recent") => {
            params.insert("sessionId".to_owned(), json!("recent()"));
        }
        _ => (),
    }
}

fn migration_resource(params: &mut Map<String, Value>) {
    let Some(resource) = params.get("resourceId").and_then(Value::as_str).map(str::to_owned) else { return };
    let Some((database, collection)) = resource.split_once(':') else { return };
    let database = json!(database);
    let collection = json!(collection);
    params.entry("databaseId").or_insert(database);
    params.entry("collectionId").or_insert(collection);
    params.remove("resourceId");
}

// ---------------------------------------------------------------------------------------
// Helpers shared by both directions.
// ---------------------------------------------------------------------------------------

fn handle_list(value: &mut Value, key: &str, mut parse: impl FnMut(&mut Value)) {
    if let Some(items) = value.get_mut(key).and_then(Value::as_array_mut) {
        for item in items {
            parse(item);
        }
    }
}

fn drop_field(model: &mut Value, key: &str) {
    if let Some(object) = model.as_object_mut() {
        object.remove(key);
    }
}

fn take_or(object: &mut Map<String, Value>, key: &str, default: Value) -> Value {
    match object.remove(key) {
        None | Some(Value::Null) => default,
        Some(value) => value,
    }
}

fn rename(params: &mut Map<String, Value>, source: &str, target: &str) {
    // The reference guards every rename with `isset()`, which is false for `null`.
    if let Some(value) = params.remove(source).filter(|value| !value.is_null()) {
        params.insert(target.to_owned(), value);
    }
}

fn fill(params: &mut Map<String, Value>, key: &str) {
    params.entry(key.to_owned()).or_insert_with(|| json!("unique()"));
}

fn default_scopes(params: &mut Map<String, Value>) {
    if !params.get("scopes").is_some_and(Value::is_array) {
        params.insert("scopes".to_owned(), json!([]));
    }
}

fn ucfirst(value: &str) -> String {
    let mut chars = value.chars();
    chars.next().map_or_else(String::new, |first| first.to_uppercase().chain(chars).collect())
}

/// `app/config/auth.php` order, as the reference expansion walks it.
const AUTH_METHODS: &[(&str, &str)] = &[
    ("email-password", "emailPassword"),
    ("magic-url", "usersAuthMagicURL"),
    ("email-otp", "emailOtp"),
    ("anonymous", "anonymous"),
    ("invites", "invites"),
    ("jwt", "JWT"),
    ("phone", "phone"),
    ("passkey", "passkey"),
    ("ldap", "LDAP"),
];

/// `app/config/services.php` optional services, in config order.
const OPTIONAL_SERVICES: &[&str] = &[
    "account",
    "avatars",
    "databases",
    "tablesdb",
    "locale",
    "health",
    "project",
    "storage",
    "teams",
    "users",
    "vcs",
    "sites",
    "functions",
    "proxy",
    "graphql",
    "migrations",
    "messaging",
    "advisor",
];

/// `app/config/protocols.php` order.
const PROTOCOLS: &[&str] = &["rest", "graphql", "websocket"];

/// `app/config/oAuthProviders.php` order and names.
const OAUTH_PROVIDERS: &[(&str, &str)] = &[
    ("amazon", "Amazon"),
    ("apple", "Apple"),
    ("appwrite", "Appwrite"),
    ("atlassian", "Atlassian"),
    ("auth0", "Auth0"),
    ("authentik", "Authentik"),
    ("autodesk", "Autodesk"),
    ("bird", "Bird"),
    ("bitbucket", "BitBucket"),
    ("bitly", "Bitly"),
    ("box", "Box"),
    ("cloudflare", "Cloudflare"),
    ("dailymotion", "Dailymotion"),
    ("discord", "Discord"),
    ("disqus", "Disqus"),
    ("dropbox", "Dropbox"),
    ("etsy", "Etsy"),
    ("facebook", "Facebook"),
    ("figma", "Figma"),
    ("fusionauth", "FusionAuth"),
    ("github", "GitHub"),
    ("gitlab", "GitLab"),
    ("google", "Google"),
    ("huggingface", "Hugging Face"),
    ("instagram", "Instagram"),
    ("kakao", "Kakao"),
    ("keycloak", "Keycloak"),
    ("kick", "Kick"),
    ("line", "LINE"),
    ("linear", "Linear"),
    ("linkedin", "LinkedIn"),
    ("microsoft", "Microsoft"),
    ("naver", "Naver"),
    ("netlify", "Netlify"),
    ("notion", "Notion"),
    ("oidc", "OpenID Connect"),
    ("okta", "Okta"),
    ("patreon", "Patreon"),
    ("paypal", "PayPal"),
    ("paypalSandbox", "PayPal Sandbox"),
    ("podio", "Podio"),
    ("railway", "Railway"),
    ("reddit", "Reddit"),
    ("resend", "Resend"),
    ("roblox", "Roblox"),
    ("salesforce", "Salesforce"),
    ("slack", "Slack"),
    ("spotify", "Spotify"),
    ("strava", "Strava"),
    ("stripe", "Stripe"),
    ("tiktok", "TikTok"),
    ("tradeshift", "Tradeshift"),
    ("tradeshiftBox", "Tradeshift Sandbox"),
    ("twitch", "Twitch"),
    ("vercel", "Vercel"),
    ("vipps", "Vipps MobilePay"),
    ("vippsSandbox", "Vipps MobilePay Sandbox"),
    ("vk", "VK"),
    ("webflow", "Webflow"),
    ("wordpress", "WordPress"),
    ("workos", "WorkOS"),
    ("x", "X"),
    ("yahoo", "Yahoo"),
    ("yammer", "Yammer"),
    ("yandex", "Yandex"),
    ("zoho", "Zoho"),
    ("zoom", "Zoom"),
    ("mock", "Mock"),
    ("mock-unverified", "MockUnverified"),
    ("mock-no-email", "MockNoEmail"),
    ("mock-link-only", "MockLinkOnly"),
];
#[cfg(test)]
mod tests {
    use serde_json::{Map, Value, json};

    use super::*;

    const SERVER: &str = "2.7.2";

    fn negotiation(header: &str) -> Plan {
        Plan::negotiate(Some(header), None, SERVER)
    }

    fn response_filters(filters: &[ResponseFilter]) -> Plan {
        Plan { response_filters: filters.to_vec(), ..Plan::default() }
    }

    fn request_filters(filters: &[RequestFilter]) -> Plan {
        Plan { request_filters: filters.to_vec(), ..Plan::default() }
    }

    fn shape(filters: &[ResponseFilter], model: &str, value: Value) -> Value {
        shape_with(filters, model, value, &Context::default())
    }

    fn shape_with(filters: &[ResponseFilter], model: &str, value: Value, context: &Context<'_>) -> Value {
        let mut value = value;
        shape_response(&response_filters(filters), model, &mut value, context);
        value
    }

    fn request(filters: &[RequestFilter], action: &str, params: Value) -> Map<String, Value> {
        request_with(filters, action, params, &Context::default())
    }

    fn request_with(
        filters: &[RequestFilter],
        action: &str,
        params: Value,
        context: &Context<'_>,
    ) -> Map<String, Value> {
        let mut params = params.as_object().cloned().unwrap_or_default();
        shape_request(&request_filters(filters), action, &mut params, context).expect("request filter accepts");
        params
    }

    fn decoded(queries: &Value) -> Vec<Value> {
        queries
            .as_array()
            .expect("query list")
            .iter()
            .map(|query| serde_json::from_str(query.as_str().expect("query string")).expect("valid query json"))
            .collect()
    }

    // -----------------------------------------------------------------------------------
    // Negotiation.
    // -----------------------------------------------------------------------------------

    #[test]
    fn absent_header_selects_nothing() {
        let plan = Plan::negotiate(None, None, SERVER);
        assert!(!plan.shapes_response());
        assert!(!plan.shapes_request());
        assert!(plan.warning.is_none());
        assert!(plan.requested.is_none());
        assert!(plan.version.is_none());
        assert!(!plan.unknown);

        let project = json!({"$id": "p", "authMethods": [{"$id": "ldap", "enabled": true}]});
        let mut shaped = project.clone();
        shape_response(&plan, "project", &mut shaped, &Context::default());
        assert_eq!(shaped, project);
    }

    #[test]
    fn empty_header_falls_back_to_the_configured_default() {
        let plan = Plan::negotiate(Some(""), Some("1.9.5"), SERVER);
        assert_eq!(plan.requested.as_deref(), Some("1.9.5"));
        assert!(plan.has_response(ResponseFilter::V27));
        assert!(!plan.has_response(ResponseFilter::V26));

        let header = Plan::negotiate(Some("1.9.1"), Some("1.9.5"), SERVER);
        assert_eq!(header.requested.as_deref(), Some("1.9.1"));
        assert!(header.has_response(ResponseFilter::V23));
        assert!(header.has_request(RequestFilter::V23));
    }

    #[test]
    fn current_format_runs_only_the_newest_bound() {
        let plan = negotiation(SERVER);
        assert_eq!(plan.response_filters, vec![ResponseFilter::V30]);
        assert!(plan.request_filters.is_empty());
        assert!(plan.warning.is_none());
    }

    #[test]
    fn a_format_selects_every_bound_above_it() {
        assert_eq!(
            negotiation("1.9.5").response_filters,
            vec![ResponseFilter::V30, ResponseFilter::V29, ResponseFilter::V28, ResponseFilter::V27]
        );
        assert_eq!(
            negotiation("1.9.4").response_filters,
            vec![
                ResponseFilter::V30,
                ResponseFilter::V29,
                ResponseFilter::V28,
                ResponseFilter::V27,
                ResponseFilter::V26
            ]
        );
        // Only the bounds above the requested format run: 1.9.4 keeps V26 and V27.
        assert_eq!(negotiation("1.9.4").request_filters, vec![RequestFilter::V26, RequestFilter::V27]);
    }

    #[test]
    fn the_oldest_format_selects_every_filter_in_application_order() {
        let plan = negotiation("1.3.0");
        assert_eq!(plan.response_filters.len(), 15);
        assert_eq!(plan.response_filters.first(), Some(&ResponseFilter::V30));
        assert_eq!(plan.response_filters.last(), Some(&ResponseFilter::V16));
        assert_eq!(plan.request_filters.len(), 12);
        assert_eq!(plan.request_filters.first(), Some(&RequestFilter::V16));
        assert_eq!(plan.request_filters.last(), Some(&RequestFilter::V27));
    }

    #[test]
    fn a_newer_format_warns_and_applies_no_filter() {
        let plan = negotiation("2.8.0");
        assert_eq!(
            plan.warning.as_deref(),
            Some(
                "The current SDK is built for Appwrite 2.8.0. However, the current Appwrite server version is 2.7.2. \
                 Please downgrade your SDK to match the Appwrite version: https://appwrite.io/docs/sdks"
            )
        );
        // `version_compare("2.8.0", "2.8.0", "<")` is false for every bound.
        assert!(plan.response_filters.is_empty());
        assert!(!plan.unknown);

        // A patch above the server still gets the filters it crosses, and still warns.
        let known = negotiation("2.7.9");
        assert_eq!(known.response_filters, vec![ResponseFilter::V30]);
        assert!(known.warning.is_some());
        assert!(negotiation("2.7.1").warning.is_none());
    }

    #[test]
    fn an_unknown_format_applies_no_filter_and_warns() {
        for value in ["beta", "v2.7.2", "1.9.x", "latest"] {
            let plan = negotiation(value);
            assert!(plan.unknown, "{value} is not a version");
            assert!(plan.response_filters.is_empty(), "{value} selects no response filter");
            assert!(plan.request_filters.is_empty(), "{value} selects no request filter");
            assert!(plan.warning.is_some(), "{value} is newer than the server");
            assert!(plan.warning.as_deref().expect("warning").starts_with("The current SDK is built for Appwrite "));
        }
        assert!(Plan::negotiate(Some("beta"), None, "not-a-version").warning.is_none());
    }

    #[test]
    fn a_missing_component_sorts_below_zero() {
        // `version_compare("2.8", "2.8.0", "<")` is true.
        assert!(negotiation("2.8").has_response(ResponseFilter::V30));
        assert!(!negotiation("2.8.0").has_response(ResponseFilter::V30));
        assert!(negotiation("2.7.2.1").warning.is_some());
    }

    #[test]
    fn a_prerelease_sorts_below_its_release() {
        assert!(negotiation("2.8.0-beta").has_response(ResponseFilter::V30));
        // Build metadata does not change the version (`version_compare` ignores it here).
        assert!(!negotiation("2.8.0+build.7").has_response(ResponseFilter::V30));
        assert!(negotiation("2.0.0-rc1").has_response(ResponseFilter::V27));
        assert!(!negotiation("2.0.0").has_response(ResponseFilter::V27));
    }

    // -----------------------------------------------------------------------------------
    // Response filters: project chain (V16-V30).
    // -----------------------------------------------------------------------------------

    #[test]
    fn v30_and_v29_drop_auth_methods_the_old_sdk_cannot_decode() {
        let project = json!({"$id": "p", "authMethods": [
            {"$id": "email-password", "enabled": true},
            {"$id": "passkey", "enabled": true},
            {"$id": "ldap", "enabled": true}
        ]});
        let current = shape(&[ResponseFilter::V30], "project", project.clone());
        assert_eq!(
            current["authMethods"],
            json!([
                {"$id": "email-password", "enabled": true},
                {"$id": "passkey", "enabled": true}
            ])
        );
        let legacy = shape(&[ResponseFilter::V30, ResponseFilter::V29], "project", project);
        assert_eq!(legacy["authMethods"], json!([{"$id": "email-password", "enabled": true}]));

        let list = shape(
            &[ResponseFilter::V30, ResponseFilter::V29],
            "projectList",
            json!({
                "total": 1,
                "projects": [{"$id": "p", "authMethods": [{"$id": "passkey"}, {"$id": "email-password"}]}]
            }),
        );
        assert_eq!(list["projects"][0]["authMethods"], json!([{"$id": "email-password"}]));
    }

    #[test]
    fn v28_adds_the_empty_dev_keys_list() {
        let project = shape(&[ResponseFilter::V28], "project", json!({"$id": "p"}));
        assert_eq!(project["devKeys"], json!([]));
    }

    #[test]
    fn v27_renames_the_execution_resource_and_flattens_migrations() {
        let execution = shape(
            &[ResponseFilter::V27],
            "execution",
            json!({
                "$id": "e", "resourceId": "f", "resourceType": "functions", "status": "completed"
            }),
        );
        assert_eq!(execution, json!({"$id": "e", "functionId": "f", "status": "completed"}));

        let executions = shape(
            &[ResponseFilter::V27],
            "executionList",
            json!({
                "total": 1, "executions": [{"$id": "e", "resourceId": "f", "resourceType": "functions"}]
            }),
        );
        assert_eq!(executions["executions"][0], json!({"$id": "e", "functionId": "f"}));

        let migration = shape(
            &[ResponseFilter::V27],
            "migration",
            json!({
                "$id": "m", "resourceId": "collection", "resourceType": "documents",
                "parentResourceId": "database", "parentResourceType": "databases",
                "resourceInternalId": "1", "parentResourceInternalId": "2",
                "destinationResourceId": "d", "destinationResourceType": "documents",
                "destinationResourceInternalId": "3"
            }),
        );
        assert_eq!(migration, json!({"$id": "m", "resourceId": "database:collection", "resourceType": "databases"}));

        let untouched = shape(
            &[ResponseFilter::V27],
            "migration",
            json!({
                "$id": "m", "resourceId": "collection", "parentResourceId": "", "parentResourceType": ""
            }),
        );
        assert_eq!(untouched, json!({"$id": "m", "resourceId": "collection"}));
    }

    #[test]
    fn v26_expands_the_legacy_project_from_raw_attributes() {
        let project = json!({
            "$id": "proj",
            "name": "Project",
            "authMethods": [
                {"$id": "email-password", "enabled": true},
                {"$id": "anonymous", "enabled": false}
            ],
            "services": [{"$id": "account", "enabled": true}, {"$id": "functions", "enabled": false}],
            "protocols": [{"$id": "rest", "enabled": true}],
            "smtpReplyToEmail": "reply@example.com",
            "smtpReplyToName": "Reply"
        });
        let auths = json!({
            "limit": 5, "duration": 3600, "maxSessions": 3, "passwordHistory": 4,
            "passwordDictionary": true, "invalidateSessions": false
        });
        let metadata = json!({
            "description": "Description",
            "legalName": "Legal",
            "oAuthProviders": {"githubAppid": "gh-app", "githubEnabled": true}
        });
        let platforms = vec![json!({
            "$id": "p1", "$createdAt": "a", "$updatedAt": "b", "name": "Web",
            "type": "web", "hostname": "localhost", "key": "localhost"
        })];
        let webhooks = vec![json!({
            "$id": "w1", "$createdAt": "a", "$updatedAt": "b", "name": "Hook",
            "url": "https://example.com", "events": ["users.*.create"], "security": false,
            "httpUser": "user", "enabled": true, "logs": "", "attempts": 0
        })];
        let keys = vec![json!({
            "$id": "k1", "$createdAt": "a", "$updatedAt": "b", "name": "Key", "expire": "",
            "scopes": ["users.read"], "secret": "secret", "accessedAt": "", "sdks": []
        })];
        let raw = ProjectRaw {
            id: "proj",
            metadata: Some(&metadata),
            auths: Some(&auths),
            platforms: &platforms,
            webhooks: &webhooks,
            keys: &keys,
        };
        let context = Context { projects: &[raw], ..Context::default() };
        let project = shape_with(&[ResponseFilter::V26], "project", project, &context);

        assert_eq!(project["authEmailPassword"], json!(true));
        assert_eq!(project["authAnonymous"], json!(false));
        assert_eq!(project["authLimit"], json!(5));
        assert_eq!(project["authDuration"], json!(3600));
        assert_eq!(project["authSessionsLimit"], json!(3));
        assert_eq!(project["authPasswordHistory"], json!(4));
        assert_eq!(project["authPasswordDictionary"], json!(true));
        assert_eq!(project["authInvalidateSessions"], json!(false));
        assert_eq!(project["authCanonicalEmails"], json!(false));
        assert_eq!(project["authMockNumbers"], json!([]));
        assert!(project.get("authMethods").is_none());
        assert!(project.get("services").is_none());
        assert!(project.get("protocols").is_none());
        assert_eq!(project["serviceStatusForAccount"], json!(true));
        assert_eq!(project["serviceStatusForFunctions"], json!(false));
        assert_eq!(project["protocolStatusForRest"], json!(true));
        assert_eq!(project["protocolStatusForWebsocket"], json!(true));
        assert_eq!(project["description"], json!("Description"));
        assert_eq!(project["legalName"], json!("Legal"));
        assert_eq!(project["legalCountry"], json!(""));

        let providers = project["oAuthProviders"].as_array().expect("providers");
        assert_eq!(providers.len(), OAUTH_PROVIDERS.len());
        let github = providers.iter().find(|provider| provider["key"] == json!("github")).expect("github");
        assert_eq!(github["appId"], json!("gh-app"));
        assert_eq!(github["enabled"], json!(true));
        assert_eq!(github["secret"], json!(""));

        assert_eq!(project["platforms"][0]["key"], json!("localhost"));
        assert_eq!(project["platforms"][0]["hostname"], json!("localhost"));
        assert_eq!(project["webhooks"][0]["tls"], json!(false));
        assert_eq!(project["webhooks"][0]["authUsername"], json!("user"));
        assert_eq!(project["webhooks"][0]["secret"], json!(""));
        assert_eq!(project["keys"][0]["name"], json!("Key"));
        assert_eq!(project["keys"][0]["secret"], json!(""));
    }

    #[test]
    fn v26_selects_the_raw_project_from_a_list_and_hides_secrets() {
        let metadata = json!({"description": "Second"});
        let keys = vec![json!({"$id": "k", "name": "Key", "secret": "secret", "scopes": []})];
        let raw = ProjectRaw { id: "second", metadata: Some(&metadata), keys: &keys, ..ProjectRaw::default() };
        let context = Context { projects: &[raw], scopes: &["keys.write"], ..Context::default() };
        let list = shape_with(
            &[ResponseFilter::V26],
            "projectList",
            json!({
                "total": 2,
                "projects": [
                    {"$id": "first", "authMethods": [], "services": [], "protocols": []},
                    {"$id": "second", "authMethods": [], "services": [], "protocols": []}
                ]
            }),
            &context,
        );
        assert_eq!(list["projects"][0]["description"], json!(""));
        assert_eq!(list["projects"][1]["description"], json!("Second"));
        assert_eq!(list["projects"][1]["keys"][0]["secret"], json!("secret"));
    }

    #[test]
    fn v25_restores_the_oidc_url_casing() {
        let provider = shape(
            &[ResponseFilter::V25],
            "oAuth2Oidc",
            json!({
                "$id": "oidc", "tokenURL": "https://token", "userInfoURL": "https://user"
            }),
        );
        assert_eq!(provider["tokenUrl"], json!("https://token"));
        assert_eq!(provider["userInfoUrl"], json!("https://user"));
        assert!(provider.get("tokenURL").is_none());

        let list = shape(
            &[ResponseFilter::V25],
            "oAuth2ProviderList",
            json!({
                "total": 2,
                "providers": [
                    {"$id": "github", "tokenURL": "keep"},
                    {"$id": "oidc", "tokenURL": "https://token"}
                ]
            }),
        );
        assert_eq!(list["providers"][0]["tokenURL"], json!("keep"));
        assert_eq!(list["providers"][1]["tokenUrl"], json!("https://token"));
    }

    #[test]
    fn v24_reduces_an_ephemeral_key_to_jwt_and_project() {
        let context = Context { ephemeral_project_id: Some("proj"), ..Context::default() };
        let key = shape_with(
            &[ResponseFilter::V24],
            "ephemeralKey",
            json!({
                "$id": "k", "$createdAt": "a", "$updatedAt": "b", "name": "Key", "expire": "later",
                "sdks": ["web"], "accessedAt": "", "scopes": [], "secret": "ephemeral_token"
            }),
            &context,
        );
        // `scopes` survives V24; only the fields the old model never had are removed.
        assert_eq!(key, json!({"scopes": [], "projectId": "proj", "jwt": "ephemeral_token"}));

        let without_context = shape(&[ResponseFilter::V24], "ephemeralKey", json!({"secret": "ephemeral_token"}));
        assert_eq!(without_context, json!({"projectId": "", "jwt": "ephemeral_token"}));
    }

    #[test]
    fn v23_converts_memberships_projects_templates_and_mock_numbers() {
        assert_eq!(
            shape(&[ResponseFilter::V23], "membership", json!({"$id": "m", "userPhone": "+1", "name": "n"})),
            json!({"$id": "m", "name": "n"})
        );

        let project = shape(
            &[ResponseFilter::V23],
            "project",
            json!({
                "$id": "p", "smtpReplyToEmail": "reply@example.com", "smtpReplyToName": "Reply",
                "authMembershipsUserId": true, "authMembershipsUserPhone": true, "authMembershipsUserEmail": false
            }),
        );
        assert_eq!(project["smtpReplyTo"], json!("reply@example.com"));
        assert_eq!(project["authMembershipsUserEmail"], json!(false));
        assert!(project.get("smtpReplyToName").is_none());
        assert!(project.get("authMembershipsUserId").is_none());
        assert!(project.get("authMembershipsUserPhone").is_none());

        let template = shape(
            &[ResponseFilter::V23],
            "emailTemplate",
            json!({
                "$id": "t", "templateId": "verification", "replyToEmail": "reply@example.com",
                "replyToName": "Reply", "custom": true
            }),
        );
        assert_eq!(template, json!({"$id": "t", "type": "verification", "replyTo": "reply@example.com"}));

        let number = shape(
            &[ResponseFilter::V23],
            "mockNumber",
            json!({
                "$id": "n", "$createdAt": "a", "$updatedAt": "b", "number": "+15555550100", "name": "N"
            }),
        );
        assert_eq!(number, json!({"$id": "n", "name": "N", "phone": "+15555550100"}));
    }

    #[test]
    fn v22_restores_webhook_transport_names() {
        let webhook = shape(
            &[ResponseFilter::V22],
            "webhook",
            json!({
                "$id": "w", "tls": false, "authUsername": "user", "authPassword": "pass", "secret": "key"
            }),
        );
        assert_eq!(
            webhook,
            json!({
                "$id": "w", "security": false, "httpUser": "user", "httpPass": "pass", "signatureKey": "key"
            })
        );

        let defaults = shape(&[ResponseFilter::V22], "webhook", json!({"$id": "w"}));
        assert_eq!(defaults["security"], json!(true));
        assert_eq!(defaults["httpUser"], json!(""));
        assert_eq!(defaults["httpPass"], json!(""));
        assert_eq!(defaults["signatureKey"], json!(""));
    }

    #[test]
    fn v21_maps_platforms_users_functions_and_sequences() {
        let android = shape(
            &[ResponseFilter::V21],
            "platformAndroid",
            json!({
                "$id": "p", "$createdAt": "a", "$updatedAt": "b", "name": "Android",
                "type": "android", "applicationId": "com.example"
            }),
        );
        assert_eq!(
            android,
            json!({
                "$id": "p", "$createdAt": "a", "$updatedAt": "b", "name": "Android",
                "type": "android", "key": "com.example", "store": "", "hostname": ""
            })
        );

        let apple = shape(&[ResponseFilter::V21], "platformApple", json!({"bundleIdentifier": "com.example.app"}));
        assert_eq!(apple["key"], json!("com.example.app"));

        let web = shape(&[ResponseFilter::V21], "platformWeb", json!({"key": "localhost", "hostname": "localhost"}));
        assert_eq!(web["key"], json!("localhost"));
        assert_eq!(web["hostname"], json!("localhost"));

        let user = shape(
            &[ResponseFilter::V21],
            "user",
            json!({
                "$id": "u", "impersonator": true, "impersonatorUserId": "admin", "email": "a@b.c"
            }),
        );
        assert_eq!(user, json!({"$id": "u", "email": "a@b.c"}));

        let function = shape(
            &[ResponseFilter::V21],
            "function",
            json!({
                "$id": "f", "buildSpecification": "s-1vcpu", "runtimeSpecification": "s-1vcpu"
            }),
        );
        assert_eq!(function, json!({"$id": "f", "specification": "s-1vcpu"}));

        let existing = shape(&[ResponseFilter::V21], "site", json!({"$id": "s", "specification": "s-2vcpu"}));
        assert_eq!(existing["specification"], json!("s-2vcpu"));

        let document = shape(
            &[ResponseFilter::V21],
            "document",
            json!({
                "$id": "d", "$sequence": "42",
                "relation": {"$id": "r", "$sequence": "7.9"},
                "many": [{"$id": "m1", "$sequence": "3"}, {"plain": true}],
                "scalar": 1
            }),
        );
        assert_eq!(document["$sequence"], json!(42));
        assert_eq!(document["relation"]["$sequence"], json!(7));
        assert_eq!(document["many"][0]["$sequence"], json!(3));
        assert_eq!(document["many"][1], json!({"plain": true}));
    }

    #[test]
    fn v20_leaves_documents_unchanged() {
        let document = json!({"$id": "d", "$sequence": "42", "name": "Ada"});
        assert_eq!(shape(&[ResponseFilter::V20], "document", document.clone()), document);
    }

    #[test]
    fn v19_maps_functions_deployments_proxy_rules_and_variables() {
        let function = shape(
            &[ResponseFilter::V19],
            "function",
            json!({
                "$id": "f", "deploymentId": "d", "deploymentCreatedAt": "a",
                "latestDeploymentId": "d", "latestDeploymentCreatedAt": "a", "latestDeploymentStatus": "ready"
            }),
        );
        assert_eq!(function, json!({"$id": "f", "deployment": "d"}));

        let deployment = shape(
            &[ResponseFilter::V19],
            "deployment",
            json!({
                "$id": "d", "sourceSize": 100, "buildDuration": 5, "totalSize": 200,
                "screenshotLight": "l", "screenshotDark": "d"
            }),
        );
        assert_eq!(deployment, json!({"$id": "d", "size": 100, "buildTime": 5}));

        let rule = shape(
            &[ResponseFilter::V19],
            "proxyRule",
            json!({
                "$id": "r", "deploymentResourceType": "functions", "deploymentResourceId": "f",
                "type": "deployment", "trigger": "manual", "triggerData": "", "redirectStatusCode": 301,
                "deploymentId": "d", "deploymentVcsProviderBranch": "main"
            }),
        );
        assert_eq!(rule, json!({"$id": "r", "resourceType": "functions", "resourceId": "f"}));

        let variable = shape(&[ResponseFilter::V19], "variable", json!({"$id": "v", "secret": true, "key": "k"}));
        assert_eq!(variable, json!({"$id": "v", "key": "k"}));

        let migration = shape(&[ResponseFilter::V19], "migration", json!({"$id": "m", "resourceId": "r"}));
        assert_eq!(migration, json!({"$id": "m"}));
    }

    #[test]
    fn v18_marks_failed_executions_and_drops_newer_fields() {
        let failed = shape(
            &[ResponseFilter::V18],
            "execution",
            json!({
                "$id": "e", "status": "completed", "statusCode": 404, "scheduledAt": "later"
            }),
        );
        assert_eq!(failed, json!({"$id": "e", "status": "failed", "statusCode": 404}));

        let completed = shape(
            &[ResponseFilter::V18],
            "execution",
            json!({
                "$id": "e", "status": "completed", "statusCode": 200, "scheduledAt": "later"
            }),
        );
        assert_eq!(completed["status"], json!("completed"));

        let function = shape(
            &[ResponseFilter::V18],
            "function",
            json!({
                "$id": "f", "scopes": [], "specification": "s-1vcpu", "name": "F"
            }),
        );
        assert_eq!(function, json!({"$id": "f", "name": "F"}));

        let project = shape(
            &[ResponseFilter::V18],
            "project",
            json!({
                "$id": "p", "authMockNumbers": [], "authSessionAlerts": true, "name": "P"
            }),
        );
        assert_eq!(project, json!({"$id": "p", "name": "P"}));

        let runtime = shape(&[ResponseFilter::V18], "runtime", json!({"$id": "r", "key": "node", "name": "Node"}));
        assert_eq!(runtime, json!({"$id": "r", "name": "Node"}));
    }

    #[test]
    fn v17_restores_users_sessions_projects_and_webhooks() {
        let project = shape(
            &[ResponseFilter::V17],
            "project",
            json!({
                "$id": "p", "oAuthProviders": [{"key": "github", "name": "GitHub"}]
            }),
        );
        assert_eq!(project, json!({"$id": "p", "providers": [{"key": "github", "name": "GitHub"}]}));

        let user = shape(
            &[ResponseFilter::V17],
            "user",
            json!({
                "$id": "u", "targets": [], "mfa": true, "email": "a@b.c"
            }),
        );
        assert_eq!(user, json!({"$id": "u", "email": "a@b.c"}));

        let session = shape(
            &[ResponseFilter::V17],
            "session",
            json!({
                "$id": "s", "factors": ["email"], "secret": "secret", "provider": "email"
            }),
        );
        assert_eq!(session, json!({"$id": "s", "provider": "email"}));

        let webhook = shape(
            &[ResponseFilter::V17],
            "webhook",
            json!({
                "$id": "w", "enabled": true, "logs": "", "attempts": 0, "name": "W"
            }),
        );
        assert_eq!(webhook, json!({"$id": "w", "name": "W"}));

        let token = shape(&[ResponseFilter::V17], "token", json!({"$id": "t", "phrase": "p", "secret": "s"}));
        assert_eq!(token, json!({"$id": "t", "secret": "s"}));
    }

    #[test]
    fn v16_maps_deployments_executions_and_variables() {
        let deployment = shape(
            &[ResponseFilter::V16],
            "deployment",
            json!({
                "$id": "d", "buildLogs": "log", "buildSize": 7, "size": 100
            }),
        );
        assert_eq!(deployment, json!({"$id": "d", "buildStdout": "log", "buildStderr": "", "size": 107}));

        let execution = shape(
            &[ResponseFilter::V16],
            "execution",
            json!({
                "$id": "e", "responseStatusCode": 200, "responseBody": "body", "logs": "out", "errors": "err"
            }),
        );
        assert_eq!(
            execution,
            json!({
                "$id": "e", "statusCode": 200, "response": "body", "stdout": "out", "stderr": "err"
            })
        );

        let variable = shape(&[ResponseFilter::V16], "variable", json!({"$id": "v", "resourceId": "f"}));
        assert_eq!(variable, json!({"$id": "v", "functionId": "f"}));

        let function = shape(&[ResponseFilter::V16], "function", json!({"$id": "f", "schedule": ""}));
        assert_eq!(function, json!({"$id": "f", "schedule": "", "schedulePrevious": "", "scheduleNext": ""}));

        let project = shape(&[ResponseFilter::V16], "project", json!({"$id": "p"}));
        assert_eq!(project, json!({"$id": "p", "domains": []}));
    }

    #[test]
    fn the_full_project_chain_matches_the_1_3_contract() {
        let mut project = json!({
            "$id": "p",
            "authMethods": [{"$id": "email-password", "enabled": true}, {"$id": "ldap", "enabled": true}],
            "services": [{"$id": "account", "enabled": true}],
            "protocols": [{"$id": "rest", "enabled": true}],
            "devKeys": ["dev"],
            "smtpReplyToEmail": "reply@example.com",
            "smtpReplyToName": "Reply",
            "authMembershipsUserId": true,
            "authMockNumbers": [],
            "authSessionAlerts": true
        });
        shape_response(&negotiation("1.3.0"), "project", &mut project, &Context::default());
        assert!(project.get("authMethods").is_none());
        assert!(project.get("services").is_none());
        assert!(project.get("protocols").is_none());
        assert_eq!(project["authEmailPassword"], json!(true));
        assert_eq!(project["serviceStatusForAccount"], json!(true));
        assert!(project.get("protocolStatusForRest").is_none());
        assert!(project.get("devKeys").is_none());
        assert!(project.get("authMockNumbers").is_none());
        assert!(project.get("authSessionAlerts").is_none());
        assert!(project.get("authMembershipsUserId").is_none());
        assert_eq!(project["smtpReplyTo"], json!("reply@example.com"));
        assert!(project.get("smtpReplyToName").is_none());
        assert_eq!(project["domains"], json!([]));
        assert!(project.get("oAuthProviders").is_none());
    }

    #[test]
    fn models_without_a_reference_filter_keep_the_current_shape() {
        let models = [
            ("team", json!({"$id": "t", "name": "Team", "mfa": true, "targets": []})),
            ("teamList", json!({"total": 1, "teams": [{"$id": "t", "name": "Team"}]})),
            ("fileList", json!({"total": 1, "files": [{"$id": "f", "$sequence": "9", "name": "File"}]})),
            ("bucketList", json!({"total": 1, "buckets": [{"$id": "b", "name": "Bucket"}]})),
            ("message", json!({"$id": "m", "messageId": "1", "status": "sent"})),
            ("collection", json!({"$id": "c", "name": "Collection", "attributes": []})),
            ("tableList", json!({"total": 0, "tables": []})),
        ];
        for (model, value) in models {
            let mut shaped = value.clone();
            shape_response(&negotiation("1.3.0"), model, &mut shaped, &Context::default());
            assert_eq!(shaped, value, "{model}");
        }
    }

    // -----------------------------------------------------------------------------------
    // Request filters.
    // -----------------------------------------------------------------------------------

    #[test]
    fn v16_fills_commands_and_the_execution_body() {
        let params = request(&[RequestFilter::V16], "functions.create", json!({"runtime": "python3.12", "name": "f"}));
        assert_eq!(params["commands"], json!("pip install --no-cache-dir -r requirements.txt"));

        let params = request(&[RequestFilter::V16], "functions.create", json!({"runtime": "unknown"}));
        assert_eq!(params["commands"], json!(""));

        let params =
            request(&[RequestFilter::V16], "functions.createExecution", json!({"data": "payload", "path": "/"}));
        assert_eq!(params["body"], json!("payload"));
        assert!(params.get("data").is_none());

        let params = request(&[RequestFilter::V16], "functions.createExecution", json!({}));
        assert_eq!(params["body"], json!(""));
    }

    #[test]
    fn v17_parses_the_pre_1_5_query_grammar() {
        let plan = request_filters(&[RequestFilter::V17]);
        let mut params = json!({
            "queries": [
                "equal(\"name\", \"Ada\")",
                "orderAsc(\"name\")",
                "limit(10)",
                "select([\"name\", \"age\"])",
                "between(\"age\", 1, 10)",
                "equal(\"active\", true)",
                "equal(\"deleted\", null)",
                "equal(\"score\", 1.5)",
                "contains(\"tags\", [\"a\", \"b\"])"
            ]
        })
        .as_object()
        .cloned()
        .expect("object");
        shape_request(&plan, "databases.listDocuments", &mut params, &Context::default()).expect("parsed");
        let queries = decoded(&params["queries"]);
        assert_eq!(queries[0], json!({"method": "equal", "attribute": "name", "values": ["Ada"]}));
        assert_eq!(queries[1], json!({"method": "orderAsc", "attribute": "name"}));
        assert_eq!(queries[2], json!({"method": "limit", "values": [10]}));
        assert_eq!(queries[3], json!({"method": "select", "values": ["name", "age"]}));
        assert_eq!(queries[4], json!({"method": "between", "attribute": "age", "values": [1, 10]}));
        assert_eq!(queries[5], json!({"method": "equal", "attribute": "active", "values": [true]}));
        assert_eq!(queries[6], json!({"method": "equal", "attribute": "deleted", "values": [null]}));
        assert_eq!(queries[7], json!({"method": "equal", "attribute": "score", "values": [1.5]}));
        assert_eq!(queries[8], json!({"method": "contains", "attribute": "tags", "values": ["a", "b"]}));
    }

    #[test]
    fn v17_keeps_quoted_commas_and_unknown_methods() {
        let plan = request_filters(&[RequestFilter::V17]);
        let mut params = json!({"queries": ["equal(\"name\", \"Ada, Lovelace\")", "bogus(\"x\")"]})
            .as_object()
            .cloned()
            .expect("object");
        shape_request(&plan, "databases.listDocuments", &mut params, &Context::default()).expect("parsed");
        let queries = decoded(&params["queries"]);
        assert_eq!(queries[0]["values"], json!(["Ada, Lovelace"]));
        assert_eq!(queries[1], json!({"method": "bogus"}));
    }

    #[test]
    fn v17_rejects_invalid_queries_like_the_reference() {
        for (query, message) in [("equal", "Invalid query"), ("equal.document(1)", "Invalid query method")] {
            let plan = request_filters(&[RequestFilter::V17]);
            let mut params = json!({"queries": [query]}).as_object().cloned().expect("object");
            assert_eq!(
                shape_request(&plan, "databases.listDocuments", &mut params, &Context::default()),
                Err(RequestError::InvalidQuery(message.to_owned()))
            );
        }

        let plan = request_filters(&[RequestFilter::V17]);
        let mut params = json!({"passwordAgain": "secret", "password": "secret"}).as_object().cloned().expect("object");
        shape_request(&plan, "account.updateRecovery", &mut params, &Context::default()).expect("parsed");
        assert!(params.get("passwordAgain").is_none());
        assert_eq!(params["password"], json!("secret"));
    }

    #[test]
    fn v18_renames_the_function_template_branch() {
        let params = request(
            &[RequestFilter::V16, RequestFilter::V18],
            "functions.create",
            json!({"runtime": "node-22", "templateBranch": "v1"}),
        );
        assert_eq!(params["templateVersion"], json!("v1"));
        assert!(params.get("templateBranch").is_none());
        assert_eq!(params["commands"], json!("npm install"));

        let params = request(&[RequestFilter::V18], "functions.create", json!({"runtime": "node-22"}));
        assert_eq!(params["templateVersion"], json!(""));

        let params =
            request(&[RequestFilter::V18], "account.deleteMfaAuthenticator", json!({"otp": "123456", "type": "totp"}));
        assert!(params.get("otp").is_none());
        assert_eq!(params["type"], json!("totp"));
    }

    #[test]
    fn v19_maps_query_attributes_secrets_and_downloads() {
        let params = request(
            &[RequestFilter::V19],
            "functions.list",
            json!({"queries": ["{\"method\":\"equal\",\"attribute\":\"deployment\",\"values\":[\"d\"]}",
                "{\"method\":\"equal\",\"attribute\":\"name\",\"values\":[\"n\"]}"]}),
        );
        let queries = decoded(&params["queries"]);
        assert_eq!(queries[0]["attribute"], json!("deploymentId"));
        assert_eq!(queries[1]["attribute"], json!("name"));

        let params = request(&[RequestFilter::V19], "project.createVariable", json!({"key": "k", "value": "v"}));
        assert_eq!(params["secret"], json!(false));

        let params = request(&[RequestFilter::V19], "functions.getDeploymentDownload", json!({}));
        assert_eq!(params["type"], json!("output"));

        let params = request(
            &[RequestFilter::V19],
            "functions.create",
            json!({
                "name": "f",
                "templateRepository": "r",
                "templateOwner": "o",
                "templateRootDirectory": "/",
                "templateVersion": "v"
            }),
        );
        assert_eq!(params["name"], json!("f"));
        for key in ["templateRepository", "templateOwner", "templateRootDirectory", "templateVersion"] {
            assert!(params.get(key).is_none(), "{key} is removed");
        }
    }

    #[test]
    fn v20_restores_related_documents_for_1_7_clients() {
        let context = Context { relationships: &["tags.*", "author.*"], ..Context::default() };
        let params = request_with(
            &[RequestFilter::V17, RequestFilter::V20],
            "databases.listDocuments",
            json!({"queries": ["limit(10)"]}),
            &context,
        );
        let queries = decoded(&params["queries"]);
        assert_eq!(queries[0], json!({"method": "limit", "values": [10]}));
        assert_eq!(queries[1], json!({"method": "select", "values": ["*", "tags.*", "author.*"]}));

        let params = request_with(
            &[RequestFilter::V20],
            "databases.listDocuments",
            json!({"queries": ["{\"method\":\"select\",\"values\":[\"name\"]}"]}),
            &context,
        );
        let queries = decoded(&params["queries"]);
        assert_eq!(queries, vec![json!({"method": "select", "values": ["name"]})]);

        let params = request_with(
            &[RequestFilter::V20],
            "databases.getDocument",
            json!({"queries": ["{\"method\":\"select\",\"values\":[\"*\"]}"]}),
            &context,
        );
        let queries = decoded(&params["queries"]);
        assert_eq!(queries[0], json!({"method": "select", "values": ["*", "tags.*", "author.*"]}));
    }

    #[test]
    fn v21_fills_ids_and_maps_platform_and_specification_fields() {
        let params = request(
            &[RequestFilter::V21],
            "project.createAndroidPlatform",
            json!({"name": "Android", "key": "com.example", "store": "play", "hostname": "example"}),
        );
        assert_eq!(params["applicationId"], json!("com.example"));
        assert_eq!(params["platformId"], json!("unique()"));
        for key in ["key", "store", "hostname"] {
            assert!(params.get(key).is_none(), "{key} is removed");
        }

        let params = request(
            &[RequestFilter::V21],
            "project.updateWebPlatform",
            json!({"platformId": "p", "key": "localhost", "hostname": "localhost", "store": ""}),
        );
        assert_eq!(params["key"], json!("localhost"));
        assert!(params.get("store").is_none());

        let params = request(&[RequestFilter::V21], "project.createKey", json!({"name": "k"}));
        assert_eq!(params["keyId"], json!("unique()"));

        let params = request(&[RequestFilter::V21], "webhooks.create", json!({"name": "w"}));
        assert_eq!(params["webhookId"], json!("unique()"));

        let params = request(&[RequestFilter::V21], "project.createVariable", json!({"key": "k"}));
        assert_eq!(params["variableId"], json!("unique()"));

        let params = request(&[RequestFilter::V21], "project.listVariables", json!({}));
        assert_eq!(params["queries"], json!([{"method": "limit", "values": [1000]}]));

        let params = request(&[RequestFilter::V21], "project.listPlatforms", json!({}));
        assert_eq!(params["queries"], json!([{"method": "limit", "values": [5000]}]));

        let params = request(&[RequestFilter::V21], "functions.create", json!({"specification": "s-1vcpu-512mb"}));
        assert_eq!(params["buildSpecification"], json!("s-1vcpu-512mb"));
        assert_eq!(params["runtimeSpecification"], json!("s-1vcpu-512mb"));
        assert!(params.get("specification").is_none());

        let params = request(&[RequestFilter::V21], "sites.createTemplateDeployment", json!({"version": "v1"}));
        assert_eq!(params["type"], json!("tag"));
        assert_eq!(params["reference"], json!("v1"));
        assert!(params.get("version").is_none());
    }

    #[test]
    fn v22_renames_webhook_transport_and_service_status() {
        let params = request(
            &[RequestFilter::V22],
            "webhooks.create",
            json!({"name": "w", "security": true, "httpUser": "user", "httpPass": "pass"}),
        );
        assert_eq!(params["tls"], json!(true));
        assert_eq!(params["authUsername"], json!("user"));
        assert_eq!(params["authPassword"], json!("pass"));
        for key in ["security", "httpUser", "httpPass"] {
            assert!(params.get(key).is_none(), "{key} is removed");
        }

        let params =
            request(&[RequestFilter::V22], "project.updateProtocol", json!({"api": "realtime", "status": true}));
        assert_eq!(params["protocolId"], json!("websocket"));
        assert_eq!(params["enabled"], json!(true));

        let params =
            request(&[RequestFilter::V22], "project.updateService", json!({"service": "storage", "status": false}));
        assert_eq!(params["serviceId"], json!("storage"));
        assert_eq!(params["enabled"], json!(false));

        let params = request(&[RequestFilter::V22], "project.createKey", json!({"scopes": "users.read"}));
        assert_eq!(params["scopes"], json!([]));
    }

    #[test]
    fn v23_maps_policies_templates_and_limits() {
        let params = request(
            &[RequestFilter::V23],
            "project.updateEmailTemplate",
            json!({"type": "verification", "replyTo": "reply@example.com", "replyToName": "Reply"}),
        );
        assert_eq!(params["templateId"], json!("verification"));
        assert_eq!(params["replyToEmail"], json!("reply@example.com"));

        let params = request(&[RequestFilter::V23], "project.updateUserLimitPolicy", json!({"limit": 0}));
        assert_eq!(params["total"], Value::Null);

        let params = request(&[RequestFilter::V23], "project.updateSessionLimitPolicy", json!({"limit": 5}));
        assert_eq!(params["total"], json!(5));

        let params = request(&[RequestFilter::V23], "project.updateMembershipPrivacyPolicy", json!({"mfa": true}));
        assert_eq!(params["userMFA"], json!(true));
        assert_eq!(params["userId"], json!(false));
        assert_eq!(params["userPhone"], json!(false));

        let params = request(
            &[RequestFilter::V23],
            "project.updateAuthMethod",
            json!({"method": "email-password", "status": false}),
        );
        assert_eq!(params["methodId"], json!("email-password"));
        assert_eq!(params["enabled"], json!(false));

        let params = request(&[RequestFilter::V23], "project.updateSessionAlertPolicy", json!({"alerts": true}));
        assert_eq!(params["enabled"], json!(true));
    }

    #[test]
    fn v24_fills_the_standard_key_id_and_scopes() {
        let params = request(&[RequestFilter::V24], "project.createStandardKey", json!({"name": "k"}));
        assert_eq!(params["keyId"], json!("unique()"));
        assert_eq!(params["scopes"], json!([]));

        let params = request(&[RequestFilter::V24], "project.createStandardKey", json!({"scopes": ["users.read"]}));
        assert_eq!(params["scopes"], json!(["users.read"]));

        let params = request(&[RequestFilter::V24], "webhooks.create", json!({"name": "w"}));
        assert!(params.get("keyId").is_none(), "only standard keys get an id");
    }

    #[test]
    fn v25_fills_the_variable_id() {
        let params = request(&[RequestFilter::V25], "functions.createVariable", json!({"key": "k"}));
        assert_eq!(params["variableId"], json!("unique()"));
        let params = request(&[RequestFilter::V25], "sites.createVariable", json!({}));
        assert_eq!(params["variableId"], json!("unique()"));
        let params = request(&[RequestFilter::V25], "functions.updateVariable", json!({}));
        assert!(params.get("variableId").is_none());
    }

    #[test]
    fn v26_strips_project_metadata_1_9_5_clients_cannot_send() {
        let params = request(
            &[RequestFilter::V26],
            "projects.create",
            json!({
                "name": "Project", "teamId": "t", "region": "default",
                "description": "d", "logo": "l", "url": "u", "legalName": "n",
                "legalCountry": "c", "legalState": "s", "legalCity": "ci",
                "legalAddress": "a", "legalTaxId": "t"
            }),
        );
        assert_eq!(params["name"], json!("Project"));
        for key in [
            "description",
            "logo",
            "url",
            "legalName",
            "legalCountry",
            "legalState",
            "legalCity",
            "legalAddress",
            "legalTaxId",
        ] {
            assert!(params.get(key).is_none(), "{key} is removed");
        }
    }

    #[test]
    fn v27_splits_migration_resources_and_parenthesises_recent() {
        let params =
            request(&[RequestFilter::V27], "migrations.createCSVImport", json!({"resourceId": "database:collection"}));
        assert_eq!(params["databaseId"], json!("database"));
        assert_eq!(params["collectionId"], json!("collection"));
        assert!(params.get("resourceId").is_none());

        let params = request(
            &[RequestFilter::V27],
            "migrations.createJSONImport",
            json!({"resourceId": "database", "databaseId": "explicit"}),
        );
        assert_eq!(
            params,
            json!({"resourceId": "database", "databaseId": "explicit"}).as_object().cloned().expect("object")
        );

        let params = request(&[RequestFilter::V27], "users.createJWT", json!({"sessionId": "recent"}));
        assert_eq!(params["sessionId"], json!("recent()"));

        let params = request(&[RequestFilter::V27], "users.createJWT", json!({"sessionId": "abc"}));
        assert_eq!(params["sessionId"], json!("abc"));
    }

    #[test]
    fn the_full_request_chain_matches_the_legacy_write_contract() {
        let params = request(
            &[
                RequestFilter::V16,
                RequestFilter::V17,
                RequestFilter::V18,
                RequestFilter::V19,
                RequestFilter::V20,
                RequestFilter::V21,
                RequestFilter::V22,
                RequestFilter::V23,
                RequestFilter::V24,
            ],
            "project.createStandardKey",
            json!({"name": "Key"}),
        );
        assert_eq!(params["keyId"], json!("unique()"));
        assert_eq!(params["scopes"], json!([]));

        let params = request(
            &[RequestFilter::V16, RequestFilter::V17, RequestFilter::V18, RequestFilter::V19],
            "functions.createExecution",
            json!({"data": "payload", "runtime": "python"}),
        );
        assert_eq!(params["body"], json!("payload"));
    }

    #[test]
    fn matches_the_reference_filter_unit_vectors() {
        // tests/unit/Utopia/Request/Filters/V17Test.php
        let plan = request_filters(&[RequestFilter::V17]);
        let mut params = json!({
            "queries": [
                "cursorAfter(\"exampleId\")",
                "search(\"name\", [\"example\"])",
                "isNotNull(\"name\")",
                "bogus(\"title\", \"x\")",
                "equal(\"title\", [\"x\"])"
            ]
        })
        .as_object()
        .cloned()
        .expect("object");
        shape_request(&plan, "databases.getDocument", &mut params, &Context::default()).expect("parsed");
        assert_eq!(
            params["queries"],
            json!([
                "{\"method\":\"cursorAfter\",\"values\":[\"exampleId\"]}",
                "{\"method\":\"search\",\"attribute\":\"name\",\"values\":[\"example\"]}",
                "{\"method\":\"isNotNull\",\"attribute\":\"name\"}",
                "{\"method\":\"bogus\"}",
                "{\"method\":\"equal\",\"attribute\":\"title\",\"values\":[\"x\"]}"
            ])
        );

        // tests/unit/Utopia/Response/Filters/V16Test.php: a deployment without buildSize keeps size.
        let deployment = shape(&[ResponseFilter::V16], "deployment", json!({"size": 20}));
        assert_eq!(deployment, json!({"size": 20}));
        let deployment = shape(&[ResponseFilter::V16], "deployment", json!({"size": 20, "buildSize": 40}));
        assert_eq!(deployment, json!({"size": 60}));

        // tests/unit/Utopia/Response/Filters/V21Test.php: buildSpecification wins even when empty.
        let function = shape(
            &[ResponseFilter::V21],
            "function",
            json!({"buildSpecification": "", "runtimeSpecification": "s-1vcpu-256mb"}),
        );
        assert_eq!(function, json!({"specification": ""}));
        let function = shape(&[ResponseFilter::V21], "function", json!({"runtimeSpecification": "s-1vcpu-256mb"}));
        assert_eq!(function, json!({"specification": null}));

        // tests/unit/Utopia/Response/Filters/V27Test.php: a root migration keeps its own resource.
        let migration = shape(
            &[ResponseFilter::V27],
            "migration",
            json!({
                "$id": "migration", "resourceId": "database", "resourceInternalId": "10",
                "resourceType": "database", "parentResourceId": "", "parentResourceInternalId": "",
                "parentResourceType": "", "destinationResourceId": "",
                "destinationResourceInternalId": "", "destinationResourceType": ""
            }),
        );
        assert_eq!(migration, json!({"$id": "migration", "resourceId": "database", "resourceType": "database"}));

        // tests/unit/Utopia/Response/Filters/V26Test.php: key webhook credentials stay write-only.
        let keys = vec![json!({"$id": "key", "name": "Key", "secret": "standard_secret"})];
        let webhooks = vec![json!({"$id": "webhook", "httpUser": "user", "httpPass": "password", "signatureKey": "s"})];
        let raw = ProjectRaw { id: "project", keys: &keys, webhooks: &webhooks, ..ProjectRaw::default() };
        let read = Context { projects: &[raw], scopes: &["project.read"], ..Context::default() };
        let project = shape_with(&[ResponseFilter::V26], "project", json!({"$id": "project"}), &read);
        assert_eq!(project["keys"][0]["secret"], json!(""));
        assert_eq!(project["webhooks"][0]["authUsername"], json!("user"));
        assert_eq!(project["webhooks"][0]["authPassword"], json!(""));
        assert_eq!(project["webhooks"][0]["secret"], json!(""));

        let write = Context { projects: &[raw], scopes: &["project.read", "keys.write"], ..Context::default() };
        let project = shape_with(&[ResponseFilter::V26], "project", json!({"$id": "project"}), &write);
        assert_eq!(project["keys"][0]["secret"], json!("standard_secret"));

        let organization = Context {
            projects: &[raw],
            scopes: &["projects.read", "organization.projects.keys.write"],
            ..Context::default()
        };
        let project = shape_with(&[ResponseFilter::V26], "project", json!({"$id": "project"}), &organization);
        assert_eq!(project["keys"][0]["secret"], json!("standard_secret"));
    }

    #[test]
    fn a_current_format_leaves_requests_untouched() {
        let params = json!({"data": "payload", "queries": ["equal(\"name\",\"Ada\")"], "key": "k"});
        let mut untouched = params.as_object().cloned().expect("object");
        shape_request(&negotiation(SERVER), "functions.createExecution", &mut untouched, &Context::default())
            .expect("no filter");
        assert_eq!(Value::Object(untouched), params);
    }
}
