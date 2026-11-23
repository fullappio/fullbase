use std::collections::BTreeMap;

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};

pub const MAX_BUNDLE_SIZE: usize = 8 * 1024 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Bundle {
    pub main_module: String,
    pub modules: BTreeMap<String, Module>,
    #[serde(default)]
    pub node_compat: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub enum Module {
    Js(String),
    Cjs(String),
    Py(String),
    Text(String),
    Wasm(String),
}

impl Bundle {
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() > MAX_BUNDLE_SIZE {
            return Err("Worker bundle exceeds the artifact size limit".into());
        }
        let bundle: Self = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
        if bundle.modules.len() > 128 {
            return Err("Worker bundle has too many modules".into());
        }
        if !matches!(bundle.modules.get(&bundle.main_module), Some(Module::Js(_) | Module::Py(_))) {
            return Err("Worker mainModule must refer to a JavaScript or Python module".into());
        }
        if bundle.node_compat && bundle.is_python() {
            return Err("nodeCompat requires a JavaScript entrypoint".into());
        }
        for (name, module) in &bundle.modules {
            if !valid_module_name(name) {
                return Err("invalid Worker module name".into());
            }
            if let Module::Wasm(encoded) = module {
                let bytes = STANDARD.decode(encoded).map_err(|_| "invalid Worker Wasm encoding")?;
                if !bytes.starts_with(b"\0asm\x01\0\0\0") {
                    return Err("invalid Worker Wasm header".into());
                }
            }
        }
        Ok(bundle)
    }

    pub fn is_python(&self) -> bool {
        matches!(self.modules.get(&self.main_module), Some(Module::Py(_)))
    }
}

fn valid_module_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 256
        && name.split('/').all(|part| {
            !matches!(part, "" | "." | ".." | "__proto__" | "constructor" | "prototype")
                && part.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'@'))
        })
}

pub fn object_key(project: &str, kind: &str, resource: &str, deployment: &str, sha: &str) -> String {
    format!("worker-deployments/{project}/{kind}/{resource}/{deployment}/{sha}.json")
}
