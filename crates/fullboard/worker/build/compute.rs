use std::{fs, io, path::Path};

use serde_json::{Map, Value};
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
            event_tree(array, &source)?
        } else {
            let mut entries = Map::new();
            for (name, framework) in elements(array, &source)? {
                let adapters = elements(framework, &source)?
                    .into_iter()
                    .find(|(name, _)| *name == "adapters")
                    .ok_or("framework has no adapters")?
                    .1;
                let adapters = elements(adapters, &source)?.into_iter().map(|(name, _)| Value::from(name)).collect();
                entries.insert(name.to_owned(), Value::Array(adapters));
            }
            entries
        };
        if entries.is_empty() {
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
