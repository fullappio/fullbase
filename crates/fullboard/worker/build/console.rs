use std::{collections::BTreeMap, error::Error, fs, io, path::Path};

use serde_json::json;
use tree_sitter::{Node, Parser};

#[path = "console/oauth.rs"]
mod oauth;

type BuildResult<T> = Result<T, Box<dyn Error>>;

pub fn generate(root: &Path, output: &Path) -> BuildResult<()> {
    let mut parser = Parser::new();
    parser.set_language(&tree_sitter_php::LANGUAGE_PHP.into())?;
    for kind in ["project", "organization"] {
        let input = root.join(format!("app/config/scopes/{kind}.php"));
        println!("cargo:rerun-if-changed={}", input.display());
        let source = fs::read_to_string(input)?;
        let document = parser.parse(&source, None).ok_or("unable to parse Console scopes")?;
        let root = document.root_node();
        let array = children(root)
            .find(|node| node.kind() == "return_statement")
            .and_then(|node| node.named_child(0))
            .ok_or("missing Console scope array")?;
        let descriptors = elements(array)?
            .map(|entry| {
                let id = literal(required(entry, 0)?, &source)?;
                let settings = properties(required(entry, 1)?, &source)?;
                Ok(json!({
                    "$id":id,
                    "description":string(&settings,"description",&source)?.unwrap_or_default(),
                    "category":string(&settings,"category",&source)?.unwrap_or_default(),
                    "deprecated":boolean(&settings,"deprecated",&source)?.unwrap_or_default(),
                }))
            })
            .collect::<BuildResult<Vec<_>>>()?;
        write(output, &format!("console-{kind}-scopes.json"), &descriptors)?;
    }
    let input = root.join("app/config/sdks.php");
    println!("cargo:rerun-if-changed={}", input.display());
    let source = fs::read_to_string(input)?;
    let document = parser.parse(&source, None).ok_or("unable to parse the published SDK catalog")?;
    let array = children(document.root_node())
        .filter(|node| node.kind() == "expression_statement")
        .filter_map(|node| node.named_child(0))
        .find(|node| {
            node.kind() == "assignment_expression"
                && node.named_child(0).is_some_and(|key| key.utf8_text(source.as_bytes()) == Ok("$platforms"))
        })
        .and_then(|node| node.named_child(1))
        .ok_or("SDK platform table is missing")?;
    let mut versions = BTreeMap::new();
    for platform in elements(array)? {
        let settings = properties(required(platform, 1)?, &source)?;
        let family = settings.get("key").ok_or("SDK platform has no family")?.utf8_text(source.as_bytes())?;
        let family = family.strip_prefix("APP_SDK_PLATFORM_").ok_or("invalid SDK family")?.to_ascii_lowercase();
        let sdks = settings.get("sdks").ok_or("SDK platform has no languages")?;
        for language in elements(*sdks)? {
            let settings = properties(required(language, 0)?, &source)?;
            if boolean(&settings, "dev", &source)? == Some(true)
                || boolean(&settings, "enabled", &source)? == Some(false)
            {
                continue;
            }
            let key = string(&settings, "key", &source)?.ok_or("SDK has no language key")?;
            let version = string(&settings, "version", &source)?.ok_or("SDK has no version")?;
            versions.insert(format!("{family}-{key}"), version);
        }
    }
    write(output, "console-sdk-versions.json", &versions)?;
    oauth::generate(&mut parser, root, output)
}

fn properties<'tree>(array: Node<'tree>, source: &str) -> BuildResult<BTreeMap<String, Node<'tree>>> {
    elements(array)?.map(|entry| Ok((literal(required(entry, 0)?, source)?, required(entry, 1)?))).collect()
}

fn string(properties: &BTreeMap<String, Node<'_>>, key: &str, source: &str) -> BuildResult<Option<String>> {
    properties.get(key).map(|node| literal(*node, source)).transpose()
}

fn boolean(properties: &BTreeMap<String, Node<'_>>, key: &str, source: &str) -> BuildResult<Option<bool>> {
    properties
        .get(key)
        .map(|node| match node.utf8_text(source.as_bytes())? {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(format!("Console property {key} is not a PHP boolean literal").into()),
        })
        .transpose()
}

fn literal(node: Node<'_>, source: &str) -> BuildResult<String> {
    let raw = node.utf8_text(source.as_bytes())?;
    let delimiter =
        raw.chars().next().filter(|c| matches!(c, '\'' | '"')).ok_or("Console property is not a string literal")?;
    let body = raw
        .strip_prefix(delimiter)
        .and_then(|raw| raw.strip_suffix(delimiter))
        .ok_or("unclosed Console string literal")?;
    let mut value = String::new();
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            value.push(c);
            continue;
        }
        match chars.peek().copied() {
            Some(next) if next == delimiter || next == '\\' || delimiter == '"' && next == '$' => {
                value.push(next);
                chars.next();
            }
            Some('n' | 'r' | 't' | 'v' | 'e' | 'f' | 'x' | '0'..='7' | 'u') if delimiter == '"' => {
                return Err("unsupported PHP escape in a Console descriptor".into());
            }
            _ => value.push(c),
        }
    }
    Ok(value)
}

fn required(node: Node<'_>, index: usize) -> BuildResult<Node<'_>> {
    node.named_child(index).ok_or_else(|| "incomplete Console configuration entry".into())
}

fn elements(node: Node<'_>) -> BuildResult<impl Iterator<Item = Node<'_>>> {
    if node.kind() != "array_creation_expression" {
        return Err("expected a literal PHP array in the Console configuration".into());
    }
    Ok(children(node).filter(|node| node.kind() == "array_element_initializer"))
}

fn children(node: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    (0..node.named_child_count()).filter_map(move |index| node.named_child(index))
}

fn write(output: &Path, name: &str, value: &impl serde::Serialize) -> BuildResult<()> {
    serde_json::to_writer(io::BufWriter::new(fs::File::create(output.join(name))?), value)?;
    Ok(())
}
