use std::{collections::BTreeSet, fs, io::Write};

use regex::Regex;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::{REFERENCE, Result, write_record};

const PACKAGE_REVISION: &str = "d2da6695c9f9150a59386479777bd80e24485647";
const CATALOG_SHA256: &str = "68b8b3e7469432754ec54fe2e1afbf2a2e945103c33b0e294f0ef407a650494f";

pub enum Export {
    Contracts,
    Catalog,
}

pub fn run(args: &[String], mut output: impl Write, export: Export) -> Result<()> {
    let [path] = args else {
        return Err("usage: fullboard-migration runtime-contracts /path/to/pinned/Runtimes.php".into());
    };
    let source = fs::read_to_string(path)?;
    if format!("{:x}", Sha256::digest(source.as_bytes())) != CATALOG_SHA256 {
        return Err("the runtime catalog must match appwrite/php-runtimes pinned by the source commit".into());
    }
    let family =
        Regex::new(r"^\s*\$(\w+) = new Runtime\('([^']+)', '([^']+)', '([^']+)'(, \[Runtime::SERVICE_SITES\])?\);")?;
    let version = Regex::new(
        r"^\s*\$(\w+)->addVersion\('([^']+)', '([^']+)', '([^']+)'\.\$this->version\.'([^']+)', \[([^\]]+)\](, true)?\);",
    )?;
    let mut catalog = None;
    let mut identifiers = BTreeSet::new();
    let mut records = Vec::new();
    for (index, line) in source.lines().enumerate() {
        if line.contains("= new Runtime(") {
            catalog = Some(family.captures(line).ok_or("unsupported runtime declaration")?);
        }
        if !line.contains("->addVersion(") {
            continue;
        }
        let runtime = catalog.as_ref().ok_or("runtime version has no family")?;
        let build = version.captures(line).ok_or("unsupported runtime version declaration")?;
        if runtime[1] != build[1] {
            return Err("runtime version has the wrong family".into());
        }
        let key = &runtime[2];
        let variant = &build[2];
        let id = format!("{key}-{variant}");
        if !identifiers.insert(id.clone()) {
            return Err(format!("duplicate runtime ID: {id}").into());
        }
        let architectures =
            build[6].split(',').map(|arch| arch.trim().trim_start_matches("System::")).collect::<Vec<_>>();
        if matches!(export, Export::Catalog) {
            records.push(json!({
                "$id":id,"key":key,"name":&runtime[3],"version":variant,"base":&build[3],
                "image":format!("{}v5{}",&build[4],&build[5]),"logo":format!("{key}.png"),
                "supports":architectures.iter().map(|arch| arch.to_ascii_lowercase()).collect::<Vec<_>>()
            }));
            continue;
        }
        let route = match key {
            "static" | "flutter" => "static_assets_after_local_build",
            "node" | "deno" | "bun" => "adapt_to_worker_javascript",
            "python" | "python-ml" => "evaluate_python_workers",
            "rust" | "go" | "cpp" => "evaluate_wasm_recompilation",
            _ => "runtime_equivalence_required",
        };
        for (generation, config, allowlist) in [
            ("v5", "app/config/runtimes.php", None),
            ("v2", "app/config/runtimes-v2.php", Some("_APP_FUNCTIONS_RUNTIMES")),
        ] {
            records.push(json!({
                "reference":REFERENCE,"source":config,
                "contract_id":format!("runtime:{config}:{id}"),"runtime_id":id,"generation":generation,
                "upstream_revision":PACKAGE_REVISION,"upstream_sha256":CATALOG_SHA256,"upstream_line":index+1,
                "language":key,"name":&runtime[3],"version":variant,"historical_command":&runtime[4],
                "sites_only":runtime.get(5).is_some(),"deprecated":build.get(7).is_some(),"architectures":architectures,
                "base_image":&build[3],"executor_image":format!("{}{generation}{}",&build[4],&build[5]),
                "runtime_allowlist":allowlist,"candidate_path":route,"state":"unproven",
                "required_cases":["minimal","dependencies"]
            }));
        }
    }
    if records.is_empty() {
        return Err("the pinned runtime catalog is empty".into());
    }
    for record in records {
        write_record(&mut output, &record)?;
    }
    output.flush()?;
    Ok(())
}
