use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use worker::{Env, Request, Response, Result};

use crate::{account::invalid_parameter, compute_runtime::catalog, http, origin, runtimes::include_total};

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Framework {
    pub key: String,
    name: String,
    build_runtime: String,
    runtimes: Vec<String>,
    pub adapters: Vec<Adapter>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Adapter {
    pub key: String,
    install_command: String,
    build_command: String,
    output_directory: String,
    fallback_file: Option<String>,
}

static FRAMEWORKS: LazyLock<Vec<Framework>> = LazyLock::new(|| {
    serde_json::from_str(include_str!(concat!(env!("OUT_DIR"), "/compute-frameworks.json")))
        .expect("valid Appwrite framework catalog")
});

pub(crate) fn framework(key: &str) -> Option<&'static Framework> {
    FRAMEWORKS.iter().find(|framework| framework.key == key)
}

pub(crate) fn framework_keys() -> Vec<String> {
    FRAMEWORKS.iter().map(|framework| framework.key.clone()).collect()
}

pub(crate) fn frameworks(request: &Request, env: &Env) -> Result<Response> {
    let Some(total) = include_total(request)? else {
        return invalid_parameter("total", "Value must be a valid boolean");
    };
    // `template-runtimes.php` derives each family from the architecture-filtered
    // boot catalog, so a framework never advertises a runtime this host cannot run.
    let allowed = catalog::allowlist(env, "_APP_SITES_RUNTIMES");
    let frameworks: Vec<_> = FRAMEWORKS
        .iter()
        .cloned()
        .filter_map(|mut framework| {
            framework.runtimes.retain(|runtime| catalog::supported(env, runtime));
            if !allowed.is_empty() {
                framework.runtimes.retain(|runtime| allowed.iter().any(|name| name == runtime));
            }
            // The reference derives each family from the filtered catalog, so a
            // framework with no runnable runtime disappears instead of being
            // advertised with an empty list.
            if framework.runtimes.is_empty() {
                return None;
            }
            if !framework.runtimes.contains(&framework.build_runtime) {
                framework.build_runtime = framework.runtimes.first()?.clone();
            }
            Some(framework)
        })
        .collect();
    http::json_response(&json!({"total":if total {frameworks.len()} else {0},"frameworks":frameworks}))
}

const SPECIFICATIONS: &[Specification] = &[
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

pub(crate) struct Specification {
    pub slug: &'static str,
    cpus: f64,
    memory: u32,
}

pub(crate) fn allowed_specifications(env: &Env) -> impl Iterator<Item = &'static Specification> {
    let cpus = origin::variable(env, "_APP_COMPUTE_CPUS").and_then(|value| value.parse().ok()).unwrap_or(0.0);
    let memory = origin::variable(env, "_APP_COMPUTE_MEMORY").and_then(|value| value.parse().ok()).unwrap_or(0);
    SPECIFICATIONS
        .iter()
        .filter(move |spec| (cpus == 0.0 || spec.cpus <= cpus) && (memory == 0 || spec.memory <= memory))
}

pub(crate) fn runtime_size(slug: Option<&str>) -> (f64, u32) {
    let slug = slug.unwrap_or("s-1vcpu-512mb");
    SPECIFICATIONS.iter().find(|spec| spec.slug == slug).map_or((0.5, 512), |spec| (spec.cpus, spec.memory))
}

pub(crate) fn specifications(request: &Request, env: &Env, project_metadata: &str) -> Result<Response> {
    let type_name =
        request.url()?.query_pairs().filter(|(field, _)| field == "type").last().map(|(_, v)| v.into_owned());
    if !matches!(type_name.as_deref(), None | Some("runtimes" | "builds")) {
        return invalid_parameter("type", "Value must be one of: runtimes, builds");
    }
    let Some(total) = include_total(request)? else {
        return invalid_parameter("total", "Value must be a valid boolean");
    };
    let key = if type_name.as_deref() == Some("builds") { "buildSpecifications" } else { "runtimeSpecifications" };
    let specs = plan_specifications(env, &plan(env, project_metadata), key);
    super::private_json(&json!({"total":if total {specs.len()} else {0},"specifications":specs}))
}

/// The plan a project is billed on. Self-hosted has no plan list and exposes
/// every specification within the host limits; deployments that carry one keep
/// it on `project_metadata.plan`, with `_APP_COMPUTE_PLAN` as an operator default.
pub(crate) fn plan(env: &Env, project_metadata: &str) -> Value {
    serde_json::from_str::<Value>(project_metadata)
        .ok()
        .and_then(|metadata| metadata.get("plan").cloned())
        .filter(Value::is_object)
        .or_else(|| origin::variable(env, "_APP_COMPUTE_PLAN").and_then(|raw| serde_json::from_str(&raw).ok()))
        .unwrap_or(Value::Object(Default::default()))
}

/// Mirrors `Base::getPlanSpecifications()`: the plan list enables the sizes it
/// contains, and larger sizes stay visible but disabled so clients can show the
/// upgrade. Sizes below an enabled plan size are dropped. Without a plan list
/// every size within the host limits is enabled.
pub(crate) fn allowed_for(env: &Env, plan: &Value, key: &str) -> Vec<&'static Specification> {
    let listed = plan.get(key).and_then(Value::as_array);
    allowed_specifications(env)
        .filter(|spec| listed.is_none_or(|listed| listed.iter().any(|value| value.as_str() == Some(spec.slug))))
        .collect()
}

fn plan_specifications(env: &Env, plan: &Value, key: &str) -> Vec<Value> {
    let limited = plan
        .get(key)
        .and_then(Value::as_array)
        .map(|values| values.iter().filter_map(Value::as_str).collect::<Vec<_>>());
    let specs = allowed_specifications(env).collect::<Vec<_>>();
    let enabled = |spec: &Specification| limited.as_ref().is_none_or(|list| list.contains(&spec.slug));
    let retained: Vec<&Specification> = match &limited {
        None => specs,
        Some(_) => {
            let plan_cpus = specs.iter().filter(|spec| enabled(spec)).map(|spec| spec.cpus).fold(0.0, f64::max);
            let plan_memory = specs.iter().filter(|spec| enabled(spec)).map(|spec| spec.memory).fold(0, u32::max);
            specs
                .into_iter()
                .filter(|spec| enabled(spec) || spec.cpus > plan_cpus || spec.memory > plan_memory)
                .collect()
        }
    };
    retained
        .into_iter()
        .map(|spec| {
            let cpus = if spec.cpus.fract() == 0.0 { json!(spec.cpus as u32) } else { json!(spec.cpus) };
            // Response model order: memory, cpus, enabled, slug.
            json!({"memory":spec.memory,"cpus":cpus,"enabled":enabled(spec),"slug":spec.slug})
        })
        .collect()
}
