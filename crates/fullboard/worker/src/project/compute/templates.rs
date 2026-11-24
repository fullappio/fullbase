use std::sync::LazyLock;

use serde::Deserialize;
use serde_json::{Map, Value, json};
use worker::{Env, Request, Response, Result, d1::D1Type};

use crate::{
    access::Denial, account::invalid_parameter, compute_catalog::Kind, compute_runtime::catalog, http, origin,
};

const LIMIT: usize = 100;
const DEFAULT_LIMIT: i64 = 25;
const MAX_PAGE: i64 = 5000;

static TEMPLATES: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(include_str!("templates.json")).expect("valid template catalog"));

#[derive(Deserialize)]
struct Project {
    rest_enabled: u8,
    services: String,
}

pub(super) async fn respond(
    request: &Request,
    env: &Env,
    db: &worker::d1::D1Database,
    project: &str,
    kind: Kind,
    template: Option<&str>,
) -> Result<Response> {
    let row = db
        .prepare("SELECT rest_enabled,services FROM platform_projects WHERE id=?1")
        .bind_refs([&D1Type::Text(project)])?
        .first::<Project>(None)
        .await?;
    let Some(row) = row else {
        return Denial::ProjectNotFound.response();
    };
    if row.rest_enabled == 0 {
        return Denial::ApiDisabled.response();
    }
    let service = match kind {
        Kind::Function => "functions",
        Kind::Site => "sites",
    };
    if serde_json::from_str::<Value>(&row.services)?[service] == false {
        return Denial::ServiceDisabled.response();
    }
    match template {
        Some(id) => get(env, kind, id),
        None => list(request, env, kind),
    }
}

fn entries(kind: Kind) -> &'static [Value] {
    let field = if kind == Kind::Function { "functions" } else { "sites" };
    TEMPLATES.get(field).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn get(env: &Env, kind: Kind, id: &str) -> Result<Response> {
    let key = if kind == Kind::Function { "id" } else { "key" };
    let Some(template) = entries(kind).iter().find(|template| template[key].as_str() == Some(id)) else {
        return match kind {
            Kind::Function => http::error(
                404,
                "function_template_not_found",
                "Function Template with the requested ID could not be found.",
            ),
            Kind::Site => {
                http::error(404, "site_template_not_found", "Site Template with the requested ID could not be found.")
            }
        };
    };
    let document = view(env, kind, template)?;
    super::private_json(&document)
}

fn list(request: &Request, env: &Env, kind: Kind) -> Result<Response> {
    let url = request.url()?;
    let mut runtimes = Vec::new();
    let mut frameworks = Vec::new();
    let mut use_cases = Vec::new();
    let mut limit = DEFAULT_LIMIT;
    let mut offset = 0;
    let mut include_total = true;
    for (name, value) in url.query_pairs() {
        match name.as_ref() {
            "runtimes" | "runtimes[]" => runtimes.push(value.into_owned()),
            "frameworks" | "frameworks[]" => frameworks.push(value.into_owned()),
            "useCases" | "useCases[]" => use_cases.push(value.into_owned()),
            "limit" => match value.parse::<i64>() {
                Ok(parsed) if (1..=MAX_PAGE).contains(&parsed) => limit = parsed,
                _ => return invalid_parameter("limit", "Value must be between 1 and 5000"),
            },
            "offset" => match value.parse::<i64>() {
                Ok(parsed) if (0..=MAX_PAGE).contains(&parsed) => offset = parsed,
                _ => return invalid_parameter("offset", "Value must be between 0 and 5000"),
            },
            "total" => match value.as_ref() {
                "true" | "1" => include_total = true,
                "false" | "0" => include_total = false,
                _ => return invalid_parameter("total", "Value must be a valid boolean"),
            },
            _ => (),
        }
    }
    for (name, values, allowed) in [
        ("runtimes", &runtimes, runtime_ids(env)),
        ("frameworks", &frameworks, framework_keys()),
        ("useCases", &use_cases, use_case_values(kind)),
    ] {
        if values.len() > LIMIT || values.iter().any(|value| !allowed.iter().any(|name| name == value)) {
            return invalid_parameter(name, "Value must be a valid array no longer than 100 items");
        }
    }

    let mut templates: Vec<&Value> = entries(kind)
        .iter()
        .filter(|template| {
            if kind == Kind::Function && !runtimes.is_empty() {
                let expanded =
                    expand_runtimes(env, template["runtimes"].as_array().into_iter().flatten()).unwrap_or_default();
                if !expanded
                    .iter()
                    .filter_map(|runtime| runtime["name"].as_str())
                    .any(|name| runtimes.iter().any(|wanted| wanted == name))
                {
                    return false;
                }
            }
            if kind == Kind::Site && !frameworks.is_empty() {
                let keys = template["frameworks"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|framework| framework["key"].as_str());
                if !keys.clone().any(|key| frameworks.iter().any(|wanted| wanted == key)) {
                    return false;
                }
            }
            if !use_cases.is_empty()
                && !template["useCases"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .any(|case| use_cases.iter().any(|wanted| wanted == case))
            {
                return false;
            }
            true
        })
        .collect();
    templates.sort_by(|left, right| {
        let score = |template: &Value| template["score"].as_i64().unwrap_or(0);
        score(right).cmp(&score(left))
    });
    let total = templates.len();
    let documents = templates
        .into_iter()
        .skip(usize::try_from(offset).unwrap_or(usize::MAX))
        .take(usize::try_from(limit).unwrap_or(usize::MAX))
        .map(|template| view(env, kind, template))
        .collect::<Result<Vec<_>>>()?;
    super::private_json(&json!({"total":if include_total {total} else {0},"templates":documents}))
}

fn runtime_ids(env: &Env) -> Vec<String> {
    // WhiteList(array_keys(Config::getParam('runtimes'))): architecture-filtered.
    catalog::ids(env)
}

fn framework_keys() -> Vec<String> {
    super::descriptors::framework_keys()
}

fn use_case_values(kind: Kind) -> Vec<String> {
    let values: &[&str] = match kind {
        Kind::Function => &["starter", "databases", "ai", "messaging", "utilities", "dev-tools", "auth", "monitoring"],
        Kind::Site => {
            &["portfolio", "starter", "events", "ecommerce", "documentation", "blog", "ai", "forms", "dashboard"]
        }
    };
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn view(env: &Env, kind: Kind, template: &Value) -> Result<Value> {
    match kind {
        Kind::Function => view_function(env, template),
        Kind::Site => view_site(env, template),
    }
}

fn view_function(env: &Env, template: &Value) -> Result<Value> {
    let runtimes = expand_runtimes(env, template["runtimes"].as_array().into_iter().flatten())?;
    let mut view = Map::new();
    for (field, default) in [
        ("icon", json!("")),
        ("id", json!("")),
        ("name", json!("")),
        ("tagline", json!("")),
        ("permissions", json!([])),
        ("events", json!([])),
        ("cron", json!("")),
        ("timeout", json!(15)),
        ("useCases", json!([])),
        ("runtimes", json!([])),
        ("instructions", json!("")),
        ("vcsProvider", json!("")),
        ("providerRepositoryId", json!("")),
        ("providerOwner", json!("")),
        ("providerVersion", json!("")),
        ("variables", render_variables(template["variables"].as_array())),
        ("scopes", json!([])),
    ] {
        let value = if field == "runtimes" { Value::Array(runtimes.clone()) } else { template[field].clone() };
        view.insert(field.to_owned(), if value.is_null() { default } else { value });
    }
    Ok(Value::Object(view))
}

fn view_site(env: &Env, template: &Value) -> Result<Value> {
    let console = origin::variable(env, "_APP_CONSOLE_URL").unwrap_or_else(|| origin::default_console_url(env));
    let console = console.trim_end_matches('/');
    let mut view = Map::new();
    for (field, default) in [
        ("key", json!("")),
        ("name", json!("")),
        ("tagline", json!("")),
        ("screenshotDark", json!("")),
        ("screenshotLight", json!("")),
        ("useCases", json!([])),
        ("frameworks", json!([])),
        ("vcsProvider", json!("")),
        ("providerRepositoryId", json!("")),
        ("providerOwner", json!("")),
        ("providerVersion", json!("")),
        ("variables", render_variables(template["variables"].as_array())),
        ("scopes", json!([])),
    ] {
        if field == "screenshotDark"
            && let Some(demo) = template.get("demoUrl").filter(|value| !value.is_null())
        {
            view.insert("demoUrl".to_owned(), demo.clone());
        }
        let mut value = template[field].clone();
        if matches!(field, "screenshotDark" | "screenshotLight") {
            if let Some(path) = value.as_str().filter(|path| path.starts_with('/')) {
                value = json!(format!("{console}{path}"));
            }
        }
        if field == "frameworks" {
            value = Value::Array(render_frameworks(template["frameworks"].as_array())?);
        }
        view.insert(field.to_owned(), if value.is_null() { default } else { value });
    }
    Ok(Value::Object(view))
}

fn render_variables(variables: Option<&Vec<Value>>) -> Value {
    Value::Array(
        variables
            .into_iter()
            .flatten()
            .map(|variable| {
                json!({
                    "name": variable["name"].as_str().unwrap_or_default(),
                    "description": variable["description"].as_str().unwrap_or_default(),
                    "value": variable["value"].as_str().unwrap_or_default(),
                    "secret": variable["secret"].as_bool().unwrap_or(false),
                    "placeholder": variable["placeholder"].as_str().unwrap_or_default(),
                    "required": variable["required"].as_bool().unwrap_or(false),
                    "type": variable["type"].as_str().unwrap_or_default(),
                })
            })
            .collect(),
    )
}

fn render_frameworks(frameworks: Option<&Vec<Value>>) -> Result<Vec<Value>> {
    let mut rendered = Vec::new();
    for framework in frameworks.into_iter().flatten() {
        let mut view = Map::new();
        for (field, default) in [
            ("key", json!("")),
            ("name", json!("")),
            ("installCommand", json!("")),
            ("buildCommand", json!("")),
            ("outputDirectory", json!("")),
            ("providerRootDirectory", json!("")),
            ("buildRuntime", json!("")),
            ("adapter", json!("")),
        ] {
            let value = framework[field].clone();
            view.insert(field.to_owned(), if value.is_null() { default } else { value });
        }
        if let Some(fallback) = framework.get("fallbackFile").filter(|value| !value.is_null()) {
            view.insert("fallbackFile".to_owned(), fallback.clone());
        }
        rendered.push(Value::Object(view));
    }
    Ok(rendered)
}

fn expand_runtimes<'a>(env: &Env, markers: impl Iterator<Item = &'a Value>) -> Result<Vec<Value>> {
    let allowed = catalog::allowlist(env, "_APP_FUNCTIONS_RUNTIMES");
    let mut runtimes = Vec::new();
    for marker in markers {
        let commands = marker["commands"].as_str().unwrap_or_default();
        let entrypoint = marker["entrypoint"].as_str().unwrap_or_default();
        let root = marker["root"].as_str().unwrap_or_default();
        let mut ids = match marker["family"].as_str() {
            Some(family) => catalog::family(env, family),
            None => marker["ids"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|id| catalog::supported(env, id))
                .map(str::to_owned)
                .collect(),
        };
        if let Some(min) = marker["min"].as_u64() {
            ids.retain(|id| {
                id.rsplit_once('-')
                    .and_then(|(_, version)| version.split('.').next()?.parse::<u64>().ok())
                    .is_some_and(|version| version >= min)
            });
        }
        if let Some(excluded) = marker["exclude"].as_array() {
            let excluded = excluded.iter().filter_map(Value::as_str).collect::<Vec<_>>();
            ids.retain(|id| !excluded.contains(&id.as_str()));
        }
        if !allowed.is_empty() {
            ids.retain(|id| allowed.iter().any(|allowed| allowed == id));
        }
        for id in ids {
            runtimes.push(json!({
                "name": id,
                "commands": commands,
                "entrypoint": entrypoint,
                "providerRootDirectory": root,
            }));
        }
    }
    Ok(runtimes)
}
