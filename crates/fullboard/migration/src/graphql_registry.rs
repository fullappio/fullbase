use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{BufReader, Write},
};

use serde::Deserialize;
use serde_json::json;

use crate::{REFERENCE, Result, parity_http, port_target, write_record};

#[derive(Deserialize)]
struct Manifest {
    routes: Vec<Route>,
    unresolved: Vec<Unresolved>,
}

#[derive(Deserialize)]
struct Route {
    source: String,
    line: usize,
    name: String,
    method: String,
    path: String,
    model: String,
    args: BTreeMap<String, Argument>,
}

#[derive(Deserialize)]
struct Argument {
    graphql_type: String,
}

#[derive(Deserialize)]
struct Unresolved {
    source: String,
    line: usize,
    reason: String,
}

pub fn run(args: &[String], mut output: impl Write) -> Result<()> {
    let [path] = args else {
        return Err("usage: fullboard-migration graphql-contracts <graphql-metadata.json>".into());
    };
    let manifest: Manifest = serde_json::from_reader(BufReader::new(File::open(path)?))?;
    if manifest.routes.is_empty() {
        return Err("the GraphQL schema manifest contains no operations".into());
    }
    let mut ids = BTreeSet::new();
    let mut prepared = BTreeMap::new();
    parity_http::append_scenario_ids(&mut prepared)?;
    for route in manifest.routes {
        let kind = match route.method.as_str() {
            "GET" => "query",
            "POST" | "PUT" | "PATCH" | "DELETE" => "mutation",
            _ => return Err("the GraphQL schema manifest contains an invalid HTTP method".into()),
        };
        let id = format!("graphql:{kind}:{}", route.name);
        if !ids.insert(id.clone()) {
            return Err(format!("duplicate GraphQL contract ID {id}").into());
        }
        let target = port_target(&route.source);
        let state = if target.is_some() { "partially_implemented" } else { "requires_implementation" };
        let args: BTreeMap<_, _> = route.args.into_iter().map(|(name, arg)| (name, arg.graphql_type)).collect();
        write_record(
            &mut output,
            &json!({
                "reference":REFERENCE, "id":id, "kind":kind, "name":route.name,
                "source_path":route.source, "line":route.line, "method":route.method, "path":route.path,
                "model":route.model, "arguments":args, "target":target, "state":state,
                "test_ids":prepared.remove(&id).unwrap_or_default(), "evidence":null
            }),
        )?;
    }
    let mut unresolved_ids = BTreeMap::<_, usize>::new();
    for entry in manifest.unresolved {
        let base = format!("graphql_source:{}:{}", entry.source, entry.line);
        let index = unresolved_ids.entry(base.clone()).or_default();
        *index += 1;
        write_record(
            &mut output,
            &json!({
                "reference":REFERENCE, "id":format!("{base}:{index}"), "kind":"source",
                "source_path":entry.source, "line":entry.line, "state":"requires_resolution", "reason":entry.reason
            }),
        )?;
    }
    output.flush()?;
    Ok(())
}
