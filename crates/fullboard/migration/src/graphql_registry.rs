//! GraphQL contract registry.
//!
//! The registry is generated from the `graphql-metadata.json` produced by the
//! Worker build. It records every operation (query or mutation), every response
//! model and every model field, plus the declarations the generator could not
//! resolve.
//!
//! Output is deterministic: records are keyed and sorted by contract ID, and
//! the schema fingerprint used by `--check` is computed over a canonical
//! projection that ignores descriptions, line numbers, target paths and
//! scenario IDs. That keeps the lock stable when documentation or already
//! covered scenarios change while still detecting an operation, argument,
//! model or field change.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{BufReader, Write},
    path::PathBuf,
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{REFERENCE, Result, parity_http, port_target, write_record};

const LOCK: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/graphql-registry.lock.json");
const LOCK_VERSION: u32 = 1;

#[derive(Deserialize)]
struct Manifest {
    routes: Vec<Route>,
    models: BTreeMap<String, Model>,
    #[serde(default)]
    unresolved: Vec<Unresolved>,
}

#[derive(Deserialize)]
struct Route {
    source: String,
    line: usize,
    name: String,
    method: String,
    path: String,
    #[serde(default)]
    path_args: BTreeMap<String, String>,
    #[serde(default)]
    description: String,
    model: String,
    #[serde(default)]
    args: BTreeMap<String, Argument>,
}

#[derive(Deserialize)]
struct Argument {
    graphql_type: String,
    #[serde(default)]
    description: String,
}

#[derive(Deserialize)]
struct Model {
    #[serde(default)]
    any: bool,
    #[serde(default)]
    fields: BTreeMap<String, Field>,
}

#[derive(Deserialize)]
struct Field {
    #[serde(default)]
    types: Vec<String>,
    #[serde(default)]
    array: bool,
    #[serde(default)]
    description: String,
}

#[derive(Deserialize)]
struct Unresolved {
    source: String,
    line: usize,
    reason: String,
}

/// The schema lock. Counts make a truncated or duplicated manifest obvious;
/// the fingerprint covers the schema itself.
#[derive(Debug, Deserialize, PartialEq, Serialize)]
struct Lock {
    version: u32,
    reference: String,
    operations: usize,
    queries: usize,
    mutations: usize,
    models: usize,
    fields: usize,
    unresolved: usize,
    sha256: String,
}

struct Registry {
    records: BTreeMap<String, Value>,
    lock: Lock,
}

pub fn run(args: &[String], mut output: impl Write) -> Result<()> {
    let mut check = false;
    let mut write_lock = None;
    let mut positional = Vec::new();
    let mut arguments = args.iter();
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--check" => check = true,
            "--write-lock" => {
                let path = arguments.next().ok_or(
                    "usage: fullboard-migration graphql-contracts --write-lock <lock.json> <graphql-metadata.json>",
                )?;
                write_lock = Some(PathBuf::from(path));
            }
            _ => positional.push(argument.as_str()),
        }
    }
    if check && write_lock.is_some() {
        return Err("graphql-contracts accepts either --check or --write-lock, not both".into());
    }
    let (path, lock) = match positional.as_slice() {
        [path] => (*path, PathBuf::from(LOCK)),
        [path, lock] if check => (*path, PathBuf::from(*lock)),
        _ => {
            return Err(
                "usage: fullboard-migration graphql-contracts [--check [lock.json]|--write-lock <lock.json>] <graphql-metadata.json>"
                    .into(),
            );
        }
    };
    let manifest: Manifest = serde_json::from_reader(BufReader::new(File::open(path)?))?;
    let registry = build(manifest)?;
    if check {
        let expected: Lock = serde_json::from_reader(BufReader::new(File::open(&lock)?))?;
        return verify(&expected, &registry.lock);
    }
    if let Some(destination) = write_lock {
        fs::write(destination, format!("{}\n", serde_json::to_string_pretty(&registry.lock)?))?;
        return Ok(());
    }
    for record in registry.records.values() {
        write_record(&mut output, record)?;
    }
    output.flush()?;
    Ok(())
}

fn build(manifest: Manifest) -> Result<Registry> {
    let Manifest { routes, models, unresolved } = manifest;
    if routes.is_empty() {
        return Err("the GraphQL schema manifest contains no operations".into());
    }
    if models.is_empty() {
        return Err("the GraphQL schema manifest contains no models".into());
    }
    let fingerprint = schema_fingerprint(&routes, &models, &unresolved)?;
    let mut records = BTreeMap::new();
    let mut names = BTreeSet::new();
    let mut prepared = BTreeMap::new();
    parity_http::append_scenario_ids(&mut prepared)?;
    let mut queries = 0;
    let mut mutations = 0;
    for route in routes {
        let kind = match route.method.as_str() {
            "GET" => "query",
            "POST" | "PUT" | "PATCH" | "DELETE" => "mutation",
            _ => return Err("the GraphQL schema manifest contains an invalid HTTP method".into()),
        };
        if !names.insert(route.name.clone()) {
            return Err(format!("the GraphQL schema manifest repeats the field {}", route.name).into());
        }
        if !models.contains_key(&route.model) {
            return Err(format!("the GraphQL field {} references the unknown model {}", route.name, route.model).into());
        }
        let id = format!("graphql:{kind}:{}", route.name);
        let target = port_target(&route.source);
        let state = if target.is_some() { "partially_implemented" } else { "requires_implementation" };
        let arguments: BTreeMap<_, _> =
            route.args.iter().map(|(name, argument)| (name.clone(), argument.graphql_type.clone())).collect();
        let insert = records.insert(
            id.clone(),
            json!({
                "reference":REFERENCE, "id":id, "kind":kind, "name":route.name,
                "source_path":route.source, "line":route.line, "method":route.method, "path":route.path,
                "path_args":route.path_args, "description":route.description,
                "model":route.model, "arguments":arguments, "target":target, "state":state,
                "test_ids":prepared.remove(&id).unwrap_or_default(), "evidence":null
            }),
        );
        if insert.is_some() {
            return Err(format!("duplicate GraphQL contract ID {id}").into());
        }
        match kind {
            "query" => queries += 1,
            _ => mutations += 1,
        }
    }
    let mut fields = 0;
    for (name, model) in &models {
        let id = format!("graphql:model:{name}");
        records.insert(
            id.clone(),
            json!({
                "reference":REFERENCE, "id":id, "kind":"model", "name":name,
                "any":model.any, "field_count":model.fields.len(),
                "target":"crates/fullboard/worker/src/graphql/schema.rs", "state":"partially_implemented"
            }),
        );
        for (field, definition) in &model.fields {
            fields += 1;
            let id = format!("graphql:field:{name}.{field}");
            records.insert(
                id.clone(),
                json!({
                    "reference":REFERENCE, "id":id, "kind":"field", "name":field, "model":name,
                    "types":definition.types, "array":definition.array, "description":definition.description,
                    "target":"crates/fullboard/worker/src/graphql/schema.rs", "state":"partially_implemented"
                }),
            );
        }
    }
    let mut unresolved_ids = BTreeMap::<_, usize>::new();
    for entry in &unresolved {
        let base = format!("graphql_source:{}:{}", entry.source, entry.line);
        let index = unresolved_ids.entry(base.clone()).or_default();
        *index += 1;
        let id = format!("{base}:{index}");
        records.insert(
            id.clone(),
            json!({
                "reference":REFERENCE, "id":id, "kind":"source",
                "source_path":entry.source, "line":entry.line, "state":"requires_resolution", "reason":entry.reason
            }),
        );
    }
    let lock = Lock {
        version: LOCK_VERSION,
        reference: REFERENCE.to_owned(),
        operations: queries + mutations,
        queries,
        mutations,
        models: models.len(),
        fields,
        unresolved: unresolved.len(),
        sha256: fingerprint,
    };
    Ok(Registry { records, lock })
}

fn verify(expected: &Lock, actual: &Lock) -> Result<()> {
    let mut drift = Vec::new();
    if expected.version != LOCK_VERSION {
        drift.push(format!("lock version {} is not {}", expected.version, LOCK_VERSION));
    }
    if expected.reference != actual.reference {
        drift.push(format!("reference {} is not {}", expected.reference, actual.reference));
    }
    for (name, expected, actual) in [
        ("operations", expected.operations, actual.operations),
        ("queries", expected.queries, actual.queries),
        ("mutations", expected.mutations, actual.mutations),
        ("models", expected.models, actual.models),
        ("fields", expected.fields, actual.fields),
        ("unresolved", expected.unresolved, actual.unresolved),
    ] {
        if expected != actual {
            drift.push(format!("{name} {expected} != {actual}"));
        }
    }
    if expected.sha256 != actual.sha256 {
        drift.push(format!("schema sha256 {} != {}", expected.sha256, actual.sha256));
    }
    if drift.is_empty() {
        return Ok(());
    }
    Err(format!("GraphQL schema drift detected: {}", drift.join(", ")).into())
}

/// The lock projection deliberately leaves out descriptions, line numbers,
/// target paths and scenario IDs. Those move without changing the GraphQL
/// schema and would make `--check` noisy.
fn schema_fingerprint(routes: &[Route], models: &BTreeMap<String, Model>, unresolved: &[Unresolved]) -> Result<String> {
    let mut operations = routes
        .iter()
        .map(|route| {
            let arguments: BTreeMap<_, _> =
                route.args.iter().map(|(name, argument)| (name, &argument.graphql_type)).collect();
            (
                route.name.clone(),
                json!({
                    "name":route.name, "method":route.method, "path":route.path,
                    "path_args":route.path_args, "model":route.model, "arguments":arguments
                }),
            )
        })
        .collect::<Vec<_>>();
    operations.sort_by(|left, right| left.0.cmp(&right.0));
    let operations = operations.into_iter().map(|(_, operation)| operation).collect::<Vec<_>>();
    let models = models
        .iter()
        .map(|(name, model)| {
            let fields = model
                .fields
                .iter()
                .map(|(field, definition)| (field.clone(), json!({"types":definition.types, "array":definition.array})))
                .collect::<BTreeMap<_, _>>();
            (name.clone(), json!({"any":model.any, "fields":fields}))
        })
        .collect::<BTreeMap<_, _>>();
    let mut unresolved =
        unresolved.iter().map(|entry| format!("{}:{}:{}", entry.source, entry.line, entry.reason)).collect::<Vec<_>>();
    unresolved.sort();
    let projection = json!({"operations":operations, "models":models, "unresolved":unresolved});
    Ok(format!("{:x}", Sha256::digest(canonical(&projection).as_bytes())))
}

/// `serde_json::Value` keeps object insertion order; sorting keys makes the
/// fingerprint independent of how the projection was assembled.
fn canonical(value: &Value) -> String {
    match value {
        Value::Object(object) => {
            let sorted = object.iter().collect::<BTreeMap<_, _>>();
            let entries = sorted
                .iter()
                .map(|(key, value)| format!("{}:{}", serde_json::to_string(key).unwrap(), canonical(value)))
                .collect::<Vec<_>>();
            format!("{{{}}}", entries.join(","))
        }
        Value::Array(array) => {
            format!("[{}]", array.iter().map(canonical).collect::<Vec<_>>().join(","))
        }
        _ => serde_json::to_string(value).unwrap(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &str = r#"{
      "routes": [
        {
          "source": "src/Appwrite/Platform/Modules/Account/Http/Account/Get.php",
          "line": 10,
          "name": "accountGet",
          "method": "GET",
          "path": "/v1/account",
          "path_args": {},
          "description": "Get the account.",
          "model": "User",
          "args": {}
        },
        {
          "source": "src/Appwrite/Platform/Modules/Account/Http/Account/Update.php",
          "line": 20,
          "name": "accountUpdateName",
          "method": "PATCH",
          "path": "/v1/account/name",
          "path_args": {},
          "description": "Update the account name.",
          "model": "User",
          "args": {"name": {"graphql_type": "String!", "description": "New name."}}
        }
      ],
      "models": {
        "User": {
          "any": false,
          "fields": {
            "$id": {"types": ["String"], "array": false, "description": "User ID."},
            "name": {"types": ["String"], "array": false, "description": "User name."}
          }
        }
      },
      "unresolved": [
        {"source": "app/controllers/general.php", "line": 42, "reason": "dynamic route"}
      ]
    }"#;

    fn manifest(source: &str) -> Manifest {
        serde_json::from_str(source).unwrap()
    }

    fn render(registry: &Registry) -> Vec<String> {
        registry.records.values().map(|record| serde_json::to_string(record).unwrap()).collect()
    }

    #[test]
    fn registry_covers_every_route_model_and_field() {
        let registry = build(manifest(MANIFEST)).unwrap();
        assert_eq!(registry.lock.operations, 2);
        assert_eq!(registry.lock.queries, 1);
        assert_eq!(registry.lock.mutations, 1);
        assert_eq!(registry.lock.models, 1);
        assert_eq!(registry.lock.fields, 2);
        assert_eq!(registry.lock.unresolved, 1);
        assert_eq!(registry.records.len(), 6);
        assert!(registry.records.contains_key("graphql:query:accountGet"));
        assert!(registry.records.contains_key("graphql:mutation:accountUpdateName"));
        assert!(registry.records.contains_key("graphql:model:User"));
        assert!(registry.records.contains_key("graphql:field:User.$id"));
        assert!(registry.records.contains_key("graphql:field:User.name"));
        assert!(registry.records.contains_key("graphql_source:app/controllers/general.php:42:1"));
    }

    #[test]
    fn registry_output_is_deterministic() {
        let first = render(&build(manifest(MANIFEST)).unwrap());
        let second = render(&build(manifest(MANIFEST)).unwrap());
        assert_eq!(first, second);
    }

    #[test]
    fn descriptions_do_not_change_the_schema_fingerprint() {
        let baseline = build(manifest(MANIFEST)).unwrap().lock;
        let changed = MANIFEST.replace("Get the account.", "Read the current account.");
        let changed = build(manifest(&changed)).unwrap().lock;
        assert_eq!(baseline.sha256, changed.sha256);
        verify(&baseline, &changed).unwrap();
    }

    #[test]
    fn check_reports_a_field_type_drift() {
        let baseline = build(manifest(MANIFEST)).unwrap().lock;
        let changed = MANIFEST.replace(
            "\"types\": [\"String\"], \"array\": false, \"description\": \"User name.\"",
            "\"types\": [\"Int\"], \"array\": false, \"description\": \"User name.\"",
        );
        let changed = build(manifest(&changed)).unwrap().lock;
        let error = verify(&baseline, &changed).unwrap_err().to_string();
        assert!(error.contains("GraphQL schema drift detected"), "{error}");
        assert!(error.contains("schema sha256"), "{error}");
    }

    #[test]
    fn check_reports_an_added_field() {
        let baseline = build(manifest(MANIFEST)).unwrap().lock;
        let changed = MANIFEST.replace(
            "\"fields\": {\n            \"$id\"",
            "\"fields\": {\n            \"email\": {\"types\": [\"String\"], \"array\": false, \"description\": \"Email.\"},\n            \"$id\"",
        );
        let changed = build(manifest(&changed)).unwrap().lock;
        let error = verify(&baseline, &changed).unwrap_err().to_string();
        assert!(error.contains("fields 2 != 3"), "{error}");
    }

    #[test]
    fn duplicate_operation_names_are_rejected() {
        let duplicated = MANIFEST.replace("accountUpdateName", "accountGet");
        let error = build(manifest(&duplicated)).err().expect("duplicate names must fail").to_string();
        assert!(error.contains("repeats the field accountGet"), "{error}");
    }

    #[test]
    fn unknown_route_models_are_rejected() {
        let unknown = MANIFEST.replace("\"model\": \"User\"", "\"model\": \"Session\"");
        let error = build(manifest(&unknown)).err().expect("unknown model must fail").to_string();
        assert!(error.contains("unknown model Session"), "{error}");
    }
}
