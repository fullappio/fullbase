//! Shared compute response models, machine specifications and deployment status contract.
//!
//! This module is compiled into both the Worker (`wasm32`) and the migration
//! binary (host). It owns the four public response models the compute routes
//! emit and the nine machine specifications the reference exposes through
//! `/v1/functions/specifications` and `/v1/sites/specifications`.
//!
//! The model table mirrors `Appwrite\Utopia\Response\Model\{Func,Site,
//! Deployment,Variable}` field for field, including the optional rules whose
//! reference default is `null` (`interval`, `adapter`, `fallbackFile`). Response
//! shaping only emits keys present in the table, so importer data cannot leak a
//! `$permissions`, `$sequence` or other internal field into a response.
//!
//! The specification table and the field validators are the canonical contract
//! for the compute writes; the route handlers and plan descriptors still carry
//! their inline copies, so a few shared helpers have no caller in this tree
//! yet. They are kept warning-free until those call sites adopt them.
#![allow(dead_code)]

use std::sync::LazyLock;

use serde_json::{Map, Value};

pub const FUNCTION: &str = "function";
pub const SITE: &str = "site";
pub const DEPLOYMENT: &str = "deployment";
pub const VARIABLE: &str = "variable";

/// The registered response models, in reference declaration order.
pub const MODELS: [&str; 4] = [FUNCTION, SITE, DEPLOYMENT, VARIABLE];

/// The nine machine sizes from `app/config/specifications.php`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Specification {
    pub slug: &'static str,
    pub cpus: f64,
    pub memory: u32,
}

pub const SPECIFICATIONS: [Specification; 9] = [
    Specification { slug: "s-0.5vcpu-512mb", cpus: 0.5, memory: 512 },
    Specification { slug: "s-1vcpu-512mb", cpus: 1.0, memory: 512 },
    Specification { slug: "s-1vcpu-1gb", cpus: 1.0, memory: 1024 },
    Specification { slug: "s-2vcpu-2gb", cpus: 2.0, memory: 2048 },
    Specification { slug: "s-2vcpu-4gb", cpus: 2.0, memory: 4096 },
    Specification { slug: "s-4vcpu-4gb", cpus: 4.0, memory: 4096 },
    Specification { slug: "s-4vcpu-8gb", cpus: 4.0, memory: 8192 },
    Specification { slug: "s-8vcpu-4gb", cpus: 8.0, memory: 4096 },
    Specification { slug: "s-8vcpu-8gb", cpus: 8.0, memory: 8192 },
];

/// `APP_COMPUTE_SPECIFICATION_DEFAULT`: runtime executions and function builds.
pub const DEFAULT_SPECIFICATION: &str = "s-1vcpu-512mb";
/// `APP_SITES_BUILD_SPECIFICATION_DEFAULT`: site builds prefer this size.
pub const DEFAULT_SITE_BUILD_SPECIFICATION: &str = "s-2vcpu-2gb";
pub const MIN_CPUS: f64 = 0.5;
pub const MAX_CPUS: f64 = 8.0;
pub const MIN_MEMORY: u32 = 512;
pub const MAX_MEMORY: u32 = 8192;

impl Specification {
    /// Parses a slug. Only the nine reference sizes are valid; the slug is the
    /// lookup key, not a pattern to be split.
    pub fn parse(slug: &str) -> Option<&'static Specification> {
        SPECIFICATIONS.iter().find(|specification| specification.slug == slug)
    }

    pub fn size(slug: &str) -> Option<(f64, u32)> {
        Self::parse(slug).map(|specification| (specification.cpus, specification.memory))
    }

    /// Host limits use `0` as "unlimited", like `_APP_COMPUTE_CPUS` and
    /// `_APP_COMPUTE_MEMORY` in `Compute\Validator\Specification`.
    pub fn within(self, max_cpus: f64, max_memory: u32) -> bool {
        (max_cpus == 0.0 || self.cpus <= max_cpus) && (max_memory == 0 || self.memory <= max_memory)
    }
}

pub fn specifications(max_cpus: f64, max_memory: u32) -> impl Iterator<Item = &'static Specification> {
    SPECIFICATIONS.iter().filter(move |specification| specification.within(max_cpus, max_memory))
}

pub fn allowed_slugs(max_cpus: f64, max_memory: u32) -> Vec<&'static str> {
    specifications(max_cpus, max_memory).map(|specification| specification.slug).collect()
}

/// The runtime metadata value for a deployment. Unknown or absent slugs use the
/// reference default (`s-1vcpu-512mb`) rather than the smallest size: an old
/// deployment without a recorded specification ran with the default.
pub fn runtime_size(slug: Option<&str>) -> (f64, u32) {
    slug.and_then(Specification::parse)
        .or_else(|| Specification::parse(DEFAULT_SPECIFICATION))
        .map_or((0.5, 512), |specification| (specification.cpus, specification.memory))
}

/// The exact `Compute\Validator\Specification::getDescription()` text.
pub fn specification_error(allowed: &[&str]) -> String {
    format!("Specification must be one of: {}", allowed.join(", "))
}

/// Mirrors `Compute\Base::getDefaultSpecification()`.
///
/// `plan` is the project's plan list for the field, or `None` when the plan has
/// no list. A plan list admits only its slugs and picks the smallest admitted
/// size; no list admits every host-supported size and picks the largest. A
/// limited set that excludes every host-supported size falls back to the
/// caller's reference default.
pub fn default_specification(
    plan: Option<&[&str]>,
    max_cpus: f64,
    max_memory: u32,
    fallback: &'static str,
    prefer_fallback: bool,
) -> &'static str {
    let allowed: Vec<&'static Specification> = specifications(max_cpus, max_memory)
        .filter(|specification| plan.is_none_or(|plan| plan.contains(&specification.slug)))
        .collect();
    if allowed.is_empty() {
        return fallback;
    }
    if prefer_fallback && plan.is_none() && allowed.iter().any(|specification| specification.slug == fallback) {
        return fallback;
    }
    if plan.is_none() {
        return allowed[allowed.len() - 1].slug;
    }
    allowed[0].slug
}

pub const NAME_MAX: usize = 128;
pub const DESCRIPTION_MAX: usize = 1024;
pub const ENTRYPOINT_MAX: usize = 1028;
pub const COMMANDS_MAX: usize = 8192;
pub const SITE_COMMAND_MAX: usize = 8192;
pub const FALLBACK_FILE_MAX: usize = 255;
pub const EXECUTE_MAX: usize = 100;
pub const SCOPES_MAX: usize = 200;
pub const PROVIDER_PATTERNS_MAX: usize = 100;
pub const PROVIDER_PATTERN_MAX: usize = 128;
pub const DEPLOYMENT_RETENTION_MAX: i64 = 36_500;
pub const FUNCTION_TIMEOUT_DEFAULT: i64 = 15;
pub const FUNCTION_TIMEOUT_MAX: i64 = 900;
pub const SITE_TIMEOUT_DEFAULT: i64 = 30;
pub const SITE_TIMEOUT_MAX: i64 = 30;
/// `Response\Model\{Func,Site}` declare `timeout` default 15. The create
/// endpoint defaults a site to 30 seconds, so the model default is separate.
pub const MODEL_TIMEOUT_DEFAULT: i64 = 15;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ValidationError {
    /// A bad request parameter: `invalid_parameter()` emits
    /// `general_argument_invalid` with `Invalid \`field\` param: message`.
    Parameter { field: &'static str, message: String },
    /// A semantic failure with its own status, type and unwrapped message.
    Api { status: u16, code: &'static str, message: String },
}

impl ValidationError {
    pub fn parameter(field: &'static str, message: impl Into<String>) -> Self {
        Self::Parameter { field, message: message.into() }
    }

    pub fn api(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self::Api { status, code, message: message.into() }
    }

    pub fn field(&self) -> Option<&'static str> {
        match self {
            Self::Parameter { field, .. } => Some(field),
            Self::Api { .. } => None,
        }
    }

    pub fn status(&self) -> u16 {
        match self {
            Self::Parameter { .. } => 400,
            Self::Api { status, .. } => *status,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::Parameter { .. } => "general_argument_invalid",
            Self::Api { code, .. } => code,
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Parameter { message, .. } | Self::Api { message, .. } => message,
        }
    }
}

impl std::fmt::Display for ValidationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Parameter { field, message } => write!(formatter, "Invalid `{field}` param: {message}"),
            Self::Api { status, code, message } => write!(formatter, "{status} {code}: {message}"),
        }
    }
}

pub fn text_message(max: usize) -> String {
    format!("Value must be a valid string and at most {max} chars")
}

pub fn range_message(min: i64, max: i64) -> String {
    format!("Value must be at least {min} and no greater than {max}")
}

pub fn array_message(max: usize) -> String {
    format!("Value must be a valid array with at most {max} elements")
}

pub const RUNTIME_MESSAGE: &str = "Value must be a supported runtime";
pub const FRAMEWORK_MESSAGE: &str = "Value must be a supported framework";
pub const ADAPTER_MESSAGE: &str = "Value must be static or ssr";
pub const BOOLEAN_MESSAGE: &str = "Value must be a valid boolean";

pub fn validate_name(value: &Value) -> Result<(), ValidationError> {
    value.as_str().filter(|name| !name.is_empty() && name.chars().count() <= NAME_MAX).map(|_| ()).ok_or_else(|| {
        ValidationError::parameter("name", format!("Value must be a valid string between 1 and {NAME_MAX} chars"))
    })
}

pub fn validate_text(field: &'static str, value: &Value, max: usize) -> Result<(), ValidationError> {
    value
        .as_str()
        .filter(|text| text.chars().count() <= max)
        .map(|_| ())
        .ok_or_else(|| ValidationError::parameter(field, text_message(max)))
}

pub fn validate_range(field: &'static str, value: &Value, min: i64, max: i64) -> Result<(), ValidationError> {
    value
        .as_i64()
        .filter(|number| (min..=max).contains(number))
        .map(|_| ())
        .ok_or_else(|| ValidationError::parameter(field, range_message(min, max)))
}

pub fn validate_boolean(field: &'static str, value: &Value) -> Result<(), ValidationError> {
    value.is_boolean().then_some(()).ok_or_else(|| ValidationError::parameter(field, BOOLEAN_MESSAGE))
}

/// A bounded array of strings. `valid` is the item rule; the response message
/// only names the element cap, exactly like the reference `ArrayList`.
pub fn validate_strings(
    field: &'static str,
    value: &Value,
    max: usize,
    valid: impl Fn(&str) -> bool,
) -> Result<(), ValidationError> {
    value
        .as_array()
        .filter(|values| values.len() <= max && values.iter().all(|value| value.as_str().is_some_and(&valid)))
        .map(|_| ())
        .ok_or_else(|| ValidationError::parameter(field, array_message(max)))
}

pub fn validate_specification(
    field: &'static str,
    value: &Value,
    allowed: &[&'static str],
) -> Result<(), ValidationError> {
    value
        .as_str()
        .filter(|slug| allowed.contains(slug))
        .map(|_| ())
        .ok_or_else(|| ValidationError::parameter(field, specification_error(allowed)))
}

pub fn validate_runtime(
    field: &'static str,
    value: &Value,
    supported: impl Fn(&str) -> bool,
) -> Result<(), ValidationError> {
    value
        .as_str()
        .filter(|runtime| supported(runtime))
        .map(|_| ())
        .ok_or_else(|| ValidationError::parameter(field, RUNTIME_MESSAGE))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeploymentStatus {
    Waiting,
    Processing,
    Building,
    Ready,
    Canceled,
    Failed,
}

impl DeploymentStatus {
    pub const ALL: [Self; 6] =
        [Self::Waiting, Self::Processing, Self::Building, Self::Ready, Self::Canceled, Self::Failed];

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "waiting" => Some(Self::Waiting),
            "processing" => Some(Self::Processing),
            "building" => Some(Self::Building),
            "ready" => Some(Self::Ready),
            "canceled" => Some(Self::Canceled),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Processing => "processing",
            Self::Building => "building",
            Self::Ready => "ready",
            Self::Canceled => "canceled",
            Self::Failed => "failed",
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Ready | Self::Canceled | Self::Failed)
    }

    /// A ready or failed build cannot be canceled (`build_already_completed`);
    /// canceling an already canceled build is idempotent in the reference.
    pub fn can_cancel(self) -> bool {
        !matches!(self, Self::Ready | Self::Failed)
    }

    /// The build state machine. `canceled` is reachable from every live state
    /// and only maps to itself (idempotent cancel).
    pub fn can_transition(self, next: Self) -> bool {
        match (self, next) {
            (Self::Waiting, Self::Processing | Self::Building | Self::Canceled | Self::Failed) => true,
            (Self::Processing, Self::Building | Self::Ready | Self::Canceled | Self::Failed) => true,
            (Self::Building, Self::Ready | Self::Canceled | Self::Failed) => true,
            (Self::Canceled, Self::Canceled) => true,
            _ => false,
        }
    }
}

/// `latestDeploymentStatus` is empty until a deployment exists, otherwise one
/// of the six reference statuses.
pub fn valid_deployment_status(value: &str, allow_empty: bool) -> bool {
    (allow_empty && value.is_empty()) || DeploymentStatus::parse(value).is_some()
}

static MODELS_JSON: LazyLock<Value> = LazyLock::new(|| {
    let models: Value =
        serde_json::from_str(include_str!("compute_models.json")).expect("valid Appwrite compute response model JSON");
    validate_registry(&models).unwrap_or_else(|error| panic!("invalid Appwrite compute response models: {error}"));
    models
});

/// Fails the process on the first model-table mistake instead of serving a
/// response with a missing key or an internal field. This is a contract check,
/// not input validation: the table is embedded at compile time.
fn validate_registry(models: &Value) -> Result<(), String> {
    let models = models.as_object().ok_or("model registry is not an object")?;
    let expected: Vec<&str> = MODELS.to_vec();
    if models.len() != expected.len() {
        return Err(format!("model registry has {} entries, expected {}", models.len(), expected.len()));
    }
    for model in expected {
        let fields = models.get(model).and_then(Value::as_object).ok_or_else(|| format!("missing model {model}"))?;
        for field in ["$id", "$createdAt", "$updatedAt"] {
            match fields.get(field) {
                Some(Value::String(_)) => (),
                Some(_) => return Err(format!("{model}.{field} must be a string default")),
                None => return Err(format!("{model} is missing {field}")),
            }
        }
        if fields.contains_key("$permissions") {
            return Err(format!("{model} must not expose $permissions"));
        }
        for (field, default) in fields {
            if !valid_default(default) {
                return Err(format!("{model}.{field} has an unsupported default type"));
            }
            if default.is_array()
                && field != "vars"
                && !default.as_array().is_some_and(|values| values.iter().all(Value::is_string))
            {
                return Err(format!("{model}.{field} must be an array of strings"));
            }
        }
        if let Some(timeout) = fields.get("timeout") {
            if timeout.as_i64() != Some(MODEL_TIMEOUT_DEFAULT) {
                return Err(format!("{model}.timeout must default to {MODEL_TIMEOUT_DEFAULT}"));
            }
        }
        if model == FUNCTION || model == SITE {
            for field in ["buildSpecification", "runtimeSpecification"] {
                let slug = fields
                    .get(field)
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("{model}.{field} must be a string"))?;
                Specification::parse(slug)
                    .ok_or_else(|| format!("{model}.{field} is not a registered specification"))?;
            }
            let latest = fields
                .get("latestDeploymentStatus")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{model}.latestDeploymentStatus must be a string"))?;
            if !valid_deployment_status(latest, true) {
                return Err(format!("{model}.latestDeploymentStatus is not a deployment status"));
            }
            if let Some(interval) = fields.get("interval")
                && !(interval.is_null() || interval.as_i64().is_some())
            {
                return Err(format!("{model}.interval must be an integer or null"));
            }
        }
        if model == DEPLOYMENT {
            let status = fields.get("status").and_then(Value::as_str).ok_or("deployment.status must be a string")?;
            if !valid_deployment_status(status, true) {
                return Err("deployment.status is not a deployment status".to_owned());
            }
        }
        if model == SITE {
            for field in ["adapter", "fallbackFile"] {
                match fields.get(field) {
                    Some(Value::Null | Value::String(_)) => (),
                    _ => return Err(format!("site.{field} must be a string or null")),
                }
            }
        }
        if model == VARIABLE {
            if fields.get("secret").and_then(Value::as_bool) != Some(false) {
                return Err("variable.secret must default to false".to_owned());
            }
        }
    }
    Ok(())
}

fn valid_default(value: &Value) -> bool {
    match value {
        Value::Null | Value::String(_) | Value::Bool(_) => true,
        Value::Number(number) => number.is_i64() || number.is_u64(),
        Value::Array(values) => values.iter().all(valid_default),
        Value::Object(_) => false,
    }
}

pub fn defaults(model: &str) -> &'static Map<String, Value> {
    MODELS_JSON
        .get(model)
        .and_then(Value::as_object)
        .unwrap_or_else(|| panic!("unregistered compute response model: {model}"))
}

/// Shapes a stored/importer document as the public response model: only model
/// fields survive, values keep the model's declared type, `vars` is recursively
/// shaped (with secret values removed) and `$` timestamps stay strings.
#[cfg(not(target_arch = "wasm32"))]
pub fn document(model: &str, input: &Map<String, Value>) -> Map<String, Value> {
    defaults(model)
        .iter()
        .map(|(field, default)| {
            let value = match input.get(field) {
                Some(Value::Array(vars)) if field == "vars" => {
                    let vars = vars.iter().filter_map(Value::as_object).map(variable).collect();
                    Value::Array(vars)
                }
                Some(Value::Array(items)) if default.is_array() => {
                    Value::Array(items.iter().filter(|value| value.is_string()).cloned().collect())
                }
                Some(value) if matches_type(field, default, value) => value.clone(),
                _ => default.clone(),
            };
            (field.clone(), value)
        })
        .collect()
}

#[cfg(not(target_arch = "wasm32"))]
fn variable(input: &Map<String, Value>) -> Value {
    let mut safe = document(VARIABLE, input);
    if !matches!(input.get("secret"), None | Some(Value::Null | Value::Bool(false))) {
        safe.insert("secret".to_owned(), Value::Bool(true));
        // `Variable::filter()` + `Response::output()`: the rule default `''`.
        safe.insert("value".to_owned(), Value::String(String::new()));
    }
    Value::Object(safe)
}

#[cfg(not(target_arch = "wasm32"))]
fn matches_type(field: &str, default: &Value, value: &Value) -> bool {
    match default {
        Value::Null if field == "interval" => value.as_i64().is_some() || value.is_null(),
        Value::Null => value.is_string() || value.is_null(),
        Value::Number(_) => value.as_i64().is_some() || value.as_u64().is_some(),
        Value::String(_) => value.is_string(),
        Value::Bool(_) => value.is_boolean(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const FUNCTION_FIELDS: [&str; 37] = [
        "$id",
        "$createdAt",
        "$updatedAt",
        "execute",
        "name",
        "description",
        "enabled",
        "live",
        "logging",
        "runtime",
        "deploymentRetention",
        "deploymentId",
        "deploymentCreatedAt",
        "latestDeploymentId",
        "latestDeploymentCreatedAt",
        "latestDeploymentStatus",
        "scopes",
        "vars",
        "events",
        "schedule",
        "interval",
        "timeout",
        "entrypoint",
        "commands",
        "version",
        "installationId",
        "providerRepositoryId",
        "providerBranch",
        "providerRootDirectory",
        "providerSilentMode",
        "providerComments",
        "providerDeployments",
        "providerStatuses",
        "providerBranches",
        "providerPaths",
        "buildSpecification",
        "runtimeSpecification",
    ];
    const SITE_FIELDS: [&str; 39] = [
        "$id",
        "$createdAt",
        "$updatedAt",
        "name",
        "description",
        "enabled",
        "live",
        "logging",
        "framework",
        "deploymentRetention",
        "deploymentId",
        "deploymentCreatedAt",
        "deploymentScreenshotLight",
        "deploymentScreenshotDark",
        "latestDeploymentId",
        "latestDeploymentCreatedAt",
        "latestDeploymentStatus",
        "scopes",
        "vars",
        "timeout",
        "installCommand",
        "buildCommand",
        "startCommand",
        "outputDirectory",
        "installationId",
        "providerRepositoryId",
        "providerBranch",
        "providerRootDirectory",
        "providerSilentMode",
        "providerComments",
        "providerDeployments",
        "providerStatuses",
        "providerBranches",
        "providerPaths",
        "buildSpecification",
        "runtimeSpecification",
        "buildRuntime",
        "adapter",
        "fallbackFile",
    ];
    const DEPLOYMENT_FIELDS: [&str; 27] = [
        "$id",
        "$createdAt",
        "$updatedAt",
        "type",
        "resourceId",
        "resourceType",
        "entrypoint",
        "sourceSize",
        "buildSize",
        "totalSize",
        "buildId",
        "activate",
        "screenshotLight",
        "screenshotDark",
        "status",
        "buildLogs",
        "buildDuration",
        "providerRepositoryName",
        "providerRepositoryOwner",
        "providerRepositoryUrl",
        "providerCommitHash",
        "providerCommitAuthorUrl",
        "providerCommitAuthor",
        "providerCommitMessage",
        "providerCommitUrl",
        "providerBranch",
        "providerBranchUrl",
    ];
    const VARIABLE_FIELDS: [&str; 9] =
        ["$id", "$createdAt", "$updatedAt", "key", "description", "value", "secret", "resourceType", "resourceId"];

    #[test]
    fn model_shapes_match_the_reference_models() {
        for (model, fields) in [
            (FUNCTION, &FUNCTION_FIELDS[..]),
            (SITE, &SITE_FIELDS[..]),
            (DEPLOYMENT, &DEPLOYMENT_FIELDS[..]),
            (VARIABLE, &VARIABLE_FIELDS[..]),
        ] {
            assert_eq!(defaults(model).keys().map(String::as_str).collect::<Vec<_>>(), fields, "{model}");
        }
    }

    #[test]
    fn model_defaults_match_the_reference_rules() {
        for model in MODELS {
            assert_eq!(defaults(model)["$id"], json!(""));
            assert_eq!(defaults(model)["$createdAt"], json!(""));
            assert_eq!(defaults(model)["$updatedAt"], json!(""));
            assert!(!defaults(model).contains_key("$permissions"));
            assert!(!defaults(model).contains_key("$sequence"));
        }
        assert_eq!(defaults(FUNCTION)["interval"], Value::Null);
        assert_eq!(defaults(FUNCTION)["timeout"], json!(15));
        assert_eq!(defaults(SITE)["timeout"], json!(15));
        assert_eq!(defaults(SITE)["adapter"], Value::Null);
        assert_eq!(defaults(SITE)["fallbackFile"], Value::Null);
        assert_eq!(defaults(DEPLOYMENT)["status"], json!(""));
        assert_eq!(defaults(DEPLOYMENT)["sourceSize"], json!(0));
        assert_eq!(defaults(VARIABLE)["secret"], json!(false));
    }

    #[test]
    fn document_drops_internal_fields_and_keeps_model_order_and_timestamps() {
        let input = Map::from_iter([
            ("$id".to_owned(), json!("f")),
            ("$createdAt".to_owned(), json!("2026-01-01T00:00:00.000+00:00")),
            ("$permissions".to_owned(), json!(["read(\"any\")"])),
            ("$sequence".to_owned(), json!(42)),
            ("name".to_owned(), json!("Function")),
            ("internal".to_owned(), json!(true)),
        ]);
        let document = document(FUNCTION, &input);
        assert_eq!(document.keys().map(String::as_str).collect::<Vec<_>>(), FUNCTION_FIELDS);
        assert_eq!(document["$id"], json!("f"));
        assert_eq!(document["$createdAt"], json!("2026-01-01T00:00:00.000+00:00"));
        assert_eq!(document["$updatedAt"], json!(""));
        assert_eq!(document["name"], json!("Function"));
        assert!(!document.contains_key("$permissions"));
        assert!(!document.contains_key("$sequence"));
        assert!(!document.contains_key("internal"));
    }

    #[test]
    fn document_keeps_types_and_falls_back_on_mismatch() {
        let input = Map::from_iter([
            ("name".to_owned(), json!(7)),
            ("timeout".to_owned(), json!("900")),
            ("enabled".to_owned(), json!(1)),
            ("scopes".to_owned(), json!(["users.read", 7, null])),
            ("interval".to_owned(), json!(60)),
            ("description".to_owned(), json!("ok")),
        ]);
        let shaped = document(FUNCTION, &input);
        assert_eq!(shaped["name"], json!(""));
        assert_eq!(shaped["timeout"], json!(15));
        assert_eq!(shaped["enabled"], json!(true));
        assert_eq!(shaped["scopes"], json!(["users.read"]));
        assert_eq!(shaped["interval"], json!(60));
        assert_eq!(shaped["description"], json!("ok"));

        let site = document(SITE, &Map::from_iter([("adapter".to_owned(), json!(null))]));
        assert_eq!(site["adapter"], Value::Null);
        assert_eq!(site["fallbackFile"], Value::Null);
    }

    #[test]
    fn document_filters_and_masks_variables() {
        let secret = Map::from_iter([
            ("$id".to_owned(), json!("v1")),
            ("key".to_owned(), json!("API_KEY")),
            ("value".to_owned(), json!("hunter2")),
            ("secret".to_owned(), json!(true)),
            ("$permissions".to_owned(), json!([])),
        ]);
        let public = Map::from_iter([(
            "vars".to_owned(),
            Value::Array(vec![
                Value::Object(secret),
                Value::Object(Map::from_iter([
                    ("key".to_owned(), json!("PUBLIC")),
                    ("value".to_owned(), json!("visible")),
                    ("secret".to_owned(), json!(false)),
                ])),
                json!("not-a-variable"),
            ]),
        )]);
        let document = document(FUNCTION, &public);
        let vars = document["vars"].as_array().expect("vars array");
        assert_eq!(vars.len(), 2);
        assert_eq!(vars[0]["secret"], json!(true));
        // Reference `Response::output()` writes the `value` rule default `''`.
        assert_eq!(vars[0]["value"], json!(""));
        assert_eq!(vars[0]["key"], json!("API_KEY"));
        assert!(!vars[0].as_object().expect("variable").contains_key("$permissions"));
        assert_eq!(vars[1]["secret"], json!(false));
        assert_eq!(vars[1]["value"], json!("visible"));
    }

    #[test]
    fn specifications_match_the_reference_table() {
        let expected = [
            ("s-0.5vcpu-512mb", 0.5, 512),
            ("s-1vcpu-512mb", 1.0, 512),
            ("s-1vcpu-1gb", 1.0, 1024),
            ("s-2vcpu-2gb", 2.0, 2048),
            ("s-2vcpu-4gb", 2.0, 4096),
            ("s-4vcpu-4gb", 4.0, 4096),
            ("s-4vcpu-8gb", 4.0, 8192),
            ("s-8vcpu-4gb", 8.0, 4096),
            ("s-8vcpu-8gb", 8.0, 8192),
        ];
        assert_eq!(SPECIFICATIONS.len(), expected.len());
        for (index, (slug, cpus, memory)) in expected.into_iter().enumerate() {
            let specification = SPECIFICATIONS[index];
            assert_eq!((specification.slug, specification.cpus, specification.memory), (slug, cpus, memory));
            assert_eq!(Specification::parse(slug), Some(&specification));
            assert_eq!(Specification::size(slug), Some((cpus, memory)));
            assert!((MIN_CPUS..=MAX_CPUS).contains(&specification.cpus));
            assert!((MIN_MEMORY..=MAX_MEMORY).contains(&specification.memory));
        }
        assert_eq!(Specification::parse("s-2vcpu-512mb"), None);
        assert_eq!(Specification::size("cheap-please"), None);
    }

    #[test]
    fn host_limits_zero_means_unlimited() {
        assert_eq!(allowed_slugs(0.0, 0).len(), 9);
        assert_eq!(allowed_slugs(1.0, 0), vec!["s-0.5vcpu-512mb", "s-1vcpu-512mb", "s-1vcpu-1gb"]);
        assert_eq!(allowed_slugs(0.0, 1024), vec!["s-0.5vcpu-512mb", "s-1vcpu-512mb", "s-1vcpu-1gb"]);
        assert_eq!(allowed_slugs(0.5, 512), vec!["s-0.5vcpu-512mb"]);
        assert_eq!(allowed_slugs(2.0, 2048), vec!["s-0.5vcpu-512mb", "s-1vcpu-512mb", "s-1vcpu-1gb", "s-2vcpu-2gb"]);
        assert!(allowed_slugs(0.25, 0).is_empty());
        assert!(allowed_slugs(0.0, 256).is_empty());
    }

    #[test]
    fn default_specification_matches_the_reference_plan_rules() {
        assert_eq!(default_specification(None, 0.0, 0, DEFAULT_SPECIFICATION, false), "s-8vcpu-8gb");
        assert_eq!(
            default_specification(None, 0.0, 0, DEFAULT_SITE_BUILD_SPECIFICATION, true),
            DEFAULT_SITE_BUILD_SPECIFICATION
        );
        assert_eq!(default_specification(Some(&["s-1vcpu-1gb"]), 0.0, 0, DEFAULT_SPECIFICATION, false), "s-1vcpu-1gb");
        assert_eq!(
            default_specification(Some(&["s-1vcpu-1gb", "s-4vcpu-4gb"]), 0.0, 0, DEFAULT_SPECIFICATION, false),
            "s-1vcpu-1gb"
        );
        assert_eq!(
            default_specification(Some(&["s-8vcpu-8gb"]), 2.0, 2048, DEFAULT_SPECIFICATION, false),
            DEFAULT_SPECIFICATION
        );
        assert_eq!(default_specification(Some(&[]), 0.0, 0, DEFAULT_SPECIFICATION, false), DEFAULT_SPECIFICATION);
        assert_eq!(default_specification(None, 1.0, 1024, DEFAULT_SPECIFICATION, false), "s-1vcpu-1gb");
        assert_eq!(default_specification(None, 0.0, 0, "unknown", true), "s-8vcpu-8gb");
    }

    #[test]
    fn runtime_size_uses_the_default_for_missing_or_unknown_slugs() {
        assert_eq!(runtime_size(None), (1.0, 512));
        assert_eq!(runtime_size(Some(DEFAULT_SPECIFICATION)), (1.0, 512));
        assert_eq!(runtime_size(Some("s-4vcpu-8gb")), (4.0, 8192));
        assert_eq!(runtime_size(Some("unknown")), (1.0, 512));
    }

    #[test]
    fn validation_messages_match_the_reference_handlers() {
        assert_eq!(
            validate_name(&json!("")),
            Err(ValidationError::parameter("name", "Value must be a valid string between 1 and 128 chars"))
        );
        assert!(validate_name(&json!("a".repeat(129))).is_err());
        assert!(validate_name(&json!("a".repeat(128))).is_ok());
        assert_eq!(
            validate_text("description", &json!("a".repeat(1025)), DESCRIPTION_MAX),
            Err(ValidationError::parameter("description", "Value must be a valid string and at most 1024 chars"))
        );
        assert_eq!(
            validate_range("timeout", &json!(0), 1, FUNCTION_TIMEOUT_MAX),
            Err(ValidationError::parameter("timeout", "Value must be at least 1 and no greater than 900"))
        );
        assert!(validate_range("timeout", &json!(900), 1, FUNCTION_TIMEOUT_MAX).is_ok());
        assert!(validate_range("deploymentRetention", &json!(36500), 0, DEPLOYMENT_RETENTION_MAX).is_ok());
        assert!(validate_range("deploymentRetention", &json!(36501), 0, DEPLOYMENT_RETENTION_MAX).is_err());
        assert_eq!(validate_boolean("enabled", &json!(1)), Err(ValidationError::parameter("enabled", BOOLEAN_MESSAGE)));
        assert_eq!(
            validate_strings("scopes", &json!(["users.read", 1]), SCOPES_MAX, |_| true),
            Err(ValidationError::parameter("scopes", "Value must be a valid array with at most 200 elements"))
        );
        assert!(validate_strings("scopes", &json!(["users.read"]), SCOPES_MAX, |scope| scope == "users.read").is_ok());
        assert!(validate_strings("scopes", &json!(["other.read"]), SCOPES_MAX, |scope| scope == "users.read").is_err());
    }

    #[test]
    fn specification_validation_matches_the_reference_description() {
        let allowed = allowed_slugs(0.0, 0);
        assert!(validate_specification("runtimeSpecification", &json!("s-1vcpu-512mb"), &allowed).is_ok());
        let error = validate_specification("runtimeSpecification", &json!("cheap-please"), &allowed)
            .expect_err("invalid specification");
        assert_eq!(error.status(), 400);
        assert_eq!(error.code(), "general_argument_invalid");
        assert_eq!(error.field(), Some("runtimeSpecification"));
        assert_eq!(
            error.message(),
            "Specification must be one of: s-0.5vcpu-512mb, s-1vcpu-512mb, s-1vcpu-1gb, s-2vcpu-2gb, s-2vcpu-4gb, s-4vcpu-4gb, s-4vcpu-8gb, s-8vcpu-4gb, s-8vcpu-8gb"
        );
        assert!(validate_specification("buildSpecification", &json!(""), &allowed).is_err());
        assert!(validate_specification("buildSpecification", &json!(1), &allowed).is_err());
        assert!(validate_specification("buildSpecification", &json!(["s-1vcpu-512mb"]), &allowed).is_err());
    }

    #[test]
    fn runtime_validation_uses_the_supported_catalog() {
        let supported = |runtime: &str| matches!(runtime, "node-22" | "python-3.12");
        assert!(validate_runtime("runtime", &json!("node-22"), supported).is_ok());
        let error = validate_runtime("runtime", &json!("node-99"), supported).expect_err("unsupported runtime");
        assert_eq!(error.message(), RUNTIME_MESSAGE);
        assert_eq!(error.field(), Some("runtime"));
        assert!(validate_runtime("runtime", &json!(22), supported).is_err());
    }

    #[test]
    fn deployment_statuses_match_the_reference_enum() {
        assert_eq!(
            DeploymentStatus::ALL.map(DeploymentStatus::as_str),
            ["waiting", "processing", "building", "ready", "canceled", "failed"]
        );
        for status in DeploymentStatus::ALL {
            assert_eq!(DeploymentStatus::parse(status.as_str()), Some(status));
            assert!(valid_deployment_status(status.as_str(), false));
        }
        assert!(valid_deployment_status("", true));
        assert!(!valid_deployment_status("", false));
        assert!(!valid_deployment_status("completed", true));
        assert!(!DeploymentStatus::Waiting.is_terminal());
        assert!(DeploymentStatus::Ready.is_terminal());
        assert!(!DeploymentStatus::Ready.can_cancel());
        assert!(!DeploymentStatus::Failed.can_cancel());
        assert!(DeploymentStatus::Canceled.can_cancel());
        assert!(DeploymentStatus::Waiting.can_transition(DeploymentStatus::Canceled));
        assert!(DeploymentStatus::Building.can_transition(DeploymentStatus::Ready));
        assert!(!DeploymentStatus::Ready.can_transition(DeploymentStatus::Canceled));
        assert!(!DeploymentStatus::Failed.can_transition(DeploymentStatus::Building));
        assert!(DeploymentStatus::Canceled.can_transition(DeploymentStatus::Canceled));
        assert!(!DeploymentStatus::Canceled.can_transition(DeploymentStatus::Ready));
    }

    #[test]
    fn validation_error_renders_the_api_error() {
        let parameter = ValidationError::parameter("name", "bad");
        assert_eq!(parameter.to_string(), "Invalid `name` param: bad");
        assert_eq!(parameter.status(), 400);
        assert_eq!(parameter.code(), "general_argument_invalid");
        let api = ValidationError::api(404, "function_runtime_unsupported", "Runtime \"node-99\" is not supported");
        assert_eq!(api.to_string(), "404 function_runtime_unsupported: Runtime \"node-99\" is not supported");
        assert_eq!(api.field(), None);
    }
}
