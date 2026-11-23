use std::{collections::BTreeMap, fs, io, path::Path};

use serde_json::{Map, Value, json};
use tree_sitter::{Node, Parser};

pub fn generate(root: &Path, output: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let mut parser = Parser::new();
    parser.set_language(&tree_sitter_php::LANGUAGE_PHP.into())?;
    for (config, filename) in [("events", "compute-events.json"), ("frameworks", "compute-frameworks.json")] {
        let input = root.join(format!("app/config/{config}.php"));
        println!("cargo:rerun-if-changed={}", input.display());
        let source = fs::read_to_string(input)?;
        let tree = parser.parse(&source, None).ok_or("unable to parse Appwrite compute configuration")?;
        let mut cursor = tree.root_node().walk();
        let statement = tree
            .root_node()
            .named_children(&mut cursor)
            .find(|child| child.kind() == "return_statement")
            .ok_or("missing compute configuration")?;
        let array = statement
            .named_child(0)
            .filter(|node| node.kind() == "array_creation_expression")
            .ok_or("compute configuration is not an array")?;
        let entries = if config == "events" {
            Value::Object(event_tree(array, &source)?)
        } else {
            Value::Array(frameworks(root, array, &source)?)
        };
        if entries.as_object().is_some_and(Map::is_empty) || entries.as_array().is_some_and(Vec::is_empty) {
            return Err("Appwrite compute configuration is empty".into());
        }
        serde_json::to_writer(io::BufWriter::new(fs::File::create(output.join(filename))?), &entries)?;
    }
    Ok(())
}

fn elements<'tree, 'source>(
    node: Node<'tree>,
    source: &'source str,
) -> Result<Vec<(&'source str, Node<'tree>)>, Box<dyn std::error::Error>> {
    if node.kind() != "array_creation_expression" {
        return Err("compute configuration has an unexpected value".into());
    }
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|child| child.kind() == "array_element_initializer")
        .map(|entry| {
            let key = entry.named_child(0).ok_or("missing compute configuration key")?;
            let key = key
                .utf8_text(source.as_bytes())?
                .strip_prefix('\'')
                .and_then(|key| key.strip_suffix('\''))
                .ok_or("compute configuration key is not a PHP string literal")?;
            let value = entry.named_child(1).ok_or("missing compute configuration value")?;
            Ok((key, value))
        })
        .collect()
}

fn event_tree(node: Node<'_>, source: &str) -> Result<Map<String, Value>, Box<dyn std::error::Error>> {
    let mut result = Map::new();
    for (key, value) in elements(node, source)? {
        if key == "$resource" && value.utf8_text(source.as_bytes())? == "true" {
            result.insert(key.to_owned(), Value::Bool(true));
        } else if !key.starts_with('$') {
            result.insert(key.to_owned(), Value::Object(event_tree(value, source)?));
        }
    }
    Ok(result)
}

fn frameworks(root: &Path, array: Node<'_>, source: &str) -> Result<Vec<Value>, Box<dyn std::error::Error>> {
    let catalog = root.join("crates/fullboard/runtime_catalog.jsonl");
    println!("cargo:rerun-if-changed={}", catalog.display());
    println!("cargo:rerun-if-changed={}", root.join("app/config/template-runtimes.php").display());
    let raw = fs::read_to_string(catalog)?;
    let mut by_family: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for line in raw.lines() {
        let runtime: Value = serde_json::from_str(line)?;
        let name = runtime["key"].as_str().ok_or("runtime has no family")?;
        let version = runtime["version"].as_str().ok_or("runtime has no version")?;
        by_family.entry(name.to_ascii_uppercase()).or_default().push(format!("{name}-{version}"));
    }
    let mut frameworks = Vec::new();
    for (key, framework) in elements(array, source)? {
        let settings: BTreeMap<_, _> = elements(framework, source)?.into_iter().collect();
        let name = string_setting(&settings, "name", source)?.ok_or("framework has no name")?;
        let default_runtime = string_setting(&settings, "buildRuntime", source)?.ok_or("framework has no runtime")?;
        let node = *settings.get("runtimes").ok_or("framework has no runtime families")?;
        let mut runtimes = Vec::new();
        for family in runtime_families(node, source)? {
            runtimes.extend(by_family.get(family).ok_or("framework runtime family is not registered")?.iter());
        }
        let adapters = *settings.get("adapters").ok_or("framework has no adapters")?;
        let mut response_adapters = Vec::new();
        for (key, adapter) in elements(adapters, source)? {
            let settings: BTreeMap<_, _> = elements(adapter, source)?.into_iter().collect();
            response_adapters.push(json!({
                "key":key,
                "installCommand":string_setting(&settings,"installCommand",source)?.unwrap_or_default(),
                "buildCommand":string_setting(&settings,"buildCommand",source)?.unwrap_or_default(),
                "outputDirectory":string_setting(&settings,"outputDirectory",source)?.unwrap_or_default(),
                "fallbackFile":string_setting(&settings,"fallbackFile",source)?,
            }));
        }
        frameworks.push(json!({
            "key": key, "name": name, "buildRuntime": default_runtime, "runtimes": runtimes, "adapters":response_adapters
        }));
    }
    Ok(frameworks)
}

fn php_string<'a>(node: Node<'_>, source: &'a str) -> Result<&'a str, Box<dyn std::error::Error>> {
    Ok(node
        .utf8_text(source.as_bytes())?
        .strip_prefix('\'')
        .and_then(|text| text.strip_suffix('\''))
        .ok_or("compute configuration value is not a PHP string literal")?)
}

fn string_setting<'a>(
    settings: &BTreeMap<&str, Node<'_>>,
    name: &str,
    source: &'a str,
) -> Result<Option<&'a str>, Box<dyn std::error::Error>> {
    settings.get(name).map(|node| php_string(*node, source)).transpose()
}

fn runtime_families<'a>(node: Node<'_>, source: &'a str) -> Result<Vec<&'a str>, Box<dyn std::error::Error>> {
    if node.kind() == "subscript_expression" {
        let var = node.named_child(0).ok_or("framework runtime families have no variable")?;
        if var.utf8_text(source.as_bytes())? != "$templateRuntimes" {
            return Err("unsupported framework runtime family catalog".into());
        }
        let key = node.named_child(1).ok_or("framework runtime families have no key")?;
        return Ok(vec![php_string(key, source)?]);
    }
    if node.kind() != "function_call_expression"
        || node.named_child(0).ok_or("framework runtime resolver has no name")?.utf8_text(source.as_bytes())?
            != "array_merge"
    {
        return Err("unsupported framework runtime expression".into());
    }
    let arguments = node.named_child(1).ok_or("framework runtime resolver has no arguments")?;
    let mut cursor = arguments.walk();
    let mut families = Vec::new();
    for argument in arguments.named_children(&mut cursor).filter(|argument| argument.kind() == "argument") {
        families
            .extend(runtime_families(argument.named_child(0).ok_or("missing framework runtime argument")?, source)?);
    }
    Ok(families)
}
