use std::collections::BTreeMap;

use super::archive::File;
use crate::worker_bundle::{Bundle, Module};

const WRAPPER: &str = include_str!("node_entry.mjs");
const MAIN: &str = "__fullboard_runtime.mjs";

pub(super) fn bundle(files: BTreeMap<String, File>, entry: &str) -> Result<Vec<u8>, String> {
    if files.contains_key(MAIN) {
        return Err("Deployment archive uses a reserved runtime filename.".into());
    }
    let module_package = files
        .get("package.json")
        .map(|file| serde_json::from_slice::<serde_json::Value>(&file.bytes))
        .transpose()
        .map_err(|error| format!("Invalid package.json: {error}"))?
        .is_some_and(|package| package["type"] == "module");
    let mut modules = BTreeMap::new();
    for (path, file) in files {
        let module = match path.rsplit_once('.').map(|(_, extension)| extension) {
            Some("cjs") => Module::Cjs(text(file)?),
            Some("mjs") => Module::Js(text(file)?),
            Some("js") if module_package => Module::Js(text(file)?),
            Some("js") => Module::Cjs(text(file)?),
            _ => continue,
        };
        modules.insert(path, module);
    }
    if !modules.contains_key(entry) {
        return Err("Deployment entrypoint must be a packaged JavaScript module.".into());
    }
    let specifier = serde_json::to_string(&format!("./{entry}")).map_err(|error| error.to_string())?;
    let main = format!("import program from {specifier};\n{WRAPPER}");
    modules.insert(MAIN.to_owned(), Module::Js(main));
    let bytes = serde_json::to_vec(&Bundle { main_module: MAIN.to_owned(), modules, node_compat: true })
        .map_err(|error| error.to_string())?;
    Bundle::parse(&bytes)?;
    Ok(bytes)
}

fn text(file: File) -> Result<String, String> {
    String::from_utf8(file.bytes).map_err(|_| "Deployment contains a JavaScript module that is not UTF-8.".to_owned())
}
