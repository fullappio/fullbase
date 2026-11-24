use std::sync::LazyLock;

use serde_json::{Map, Value, json};
use worker::{Env, Response, Result};

use crate::{
    account::invalid_parameter, compute_catalog::Kind, compute_models, compute_runtime::catalog, http, origin,
    permissions,
};

use super::super::super::keys::is_project_scope;

use crate::project::compute::{cron, descriptors};

type Document = Map<String, Value>;

static EVENTS: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!(concat!(env!("OUT_DIR"), "/compute-events.json")))
        .expect("valid Appwrite event schema")
});
pub(super) enum Failure {
    Parameter(&'static str, String),
    Api(u16, &'static str, String),
}

impl Failure {
    pub fn response(self) -> Result<Response> {
        match self {
            Self::Parameter(field, message) => invalid_parameter(field, &message),
            Self::Api(code, name, message) => http::error(code, name, &message),
        }
    }
}

struct Fields<'a> {
    input: &'a Document,
    result: Document,
}

impl Fields<'_> {
    fn put(
        &mut self,
        field: &'static str,
        message: &str,
        valid: impl FnOnce(&Value) -> bool,
    ) -> std::result::Result<(), Failure> {
        if let Some(value) = self.input.get(field).filter(|value| !value.is_null()) {
            if !valid(value) {
                return Err(Failure::Parameter(field, message.to_owned()));
            }
            self.result.insert(field.to_owned(), value.clone());
        }
        Ok(())
    }

    fn text(&mut self, field: &'static str, max: usize) -> std::result::Result<(), Failure> {
        self.put(field, &format!("Value must be a valid string and at most {max} chars"), |value| {
            value.as_str().is_some_and(|text| text.chars().count() <= max)
        })
    }

    fn range(&mut self, field: &'static str, min: i64, max: i64) -> std::result::Result<(), Failure> {
        self.put(field, &format!("Value must be at least {min} and no greater than {max}"), |value| {
            value.as_i64().is_some_and(|value| (min..=max).contains(&value))
        })
    }

    fn array(
        &mut self,
        field: &'static str,
        max: usize,
        valid: impl Fn(&str) -> bool,
    ) -> std::result::Result<(), Failure> {
        self.put(field, &format!("Value must be a valid array with at most {max} elements"), |value| {
            value.as_array().is_some_and(|values| {
                values.len() <= max && values.iter().all(|value| value.as_str().is_some_and(&valid))
            })
        })
    }
}

pub(super) fn apply(
    env: &Env,
    kind: Kind,
    input: &Document,
    previous: Option<&Document>,
    plan: &Value,
) -> std::result::Result<Document, Failure> {
    let mut result = previous.cloned().unwrap_or_else(|| compute_models::defaults(kind.name()).clone());
    let function = kind == Kind::Function;
    let runtime_allowed =
        descriptors::allowed_for(env, plan, "runtimeSpecifications").iter().map(|spec| spec.slug).collect::<Vec<_>>();
    let build_allowed =
        descriptors::allowed_for(env, plan, "buildSpecifications").iter().map(|spec| spec.slug).collect::<Vec<_>>();
    if previous.is_none() {
        let default = if function {
            [("logging", json!(false)), ("interval", json!(0))]
        } else {
            [("timeout", json!(30)), ("adapter", json!(""))]
        };
        result.extend(default.into_iter().map(|(key, value)| (key.to_owned(), value)));
        // `getDefaultSpecification()`: a plan list picks the smallest enabled
        // size, otherwise the host exposes the largest one.
        let runtime_limited = plan.get("runtimeSpecifications").and_then(Value::as_array).is_some();
        let build_limited = plan.get("buildSpecifications").and_then(Value::as_array).is_some();
        let runtime = if runtime_limited { runtime_allowed.first() } else { runtime_allowed.last() }
            .copied()
            .unwrap_or("s-1vcpu-512mb");
        let build = if !function {
            let fallback = "s-2vcpu-2gb";
            if !build_limited && build_allowed.contains(&fallback) {
                fallback
            } else if build_limited {
                build_allowed.first().copied().unwrap_or(runtime)
            } else {
                build_allowed.last().copied().unwrap_or(runtime)
            }
        } else if build_limited {
            build_allowed.first().copied().unwrap_or(runtime)
        } else {
            build_allowed.last().copied().unwrap_or(runtime)
        };
        result.insert("buildSpecification".to_owned(), build.into());
        result.insert("runtimeSpecification".to_owned(), runtime.into());
    }
    let name = input.get("name").and_then(Value::as_str).filter(|name| !name.is_empty() && name.chars().count() <= 128);
    let Some(name) = name else {
        return Err(Failure::Parameter("name", "Value must be a valid string between 1 and 128 chars".to_owned()));
    };
    result.insert("name".to_owned(), name.into());
    let mut fields = Fields { input, result };
    for name in
        ["enabled", "logging", "providerSilentMode", "providerComments", "providerDeployments", "providerStatuses"]
    {
        fields.put(name, "Value must be a valid boolean", Value::is_boolean)?;
    }
    fields.text("description", 1024)?;
    let (setting, default) = if function { ("_APP_FUNCTIONS_TIMEOUT", 900) } else { ("_APP_SITES_TIMEOUT", 30) };
    let max_timeout = origin::variable(env, setting).and_then(|value| value.parse().ok()).unwrap_or(default);
    fields.range("timeout", 1, max_timeout)?;
    fields.range("deploymentRetention", 0, 36_500)?;
    fields.array("scopes", 200, is_project_scope)?;
    for name in ["providerBranches", "providerPaths"] {
        fields.array(name, 100, |value| !value.is_empty() && value.chars().count() <= 128)?;
    }
    for (name, allowed) in [("buildSpecification", &build_allowed), ("runtimeSpecification", &runtime_allowed)] {
        fields.put(name, &format!("Specification must be one of: {}", allowed.join(", ")), |value| {
            value.as_str().is_some_and(|value| allowed.iter().any(|allowed| allowed == &value))
        })?;
    }

    let rebuild = if function {
        function_fields(&mut fields, env, previous.is_none())?;
        &["name", "entrypoint", "commands", "providerRootDirectory", "runtime"][..]
    } else {
        site_fields(&mut fields, env, previous.is_none())?;
        &[
            "name",
            "buildCommand",
            "installCommand",
            "startCommand",
            "outputDirectory",
            "providerRootDirectory",
            "framework",
        ][..]
    };
    vcs_fields(&mut fields, previous)?;
    let live = previous.is_none_or(|previous| rebuild.iter().all(|key| previous.get(*key) == fields.result.get(*key)));
    fields.result.insert("live".to_owned(), live.into());
    Ok(fields.result)
}

fn function_fields(fields: &mut Fields<'_>, env: &Env, creating: bool) -> std::result::Result<(), Failure> {
    runtime(fields, env, "runtime", creating, if creating { Some("_APP_FUNCTIONS_RUNTIMES") } else { None })?;
    fields.text("entrypoint", 1028)?;
    fields.text("commands", 8192)?;
    fields.array("execute", 100, |role| {
        role.chars().count() <= 64 && permissions::parse(&permissions::format("read", role), false).is_some()
    })?;
    fields.array("events", 100, valid_event)?;
    fields.put("schedule", "String must be a valid cron expression", |value| {
        value.as_str().is_some_and(|schedule| {
            schedule.is_empty()
                || cron::Cron::parse(schedule)
                    .is_some_and(|cron| cron.next_at_or_after(worker::Date::now().as_millis() as i64).is_some())
        })
    })?;
    fields.range("interval", 0, i64::from(i32::MAX))?;
    let schedule = fields.input.get("schedule").and_then(Value::as_str);
    let interval = fields.input.get("interval").and_then(Value::as_i64);
    let has_schedule = schedule.is_some_and(|value| !value.is_empty());
    let has_interval = interval.is_some_and(|value| value > 0);
    if has_schedule && has_interval {
        return Err(Failure::Api(
            400,
            "general_argument_invalid",
            r#"Set either "schedule" or "interval", not both."#.to_owned(),
        ));
    }
    if has_schedule && interval.is_none() {
        fields.result.insert("interval".to_owned(), 0.into());
    }
    if has_interval && schedule.is_none() {
        fields.result.insert("schedule".to_owned(), "".into());
    }
    for name in ["templateRepository", "templateOwner", "templateRootDirectory", "templateVersion"] {
        if creating && text_value(fields.input, name).is_some_and(|value| !value.is_empty()) {
            return Err(Failure::Api(
                501,
                "general_not_implemented",
                "Legacy template builds are unavailable.".to_owned(),
            ));
        }
    }
    Ok(())
}

fn site_fields(fields: &mut Fields<'_>, env: &Env, creating: bool) -> std::result::Result<(), Failure> {
    let framework = text_value(fields.input, "framework")
        .and_then(descriptors::framework)
        .ok_or_else(|| Failure::Parameter("framework", "Value must be a supported framework".to_owned()))?;
    fields.put("framework", "Value must be a supported framework", Value::is_string)?;
    runtime(fields, env, "buildRuntime", creating, Some("_APP_SITES_RUNTIMES"))?;
    for name in ["installCommand", "buildCommand", "startCommand", "outputDirectory"] {
        fields.text(name, 8192)?;
    }
    fields.text("fallbackFile", 255)?;
    fields
        .put("adapter", "Value must be static or ssr", |value| matches!(value.as_str(), Some("" | "static" | "ssr")))?;
    if let Some(adapter) = text_value(fields.input, "adapter").filter(|adapter| !adapter.is_empty())
        && !framework.adapters.iter().any(|supported| supported.key == adapter)
    {
        return Err(Failure::Api(
            400,
            "general_argument_invalid",
            "Adapter not supported for the selected framework.".to_owned(),
        ));
    }
    fields.result.entry("adapter".to_owned()).and_modify(|value| {
        if value.is_null() {
            *value = "".into();
        }
    });
    fields.result.entry("fallbackFile".to_owned()).and_modify(|value| {
        if value.is_null() {
            *value = "".into();
        }
    });
    Ok(())
}

fn runtime(
    fields: &mut Fields<'_>,
    env: &Env,
    field: &'static str,
    required: bool,
    setting: Option<&str>,
) -> std::result::Result<(), Failure> {
    match fields.input.get(field) {
        None | Some(Value::Null) if !required => return Ok(()),
        Some(Value::String(value)) if value.is_empty() && !required => return Ok(()),
        _ => {}
    }
    // The reference boot catalog drops runtimes that the host architecture does
    // not support, so a write for one fails its `WhiteList` before the installed
    // allowlist is even consulted.
    let Some(id) = text_value(fields.input, field).filter(|id| catalog::supported(env, id)) else {
        return Err(Failure::Parameter(field, "Value must be a supported runtime".to_owned()));
    };
    if let Some(setting) = setting {
        let allowed = catalog::allowlist(env, setting);
        if !allowed.is_empty() && !allowed.iter().any(|value| value == id) {
            let (status, code) = if field == "runtime" {
                (404, "function_runtime_unsupported")
            } else {
                (400, "general_argument_invalid")
            };
            return Err(Failure::Api(status, code, format!(r#"Runtime "{id}" is not supported"#)));
        }
    }
    fields.result.insert(field.to_owned(), id.into());
    Ok(())
}

fn vcs_fields(fields: &mut Fields<'_>, previous: Option<&Document>) -> std::result::Result<(), Failure> {
    for name in ["installationId", "providerRepositoryId", "providerBranch"] {
        fields.text(name, 128)?;
    }
    fields.put("providerRootDirectory", "Value must be a directory inside the repository", |value| {
        value.as_str().is_some_and(|path| {
            path.chars().count() <= 128
                && !path.bytes().any(|byte| byte.is_ascii_control())
                && !path.split('/').any(|part| part == ".." || part.eq_ignore_ascii_case(".git"))
        })
    })?;
    let repo = text_value(fields.input, "providerRepositoryId");
    let installation = text_value(fields.input, "installationId").unwrap_or_default();
    let branch = text_value(fields.input, "providerBranch").unwrap_or_default();
    if !installation.is_empty() {
        return Err(Failure::Api(404, "installation_not_found",
            "Installation with the requested ID could not be found. Check to see if the ID is correct, or create the installation.".to_owned()));
    }
    if repo.is_some_and(|repo| !repo.is_empty()) && (installation.is_empty() || branch.is_empty()) {
        return Err(Failure::Api(400, "general_argument_invalid",
            r#"When connecting to VCS (Version Control System), you need to provide "installationId" and "providerBranch"."#.to_owned()));
    }
    if let Some(previous) = previous
        && text_value(previous, "providerRepositoryId").is_some_and(|repo| !repo.is_empty())
    {
        if repo.is_some() {
            return Err(Failure::Api(
                501,
                "general_not_implemented",
                "Disconnecting an imported VCS repository is unavailable.".to_owned(),
            ));
        }
        for name in ["installationId", "providerRepositoryId", "providerBranch", "providerRootDirectory"] {
            if let Some(value) = previous.get(name) {
                fields.result.insert(name.to_owned(), value.clone());
            }
        }
    }
    Ok(())
}

fn text_value<'a>(fields: &'a Document, field: &str) -> Option<&'a str> {
    fields.get(field).and_then(Value::as_str)
}

fn valid_event(event: &str) -> bool {
    let fields: Vec<_> = event.split('.').collect();
    if !(2..=7).contains(&fields.len()) || fields[0] == "functions" || fields.iter().any(|field| field.is_empty()) {
        return false;
    }
    let Some(mut event) = EVENTS.get(fields[0]) else { return false };
    let mut action = 2;
    for sub_type in [2, 4] {
        if fields.len() <= sub_type + 1 || event["$resource"] != true {
            break;
        }
        let sub_event = &event[fields[sub_type]];
        if sub_event["$resource"] != true {
            break;
        }
        action = sub_type + 2;
        event = sub_event;
    }
    if let Some(name) = fields.get(action) {
        let Some(node) = event.get(*name) else { return false };
        if name.starts_with('$') {
            return false;
        }
        if action < 6 && fields.len() == action + 2 {
            let attribute = fields[action + 1];
            return !attribute.starts_with('$') && node.get(attribute).is_some();
        }
    }
    true
}
