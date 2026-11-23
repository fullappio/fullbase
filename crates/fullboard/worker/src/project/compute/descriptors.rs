use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::json;
use worker::{Env, Request, Response, Result};

use crate::{account::invalid_parameter, http, origin, runtimes::include_total};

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

pub(crate) fn frameworks(request: &Request, env: &Env) -> Result<Response> {
    let Some(total) = include_total(request)? else {
        return invalid_parameter("total", "Value must be a valid boolean");
    };
    let allowlist = origin::variable(env, "_APP_SITES_RUNTIMES").unwrap_or_default();
    let allowed: Vec<_> = allowlist.split(',').map(str::trim).filter(|name| !name.is_empty() && *name != "0").collect();
    let frameworks: Vec<_> = FRAMEWORKS
        .iter()
        .cloned()
        .filter_map(|mut framework| {
            if !allowed.is_empty() && !framework.runtimes.is_empty() {
                framework.runtimes.retain(|runtime| allowed.contains(&runtime.as_str()));
                if !framework.runtimes.contains(&framework.build_runtime) {
                    framework.build_runtime = framework.runtimes.first()?.clone();
                }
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

pub(crate) fn specifications(request: &Request, env: &Env) -> Result<Response> {
    let type_name =
        request.url()?.query_pairs().filter(|(field, _)| field == "type").last().map(|(_, v)| v.into_owned());
    if !matches!(type_name.as_deref(), None | Some("runtimes" | "builds")) {
        return invalid_parameter("type", "Value must be one of: runtimes, builds");
    }
    let Some(total) = include_total(request)? else {
        return invalid_parameter("total", "Value must be a valid boolean");
    };
    let specs = allowed_specifications(env)
        .map(|spec| {
            let cpus = if spec.cpus.fract() == 0.0 { json!(spec.cpus as u32) } else { json!(spec.cpus) };
            json!({"slug":spec.slug,"cpus":cpus,"memory":spec.memory,"enabled":true})
        })
        .collect::<Vec<_>>();
    super::private_json(&json!({"total":if total {specs.len()} else {0},"specifications":specs}))
}
