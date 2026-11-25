//! Runtime contracts and the pinned runtime catalog.
//!
//! `runtime-contracts` extracts every version from the `appwrite/runtimes`
//! `Runtimes.php` pinned by `composer.lock`: language, display name, version,
//! historical entrypoint, architecture supports, base/executor images and the
//! sites-only/deprecated flags. `runtime-catalog` emits the descriptor list the
//! Worker embeds from `crates/fullboard/runtime_catalog.jsonl`.
//!
//! `--check` fails when the extracted catalog differs from the committed one,
//! or when the two worker modules no longer resolve their `include_str!` to the
//! same file: `runtimes.rs` serves the descriptors and
//! `compute_runtime/catalog.rs` filters them by architecture.

use std::{
    collections::BTreeSet,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{REFERENCE, Result, write_record};

const PACKAGE_REVISION: &str = "d2da6695c9f9150a59386479777bd80e24485647";
const CATALOG_SHA256: &str = "68b8b3e7469432754ec54fe2e1afbf2a2e945103c33b0e294f0ef407a650494f";

pub enum Export {
    Contracts,
    Catalog,
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
struct Descriptor {
    #[serde(rename = "$id")]
    id: String,
    key: String,
    name: String,
    version: String,
    base: String,
    image: String,
    logo: String,
    supports: Vec<String>,
}

#[derive(Debug, PartialEq)]
struct RuntimeVersion {
    id: String,
    key: String,
    name: String,
    version: String,
    entrypoint: String,
    base_image: String,
    image_prefix: String,
    image_suffix: String,
    architectures: Vec<String>,
    supports: Vec<String>,
    sites_only: bool,
    deprecated: bool,
    line: usize,
}

pub fn run(args: &[String], mut output: impl Write, export: Export) -> Result<()> {
    let mut check = false;
    let mut positional = Vec::new();
    for argument in args {
        if argument == "--check" {
            check = true;
        } else {
            positional.push(argument.as_str());
        }
    }
    let (path, catalog) = match positional.as_slice() {
        [path] => (*path, workspace_catalog()),
        [path, catalog] if check => (*path, PathBuf::from(*catalog)),
        _ => {
            return Err(
                "usage: fullboard-migration runtime-contracts|runtime-catalog [--check [runtime_catalog.jsonl]] <Runtimes.php>"
                    .into(),
            );
        }
    };
    let source = fs::read_to_string(path)?;
    let actual = format!("{:x}", Sha256::digest(source.as_bytes()));
    if actual != CATALOG_SHA256 {
        return Err(format!(
            "the runtime catalog must match appwrite/runtimes pinned by the source commit (sha256 {actual})"
        )
        .into());
    }
    let versions = extract(&source)?;
    if check {
        return verify(&versions, &catalog, &export);
    }
    let records = match export {
        Export::Catalog => catalog_records(&versions).into_iter().map(Value::Object).collect::<Vec<_>>(),
        Export::Contracts => contract_records(&versions),
    };
    for record in records {
        write_record(&mut output, &record)?;
    }
    output.flush()?;
    Ok(())
}

fn extract(source: &str) -> Result<Vec<RuntimeVersion>> {
    let family =
        Regex::new(r"^\s*\$(\w+) = new Runtime\('([^']+)', '([^']+)', '([^']+)'(, \[Runtime::SERVICE_SITES\])?\);")?;
    let version = Regex::new(
        r"^\s*\$(\w+)->addVersion\('([^']+)', '([^']+)', '([^']+)'\.\$this->version\.'([^']+)', \[([^\]]+)\](, true)?\);",
    )?;
    let mut current: Option<(String, String, String, String, bool)> = None;
    let mut families = BTreeSet::new();
    let mut identifiers = BTreeSet::new();
    let mut versions = Vec::new();
    for (index, line) in source.lines().enumerate() {
        if line.contains("= new Runtime(") {
            let declaration = family.captures(line).ok_or("unsupported runtime declaration")?;
            let key = declaration[2].to_owned();
            if !families.insert(key.clone()) {
                return Err(format!("duplicate runtime family: {key}").into());
            }
            current = Some((
                declaration[1].to_owned(),
                key,
                declaration[3].to_owned(),
                declaration[4].to_owned(),
                declaration.get(5).is_some(),
            ));
            continue;
        }
        if !line.contains("->addVersion(") {
            continue;
        }
        let declaration = version.captures(line).ok_or("unsupported runtime version declaration")?;
        let (variable, key, name, entrypoint, sites_only) =
            current.as_ref().ok_or("runtime version has no family")?;
        if variable != &declaration[1] {
            return Err("runtime version has the wrong family".into());
        }
        let variant = &declaration[2];
        let id = format!("{key}-{variant}");
        if !identifiers.insert(id.clone()) {
            return Err(format!("duplicate runtime ID: {id}").into());
        }
        let architectures = declaration[6]
            .split(',')
            .map(|architecture| architecture.trim().trim_start_matches("System::").to_owned())
            .filter(|architecture| !architecture.is_empty())
            .collect::<Vec<_>>();
        if architectures.is_empty() {
            return Err(format!("runtime {id} has no architectures").into());
        }
        versions.push(RuntimeVersion {
            id,
            key: key.clone(),
            name: name.clone(),
            version: variant.to_owned(),
            entrypoint: entrypoint.clone(),
            base_image: declaration[3].to_owned(),
            image_prefix: declaration[4].to_owned(),
            image_suffix: declaration[5].to_owned(),
            supports: architectures.iter().map(|architecture| architecture.to_ascii_lowercase()).collect(),
            architectures,
            sites_only: *sites_only,
            deprecated: declaration.get(7).is_some(),
            line: index + 1,
        });
    }
    if versions.is_empty() {
        return Err("the pinned runtime catalog is empty".into());
    }
    Ok(versions)
}

fn catalog_records(versions: &[RuntimeVersion]) -> Vec<serde_json::Map<String, Value>> {
    versions
        .iter()
        .map(|runtime| {
            let descriptor = Descriptor {
                id: runtime.id.clone(),
                key: runtime.key.clone(),
                name: runtime.name.clone(),
                version: runtime.version.clone(),
                base: runtime.base_image.clone(),
                image: executor_image(runtime, "v5"),
                logo: format!("{}.png", runtime.key),
                supports: runtime.supports.clone(),
            };
            match serde_json::to_value(descriptor).unwrap() {
                Value::Object(object) => object,
                _ => unreachable!("a descriptor always serializes to an object"),
            }
        })
        .collect()
}

fn contract_records(versions: &[RuntimeVersion]) -> Vec<Value> {
    let mut records = Vec::new();
    for runtime in versions {
        let candidate_path = match runtime.key.as_str() {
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
                "contract_id":format!("runtime:{config}:{}",runtime.id),"runtime_id":runtime.id,"generation":generation,
                "upstream_revision":PACKAGE_REVISION,"upstream_sha256":CATALOG_SHA256,"upstream_line":runtime.line,
                "language":runtime.key,"name":runtime.name,"version":runtime.version,
                "entrypoint":runtime.entrypoint,"historical_command":runtime.entrypoint,
                "sites_only":runtime.sites_only,"deprecated":runtime.deprecated,"architectures":runtime.architectures,
                "base_image":runtime.base_image,"executor_image":executor_image(runtime, generation),
                "specs":{
                    "base_image":runtime.base_image,
                    "executor_images":{"v5":executor_image(runtime, "v5"),"v2":executor_image(runtime, "v2")},
                    "supports":runtime.supports,"sites_only":runtime.sites_only,"deprecated":runtime.deprecated
                },
                "runtime_allowlist":allowlist,"candidate_path":candidate_path,"state":"unproven",
                "required_cases":["minimal","dependencies"]
            }));
        }
    }
    records
}

fn executor_image(runtime: &RuntimeVersion, generation: &str) -> String {
    format!("{}{}{}", runtime.image_prefix, generation, runtime.image_suffix)
}

fn verify(versions: &[RuntimeVersion], catalog: &Path, export: &Export) -> Result<()> {
    let expected = fs::read_to_string(catalog)
        .map_err(|error| format!("cannot read the committed runtime catalog {}: {error}", catalog.display()))?;
    validate_catalog(&expected)?;
    let generated = render_catalog(&versions);
    if expected.trim_end() != generated.trim_end() {
        let line = first_difference(&expected, &generated);
        return Err(format!(
            "runtime catalog drift detected at line {line} of {}; regenerate with `runtime-catalog`",
            catalog.display()
        )
        .into());
    }
    if catalog == workspace_catalog() {
        verify_worker_bindings(catalog)?;
    }
    if matches!(export, Export::Contracts) {
        verify_contracts(&contract_records(versions))?;
    }
    Ok(())
}

fn render_catalog(versions: &[RuntimeVersion]) -> String {
    let mut output = Vec::new();
    for record in catalog_records(versions) {
        write_record(&mut output, &record).unwrap();
    }
    String::from_utf8(output).unwrap()
}

fn validate_catalog(source: &str) -> Result<()> {
    let mut identifiers = BTreeSet::new();
    for (index, line) in source.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let descriptor: Descriptor = serde_json::from_str(line)
            .map_err(|error| format!("runtime catalog line {}: {error}", index + 1))?;
        if descriptor.id != format!("{}-{}", descriptor.key, descriptor.version) {
            return Err(format!("runtime catalog line {} has an inconsistent ID", index + 1).into());
        }
        if descriptor.key.is_empty()
            || descriptor.name.is_empty()
            || descriptor.version.is_empty()
            || descriptor.base.is_empty()
            || descriptor.image.is_empty()
            || descriptor.logo.is_empty()
            || descriptor.supports.is_empty()
        {
            return Err(format!("runtime catalog line {} has an empty descriptor field", index + 1).into());
        }
        if !identifiers.insert(descriptor.id.clone()) {
            return Err(format!("duplicate runtime catalog ID: {}", descriptor.id).into());
        }
    }
    if identifiers.is_empty() {
        return Err("the committed runtime catalog is empty".into());
    }
    Ok(())
}

fn verify_contracts(records: &[Value]) -> Result<()> {
    let mut identifiers = BTreeSet::new();
    for record in records {
        let id = record["contract_id"].as_str().ok_or("runtime contract has no ID")?;
        if !identifiers.insert(id.to_owned()) {
            return Err(format!("duplicate runtime contract ID: {id}").into());
        }
        if record["entrypoint"].as_str().is_none_or(str::is_empty) {
            return Err(format!("runtime contract {id} has no entrypoint").into());
        }
        if !record["specs"].is_object() {
            return Err(format!("runtime contract {id} has no specifications").into());
        }
        if record["name"].as_str().is_none_or(str::is_empty)
            || record["version"].as_str().is_none_or(str::is_empty)
        {
            return Err(format!("runtime contract {id} has no name or version").into());
        }
    }
    Ok(())
}

/// Both Worker modules read the same committed file. `runtimes.rs` opens
/// `../../runtime_catalog.jsonl` from `src/`; `compute_runtime/catalog.rs`
/// opens `../../../runtime_catalog.jsonl` from `src/compute_runtime/`.
fn verify_worker_bindings(catalog: &Path) -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let worker = root.join("crates/fullboard/worker/src");
    let catalog = catalog.canonicalize()?;
    for (module, include) in [
        ("compute_runtime/catalog.rs", "../../../runtime_catalog.jsonl"),
        ("runtimes.rs", "../../runtime_catalog.jsonl"),
    ] {
        let source = worker.join(module);
        let resolved = source
            .parent()
            .ok_or_else(|| format!("cannot resolve the parent of {}", source.display()))?
            .join(include)
            .canonicalize()
            .map_err(|error| format!("{} does not resolve its runtime catalog: {error}", source.display()))?;
        if resolved != catalog {
            return Err(format!(
                "{} embeds {} instead of {}",
                source.display(),
                resolved.display(),
                catalog.display()
            )
            .into());
        }
    }
    Ok(())
}

fn workspace_catalog() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../crates/fullboard/runtime_catalog.jsonl")
}

fn first_difference(expected: &str, actual: &str) -> usize {
    let expected = expected.lines().collect::<Vec<_>>();
    let actual = actual.lines().collect::<Vec<_>>();
    for index in 0..expected.len().max(actual.len()) {
        if expected.get(index) != actual.get(index) {
            return index + 1;
        }
    }
    1
}

#[cfg(test)]
mod tests {
    use std::{env, fs};

    use super::*;

    const PINNED: &str = include_str!("../fixtures/Runtimes.php");

    fn path() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/Runtimes.php")
    }

    fn versions() -> Vec<RuntimeVersion> {
        extract(PINNED).unwrap()
    }

    #[test]
    fn catalog_export_matches_the_committed_catalog() {
        let generated = render_catalog(&versions());
        assert_eq!(generated, include_str!("../../../runtime_catalog.jsonl"));
        validate_catalog(&generated).unwrap();
    }

    #[test]
    fn contracts_cover_names_versions_entrypoints_and_specs() {
        let records = contract_records(&versions());
        assert_eq!(records.len(), 204);
        let first = &records[0];
        assert_eq!(first["runtime_id"], "node-14.5");
        assert_eq!(first["name"], "Node.js");
        assert_eq!(first["version"], "14.5");
        assert_eq!(first["entrypoint"], "bash helpers/server.sh");
        assert_eq!(first["specs"]["base_image"], "node:14.5.0-alpine3.12");
        assert_eq!(first["specs"]["supports"][0], "x86");
        assert_eq!(first["generation"], "v5");
        assert_eq!(records[1]["generation"], "v2");
        verify_contracts(&records).unwrap();
    }

    #[test]
    fn extraction_is_deterministic() {
        assert_eq!(versions(), versions());
        assert_eq!(contract_records(&versions()), contract_records(&versions()));
    }

    #[test]
    fn check_accepts_the_committed_catalog() {
        run(&["--check".into(), path().display().to_string()], Vec::new(), Export::Catalog).unwrap();
        run(&["--check".into(), path().display().to_string()], Vec::new(), Export::Contracts).unwrap();
    }

    #[test]
    fn check_rejects_a_tampered_catalog() {
        let root = tempfile::tempdir().unwrap();
        let catalog = root.path().join("runtime_catalog.jsonl");
        let source = include_str!("../../../runtime_catalog.jsonl").replacen("Node.js", "Node", 1);
        fs::write(&catalog, source).unwrap();
        let args = ["--check".to_owned(), path().display().to_string(), catalog.display().to_string()];
        let error = run(&args, Vec::new(), Export::Catalog).unwrap_err().to_string();
        assert!(error.contains("runtime catalog drift detected"), "{error}");
    }

    #[test]
    fn check_rejects_a_tampered_contract() {
        let mut records = contract_records(&versions());
        records[0]["specs"] = json!({});
        let error = verify_contracts(&records).unwrap_err().to_string();
        assert!(error.contains("has no specifications"), "{error}");
    }

    #[test]
    fn unpinned_sources_are_rejected() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("Runtimes.php");
        fs::write(&source, PINNED.replace("Node.js", "Node")).unwrap();
        let error =
            run(&[source.display().to_string()], Vec::new(), Export::Catalog).unwrap_err().to_string();
        assert!(error.contains("must match appwrite/runtimes"), "{error}");
    }

    #[test]
    fn unsupported_declarations_are_rejected() {
        let source = PINNED.replace(
            "$node = new Runtime('node', 'Node.js', 'bash helpers/server.sh');",
            "$node = new Runtime('node', 'Node.js');",
        );
        let error = extract(&source).unwrap_err().to_string();
        assert!(error.contains("unsupported runtime declaration"), "{error}");
    }

    #[test]
    fn duplicate_runtime_ids_are_rejected() {
        let source = PINNED.replace(
            "$node->addVersion('16.0'",
            "$node->addVersion('14.5'",
        );
        let error = extract(&source).unwrap_err().to_string();
        assert!(error.contains("duplicate runtime ID: node-14.5"), "{error}");
    }
}