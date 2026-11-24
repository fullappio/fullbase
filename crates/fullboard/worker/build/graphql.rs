use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

use serde::Serialize;
use tree_sitter::{Node, Parser, Tree};

#[derive(Serialize)]
struct Metadata {
    routes: Vec<Route>,
    models: BTreeMap<String, Model>,
    unresolved: Vec<Unresolved>,
}

#[derive(Serialize)]
struct Unresolved {
    source: String,
    line: usize,
    reason: &'static str,
}

#[derive(Serialize)]
struct Route {
    source: String,
    line: usize,
    name: String,
    method: String,
    path: String,
    /// Path segments that use an alias instead of the argument name.
    path_args: BTreeMap<String, String>,
    description: String,
    model: String,
    args: BTreeMap<String, Argument>,
}

#[derive(Clone, Serialize)]
struct Argument {
    graphql_type: String,
    description: String,
}

#[derive(Serialize)]
struct Model {
    any: bool,
    fields: BTreeMap<String, Field>,
}

#[derive(Serialize)]
struct Field {
    types: Vec<String>,
    array: bool,
    description: String,
}

/// Static methods a subclass overrides for an inherited action constructor.
/// Values are the resolved literal for names/paths/descriptions, and the raw
/// model expression for `getResponseModel()`.
#[derive(Default)]
struct Overrides {
    strings: BTreeMap<String, String>,
    models: BTreeMap<String, String>,
    /// `getPromptValues()` is non-empty for the most concrete provider class.
    prompt: Option<bool>,
}

struct Source {
    code: String,
    tree: Tree,
    overrides: Overrides,
}

impl Source {
    fn load(parser: &mut Parser, path: &Path) -> io::Result<Self> {
        let (code, tree) = parse(parser, path)?;
        Ok(Self { code, tree, overrides: Overrides::default() })
    }

    fn load_with_overrides(parser: &mut Parser, path: &Path, overrides: Overrides) -> io::Result<Self> {
        let (code, tree) = parse(parser, path)?;
        Ok(Self { code, tree, overrides })
    }

    fn text(&self, node: Node<'_>) -> &str {
        &self.code[node.byte_range()]
    }

    fn calls(&self, kind: &str) -> Vec<Node<'_>> {
        let mut calls = Vec::new();
        visit(self.tree.root_node(), &mut |node| {
            if node.kind() == "member_call_expression"
                && node.child_by_field_name("name").is_some_and(|name| self.text(name) == kind)
            {
                calls.push(node);
            }
        });
        calls.sort_by_key(Node::end_byte);
        calls
    }

    fn class(&self) -> Option<Node<'_>> {
        find_kind(self.tree.root_node(), "class_declaration")
    }

    fn is_abstract(&self) -> bool {
        let Some(class) = self.class() else { return false };
        children(class).iter().any(|child| child.kind() == "abstract_modifier")
    }

    fn parent_class(&self) -> Option<String> {
        let class = self.class()?;
        let clause = children(class).into_iter().find(|child| child.kind() == "base_clause")?;
        let name = children(clause).last().copied()?;
        Some(self.text(name).to_owned())
    }

    fn method(&self, name: &str) -> Option<Node<'_>> {
        let mut found = None;
        visit(self.tree.root_node(), &mut |node| {
            if node.kind() == "method_declaration"
                && node.child_by_field_name("name").is_some_and(|n| self.text(n) == name)
            {
                found = Some(node);
            }
        });
        found
    }

    /// The single value a method returns, when it has exactly one return statement.
    fn simple_return(&self, name: &str) -> Option<Node<'_>> {
        let method = self.method(name)?;
        let body = method.child_by_field_name("body")?;
        let mut returns = Vec::new();
        visit(body, &mut |node| {
            if node.kind() == "return_statement" {
                returns.extend(children(node));
            }
        });
        if returns.len() == 1 { returns.pop() } else { None }
    }

    fn resolve(&self, node: Node<'_>) -> Option<String> {
        self.resolve_expr(node, &BTreeMap::new())
    }

    fn resolve_expr(&self, node: Node<'_>, vars: &BTreeMap<String, String>) -> Option<String> {
        match node.kind() {
            "variable_name" => vars.get(self.text(node)).cloned(),
            "binary_expression" => {
                let left = node.child_by_field_name("left")?;
                let right = node.child_by_field_name("right")?;
                let operator = node.child_by_field_name("operator")?;
                if self.text(operator) != "." {
                    return None;
                }
                Some(self.resolve_expr(left, vars)? + &self.resolve_expr(right, vars)?)
            }
            "parenthesized_expression" => children(node).first().and_then(|node| self.resolve_expr(*node, vars)),
            _ => {
                if let Some(value) = literal(self.text(node)) {
                    return Some(value);
                }
                let name = node.child_by_field_name("name")?;
                let method = self.text(name);
                if method == "getBulkActionName" {
                    let singular = positional(node, 0)?;
                    return self.resolve_expr(singular, vars).map(|singular| singular + "s");
                }
                if let Some(value) = self.overrides.strings.get(method) {
                    return Some(value.clone());
                }
                if matches!(node.kind(), "member_call_expression" | "scoped_call_expression") {
                    if let Some(value) = self.simple_return(method) {
                        return self
                            .resolve_expr(value, &BTreeMap::new())
                            .or_else(|| model_name(self.text(value), &BTreeMap::new()));
                    }
                    return match method {
                        "getClientIdParamName" => Some("clientId".to_owned()),
                        "getClientSecretParamName" => Some("clientSecret".to_owned()),
                        _ => None,
                    };
                }
                None
            }
        }
    }

    /// Variables assigned in the constructor, resolved through `static::` helpers.
    fn constructor_vars(&self) -> BTreeMap<String, String> {
        let Some(method) = self.method("__construct") else { return BTreeMap::new() };
        let Some(body) = method.child_by_field_name("body") else { return BTreeMap::new() };
        let mut vars = BTreeMap::new();
        for _ in 0..3 {
            visit(body, &mut |node| {
                if node.kind() != "assignment_expression" {
                    return;
                }
                let (Some(left), Some(right)) = (node.child_by_field_name("left"), node.child_by_field_name("right"))
                else {
                    return;
                };
                if left.kind() != "variable_name" {
                    return;
                }
                let name = self.text(left).to_owned();
                if !vars.contains_key(&name)
                    && let Some(value) = self.resolve_expr(right, &vars)
                {
                    vars.insert(name, value);
                }
            });
        }
        vars
    }

    /// The expression a variable is assigned inside the constructor.
    fn constructor_assignment(&self, variable: &str) -> Option<Node<'_>> {
        let method = self.method("__construct")?;
        let body = method.child_by_field_name("body")?;
        let mut found = None;
        visit(body, &mut |node| {
            if node.kind() != "assignment_expression" || found.is_some() {
                return;
            }
            let (Some(left), Some(right)) = (node.child_by_field_name("left"), node.child_by_field_name("right"))
            else {
                return;
            };
            if left.kind() == "variable_name" && self.text(left) == variable {
                found = Some(right);
            }
        });
        found
    }

    /// Resolve an expression that computes one or more model names.
    fn model_list(&self, node: Node<'_>, constants: &BTreeMap<String, String>) -> Vec<String> {
        match node.kind() {
            "array_creation_expression" => {
                let mut models = Vec::new();
                for element in children(node) {
                    if element.kind() != "array_element_initializer" {
                        continue;
                    }
                    if let Some(value) = children(element).last() {
                        models.extend(self.model_list(*value, constants));
                    }
                }
                models
            }
            "function_call_expression" => {
                let function = node.child_by_field_name("function").map(|node| self.text(node));
                if let Some(function) = function
                    && function.trim_start_matches('\\').rsplit('\\').next() == Some("array_values")
                    && let Some(argument) = positional(node, 0)
                {
                    return self.model_list(argument, constants);
                }
                Vec::new()
            }
            "variable_name" => self
                .constructor_assignment(self.text(node))
                .map(|node| self.model_list(node, constants))
                .unwrap_or_default(),
            "member_call_expression" | "scoped_call_expression" => {
                let Some(name) = node.child_by_field_name("name") else { return Vec::new() };
                let method = self.text(name);
                if let Some(model) = self.overrides.models.get(method) {
                    return model_name(model, constants).into_iter().collect();
                }
                self.simple_return(method).map(|node| self.model_list(node, constants)).unwrap_or_default()
            }
            "parenthesized_expression" => {
                children(node).first().map(|node| self.model_list(*node, constants)).unwrap_or_default()
            }
            _ => model_name(self.text(node), constants).into_iter().collect(),
        }
    }

    /// Resolve a rule's declared type, including arrays returned by helper methods.
    fn rule_types(&self, node: Node<'_>, constants: &BTreeMap<String, String>) -> Vec<String> {
        match node.kind() {
            "array_creation_expression" => {
                let mut types = Vec::new();
                for element in children(node) {
                    if element.kind() != "array_element_initializer" {
                        continue;
                    }
                    if let Some(value) = children(element).last() {
                        types.extend(self.rule_types(*value, constants));
                    }
                }
                types
            }
            "function_call_expression" => {
                let function = node.child_by_field_name("function").map(|node| self.text(node));
                if let Some(function) = function
                    && function.trim_start_matches('\\').rsplit('\\').next() == Some("array_values")
                    && let Some(argument) = positional(node, 0)
                {
                    return self.rule_types(argument, constants);
                }
                model_type(self.text(node), constants).into_iter().collect()
            }
            "variable_name" => self
                .constructor_assignment(self.text(node))
                .map(|node| self.rule_types(node, constants))
                .unwrap_or_default(),
            "member_call_expression" | "scoped_call_expression" => {
                let Some(name) = node.child_by_field_name("name") else { return Vec::new() };
                let method = self.text(name);
                if let Some(model) = self.overrides.models.get(method) {
                    return model_name(model, constants).into_iter().collect();
                }
                self.simple_return(method).map(|node| self.rule_types(node, constants)).unwrap_or_default()
            }
            "parenthesized_expression" => {
                children(node).first().map(|node| self.rule_types(*node, constants)).unwrap_or_default()
            }
            _ => model_type(self.text(node), constants).into_iter().collect(),
        }
    }
}

fn parse(parser: &mut Parser, path: &Path) -> io::Result<(String, Tree)> {
    let code = fs::read_to_string(path)?;
    let tree = parser.parse(&code, None).ok_or_else(|| io::Error::other("PHP metadata parse interrupted"))?;
    Ok((code, tree))
}

fn children(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).filter(|child| child.kind() != "comment").collect()
}

fn find_kind<'a>(node: Node<'a>, kind: &str) -> Option<Node<'a>> {
    if node.kind() == kind {
        return Some(node);
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if let Some(found) = find_kind(child, kind) {
            return Some(found);
        }
    }
    None
}

fn visit<'a>(node: Node<'a>, operation: &mut impl FnMut(Node<'a>)) {
    operation(node);
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        visit(child, operation);
    }
}

fn args(node: Node<'_>) -> Vec<Node<'_>> {
    node.child_by_field_name("arguments")
        .or_else(|| children(node).into_iter().find(|child| child.kind() == "arguments"))
        .map(children)
        .unwrap_or_default()
}

fn value(arg: Node<'_>) -> Option<Node<'_>> {
    children(arg).into_iter().last()
}

fn named<'a>(source: &Source, parameters: &[Node<'a>], name: &str) -> Option<Node<'a>> {
    parameters
        .iter()
        .copied()
        .find(|parameter| parameter.child_by_field_name("name").is_some_and(|node| source.text(node) == name))
        .and_then(value)
}

fn positional(node: Node<'_>, index: usize) -> Option<Node<'_>> {
    args(node).get(index).copied().and_then(value)
}

fn literal(input: &str) -> Option<String> {
    if let Some(input) = input.strip_prefix('\'').and_then(|text| text.strip_suffix('\'')) {
        let mut out = String::new();
        let mut chars = input.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\\' && chars.peek().is_some_and(|next| matches!(next, '\\' | '\'')) {
                out.push(chars.next().expect("escaped character"));
            } else {
                out.push(ch);
            }
        }
        return Some(out);
    }
    if input.starts_with('"') && !input.contains('$') {
        return serde_json::from_str(input).ok();
    }
    None
}

fn upper_first(input: &str) -> String {
    let mut chars = input.chars();
    chars.next().map(|first| first.to_uppercase().collect::<String>() + chars.as_str()).unwrap_or_default()
}

fn identifier(input: &str) -> bool {
    !input.starts_with("__")
        && input.as_bytes().first().is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
        && input.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

fn model_name(expr: &str, constants: &BTreeMap<String, String>) -> Option<String> {
    let name = expr.rsplit("::").next()?;
    constants.get(name).map(|name| upper_first(name)).or_else(|| literal(expr).map(|name| upper_first(&name)))
}

fn model_type(expr: &str, constants: &BTreeMap<String, String>) -> Option<String> {
    let primitive = match expr.rsplit("::").next()? {
        "TYPE_STRING" | "TYPE_PAYLOAD" | "TYPE_DATETIME" | "TYPE_ENUM" | "TYPE_ID" => "String",
        "TYPE_INTEGER" => "Int",
        "TYPE_BOOLEAN" => "Boolean",
        "TYPE_DOUBLE" | "TYPE_FLOAT" => "Float",
        "TYPE_JSON" | "TYPE_ARRAY" | "TYPE_NONE" | "TYPE_ANY" => "Json",
        _ => return model_name(expr, constants),
    };
    Some(primitive.to_owned())
}

fn item_pairs<'a>(source: &Source, node: Node<'a>) -> BTreeMap<String, Node<'a>> {
    children(node)
        .into_iter()
        .filter_map(|entry| {
            let [key, value] = children(entry).as_slice().try_into().ok()?;
            Some((literal(source.text(key))?, value))
        })
        .collect()
}

struct ParsedClass {
    parent: Option<String>,
    type_name: Option<String>,
    own_fields: Vec<(String, Field)>,
    base_list: Option<BaseList>,
}

struct BaseList {
    type_name: String,
    key: String,
    model: String,
    paging: bool,
}

fn parsed_classes(
    root: &Path,
    parser: &mut Parser,
    constants: &BTreeMap<String, String>,
) -> io::Result<BTreeMap<String, ParsedClass>> {
    let mut classes = BTreeMap::new();
    for path in php_files(&root.join("src/Appwrite/Utopia/Response/Model"))? {
        let source = Source::load(parser, &path)?;
        let Some(class) = source.class() else { continue };
        let Some(name_node) = class.child_by_field_name("name") else { continue };
        let name = source.text(name_node).to_owned();
        let parent = source.parent_class().and_then(|parent| {
            let parent = parent.trim_start_matches('\\');
            let leaf = parent.rsplit('\\').next().unwrap_or(parent);
            (!leaf.is_empty() && leaf != "Model" && leaf != "ResponseModel").then(|| leaf.to_owned())
        });
        let type_name = source.simple_return("getType").and_then(|node| model_name(source.text(node), constants));
        let base_list = parent.as_deref().and_then(|parent| {
            if parent != "BaseList" {
                return None;
            }
            let constructor = source.method("__construct")?;
            let body = constructor.child_by_field_name("body")?;
            let mut call = None;
            visit(body, &mut |node| {
                if call.is_some() || node.kind() != "scoped_call_expression" {
                    return;
                }
                if node.child_by_field_name("scope").is_some_and(|scope| source.text(scope) == "parent")
                    && node.child_by_field_name("name").is_some_and(|name| source.text(name) == "__construct")
                {
                    call = Some(node);
                }
            });
            let call = call?;
            let type_name = positional(call, 1).and_then(|node| model_name(source.text(node), constants))?;
            let key = positional(call, 2).and_then(|node| literal(source.text(node)))?;
            let model = positional(call, 3).and_then(|node| model_name(source.text(node), constants))?;
            let paging = positional(call, 4).is_none_or(|node| source.text(node) != "false");
            Some(BaseList { type_name, key, model, paging })
        });
        let mut own_fields = Vec::new();
        if let Some(constructor) = source.method("__construct")
            && let Some(body) = constructor.child_by_field_name("body")
        {
            // Rules declared inside `foreach ($map as $key => $example)` loops
            // (UsageDataPoint's dimension fields) use the loop variable as the
            // rule key, so expand each map entry with its own interpolated text.
            visit(body, &mut |node| {
                if node.kind() != "foreach_statement" {
                    return;
                }
                let items = children(node);
                let Some(iterable) = items.iter().find(|child| child.kind() == "array_creation_expression") else {
                    return;
                };
                let Some(pair) = items.iter().find(|child| child.kind() == "pair") else { return };
                let Some(key_variable) = children(*pair).first().copied() else { return };
                let Some(loop_body) = items.iter().rev().find(|child| child.kind() == "compound_statement") else {
                    return;
                };
                let mut definition = None;
                visit(*loop_body, &mut |node| {
                    if node.kind() == "member_call_expression"
                        && node.child_by_field_name("name").is_some_and(|name| source.text(name) == "addRule")
                        && positional(node, 0).is_some_and(|key| source.text(key) == source.text(key_variable))
                    {
                        definition = positional(node, 1);
                    }
                });
                let Some(definition) = definition else { return };
                for element in children(*iterable) {
                    let Some(key) = children(element).first().copied() else { continue };
                    let Some(key) = literal(source.text(key)) else { continue };
                    if !identifier(&key.replace('$', "_")) {
                        continue;
                    }
                    let rule = item_pairs(&source, definition);
                    let Some(ty) = rule.get("type").copied() else { continue };
                    let types = source.rule_types(ty, constants);
                    if types.is_empty() {
                        continue;
                    }
                    let description = rule
                        .get("description")
                        .map(|node| {
                            source
                                .text(*node)
                                .replace(&format!("{{{}}}", source.text(key_variable)), &key)
                                .replace(source.text(key_variable), &key)
                        })
                        .and_then(|text| literal(&text))
                        .unwrap_or_default();
                    own_fields.push((
                        key,
                        Field {
                            types,
                            array: rule.get("array").is_some_and(|node| source.text(*node) == "true"),
                            description,
                        },
                    ));
                }
            });
            visit(body, &mut |node| {
                if node.kind() != "member_call_expression"
                    || node.child_by_field_name("name").is_none_or(|name| source.text(name) != "addRule")
                {
                    return;
                }
                let Some(key) = positional(node, 0).and_then(|node| literal(source.text(node))) else { return };
                let Some(definition) = positional(node, 1) else { return };
                if !identifier(&key.replace('$', "_")) {
                    return;
                }
                let rule = item_pairs(&source, definition);
                let Some(ty) = rule.get("type").copied() else { return };
                let types = source.rule_types(ty, constants);
                if types.is_empty() {
                    return;
                }
                own_fields.push((
                    key,
                    Field {
                        types,
                        array: rule.get("array").is_some_and(|node| source.text(*node) == "true"),
                        description: rule
                            .get("description")
                            .and_then(|node| literal(source.text(*node)))
                            .unwrap_or_default(),
                    },
                ));
            });
        }
        classes.insert(name, ParsedClass { parent, type_name, own_fields, base_list });
    }
    Ok(classes)
}

fn models(root: &Path, parser: &mut Parser) -> io::Result<(BTreeMap<String, String>, BTreeMap<String, Model>)> {
    let file = Source::load(parser, &root.join("src/Appwrite/Utopia/Response.php"))?;
    let mut constants = BTreeMap::new();
    visit(file.tree.root_node(), &mut |node| {
        if node.kind() == "const_element"
            && let [name, value] = children(node).as_slice()
            && file.text(*name).starts_with("MODEL_")
            && let Some(value) = literal(file.text(*value))
        {
            constants.insert(file.text(*name).to_owned(), value);
        }
    });

    let classes = parsed_classes(root, parser, &constants)?;
    let mut result = BTreeMap::new();
    for (name, class) in &classes {
        let merged = merge_class(name, &classes, &mut BTreeSet::new());
        let Some(type_name) =
            merged.type_name.clone().or_else(|| class.base_list.as_ref().map(|base| base.type_name.clone()))
        else {
            continue;
        };
        if !identifier(&type_name) {
            continue;
        }
        let mut fields = merged.fields;
        if let Some(base) = &class.base_list {
            if base.paging && !fields.contains_key("total") {
                fields.insert(
                    "total".to_owned(),
                    Field { types: vec!["Int".to_owned()], array: false, description: total_description(&base.key) },
                );
            }
            if !fields.contains_key(&base.key) {
                fields.insert(
                    base.key.clone(),
                    Field {
                        types: vec![base.model.clone()],
                        array: true,
                        description: format!("List of {}.", base.key),
                    },
                );
            }
        }
        result.insert(upper_first(&type_name), Model { any: merged.any, fields });
    }
    register_lists(root, parser, &constants, &mut result)?;
    Ok((constants, result))
}

fn total_description(key: &str) -> String {
    format!("Total number of {key} that matched your query.")
}

struct Merged {
    type_name: Option<String>,
    any: bool,
    fields: BTreeMap<String, Field>,
}

fn merge_class(name: &str, classes: &BTreeMap<String, ParsedClass>, visiting: &mut BTreeSet<String>) -> Merged {
    if name == "BaseList" {
        return Merged { type_name: None, any: false, fields: BTreeMap::new() };
    }
    let Some(class) = classes.get(name) else {
        return Merged { type_name: None, any: false, fields: BTreeMap::new() };
    };
    if !visiting.insert(name.to_owned()) {
        return Merged { type_name: class.type_name.clone(), any: false, fields: BTreeMap::new() };
    }
    let mut merged =
        class.parent.as_ref().map_or(Merged { type_name: None, any: false, fields: BTreeMap::new() }, |parent| {
            merge_class(parent, classes, visiting)
        });
    visiting.remove(name);
    merged.any |= name == "Any";
    merged.type_name = class.type_name.clone().or(merged.type_name);
    for (key, field) in &class.own_fields {
        merged.fields.insert(
            key.clone(),
            Field { types: field.types.clone(), array: field.array, description: field.description.clone() },
        );
    }
    merged
}

fn register_lists(
    root: &Path,
    parser: &mut Parser,
    constants: &BTreeMap<String, String>,
    models: &mut BTreeMap<String, Model>,
) -> io::Result<()> {
    let source = Source::load(parser, &root.join("app/init/models.php"))?;
    visit(source.tree.root_node(), &mut |node| {
        if node.kind() != "object_creation_expression"
            || children(node).first().is_none_or(|name| source.text(*name) != "BaseList")
        {
            return;
        }
        let name = positional(node, 1).and_then(|ty| model_name(source.text(ty), constants));
        let key = positional(node, 2).and_then(|key| literal(source.text(key)));
        let model = positional(node, 3).and_then(|ty| model_name(source.text(ty), constants));
        let (Some(name), Some(key), Some(model)) = (name, key, model) else { return };
        if !identifier(&name) || !identifier(&key) {
            return;
        }
        let paging = positional(node, 4).is_none_or(|value| source.text(value) != "false");
        let mut fields = BTreeMap::new();
        if paging {
            fields.insert(
                "total".to_owned(),
                Field { types: vec!["Int".to_owned()], array: false, description: total_description(&key) },
            );
        }
        fields.insert(key.clone(), Field { types: vec![model], array: true, description: format!("List of {key}.") });
        models.insert(name, Model { any: false, fields });
    });
    Ok(())
}

fn namespace(source: &Source, node: Node<'_>, path: &str) -> Option<String> {
    source.resolve(node).or_else(|| {
        let accessor = node.child_by_field_name("name")?;
        if source.text(accessor) != "getSDKNamespace" {
            return None;
        }
        let api = match path.split('/').nth(2)? {
            "databases" => "databases",
            "tablesdb" => "tablesDB",
            "documentsdb" => "documentsDB",
            "vectorsdb" => "vectorsDB",
            _ => return None,
        };
        Some(api.to_owned())
    })
}

fn validator(source: &Source, node: Node<'_>, required: bool) -> String {
    if matches!(node.kind(), "member_call_expression" | "scoped_call_expression")
        && node.child_by_field_name("name").is_some_and(|name| source.text(name) == "getPromptValidator")
    {
        return if required { "[String]!".to_owned() } else { "[String]".to_owned() };
    }
    let definition = if let Some(body) = node.child_by_field_name("body") { body } else { node };
    let new_class = children(definition)
        .first()
        .is_some_and(|node| matches!(node.kind(), "name" | "qualified_name" | "relative_name"));
    let raw = if definition.kind() == "object_creation_expression" && new_class {
        source.text(children(definition)[0])
    } else {
        ""
    };
    let leaf = raw.rsplit('\\').next().unwrap_or_default();
    let required = required && leaf != "Nullable";
    let kind = match leaf {
        "Nullable" => positional(definition, 0).map_or("String".to_owned(), |node| validator(source, node, false)),
        "Boolean" => "Boolean".to_owned(),
        "Integer" | "Numeric" => "Int".to_owned(),
        "Range" if source.text(definition).contains("TYPE_FLOAT") => "Float".to_owned(),
        "Range" => "Int".to_owned(),
        "FloatValidator" => "Float".to_owned(),
        "JSON" | "JSONValidator" | "JSONObject" | "ObjectValidator" | "FCM" | "FCMValidator" => "Json".to_owned(),
        "JSONArray" | "ArrayValidator" => "[Json]".to_owned(),
        "Permissions" | "Roles" | "Authorization" | "Conditions" => "[String]".to_owned(),
        "Assoc" => "Assoc".to_owned(),
        "File" => "InputFile".to_owned(),
        "ArrayList" => {
            let inner = positional(definition, 0).map_or("String".to_owned(), |node| validator(source, node, required));
            format!("[{inner}]")
        }
        _ => "String".to_owned(),
    };
    if required { format!("{kind}!") } else { kind }
}

fn routes(
    root: &Path,
    parser: &mut Parser,
    constants: &BTreeMap<String, String>,
    models: &BTreeMap<String, Model>,
) -> io::Result<(Vec<Route>, Vec<Unresolved>)> {
    let mut paths = php_files(&root.join("src/Appwrite/Platform/Modules"))?;
    paths.extend(php_files(&root.join("app/controllers"))?);
    let mut routes = BTreeMap::new();
    let mut unresolved = Vec::new();
    for path in paths {
        let source = Source::load(parser, &path)?;
        let file = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().to_string();
        if source.is_abstract() {
            continue;
        }
        if source.calls("label").is_empty() {
            // Concrete classes may inherit the whole action constructor from a
            // sibling class while overriding the `static::` hooks it reads.
            if let Some((parent, overrides)) = inherited(parser, &path, &source)? {
                let parent_source = Source::load_with_overrides(parser, &parent, overrides)?;
                extract(&file, &parent_source, constants, models, &mut routes, &mut unresolved);
            }
            continue;
        }
        extract(&file, &source, constants, models, &mut routes, &mut unresolved);
    }
    Ok((routes.into_values().collect(), unresolved))
}

/// Locate the first ancestor action class that declares an SDK label and the
/// `static::` values the descendants override.
fn inherited(parser: &mut Parser, path: &Path, source: &Source) -> io::Result<Option<(PathBuf, Overrides)>> {
    let mut overrides = collect_overrides(source);
    let mut current_path = path.to_owned();
    let mut current = Source::load(parser, &current_path)?;
    loop {
        let Some(parent) = current.parent_class() else { return Ok(None) };
        let Some(absolute) = parent_file(&current_path, &current, &parent) else { return Ok(None) };
        let parent_source = Source::load(parser, &absolute)?;
        if !parent_source.calls("label").is_empty() {
            merge(&mut overrides, collect_overrides(&parent_source));
            return Ok(Some((absolute, overrides)));
        }
        merge(&mut overrides, collect_overrides(&parent_source));
        current_path = absolute;
        current = parent_source;
    }
}

fn parent_file(path: &Path, source: &Source, parent: &str) -> Option<PathBuf> {
    let mut uses = BTreeMap::new();
    visit(source.tree.root_node(), &mut |node| {
        if node.kind() != "namespace_use_declaration" {
            return;
        }
        let text = source.text(node).trim_start_matches("use ").trim_end_matches(';').trim();
        let (name, alias) = match text.split_once(" as ") {
            Some((name, alias)) => (name.trim(), alias.trim()),
            None => (text, text.rsplit('\\').next().unwrap_or(text)),
        };
        uses.insert(alias.to_owned(), name.to_owned());
    });
    let parent = parent.trim_start_matches('\\');
    let leaf = parent.rsplit('\\').next().unwrap_or(parent);
    let sibling = path.with_file_name(format!("{leaf}.php"));
    if sibling.is_file() && sibling != path {
        return Some(sibling);
    }
    let fqn = uses.get(leaf).map(String::as_str).unwrap_or(parent);
    let relative = fqn.strip_prefix("Appwrite\\").unwrap_or(fqn);
    let candidate = Path::new("src/Appwrite").join(relative.replace('\\', "/") + ".php");
    let root = path.ancestors().find(|ancestor| ancestor.join("src/Appwrite").is_dir())?;
    let absolute = root.join(candidate);
    absolute.is_file().then_some(absolute)
}

fn collect_overrides(source: &Source) -> Overrides {
    let mut overrides = Overrides::default();
    for method in [
        "getProvider",
        "getProviderId",
        "getProviderLabel",
        "getProviderName",
        "getProviderSDKMethod",
        "getClientIdParamName",
        "getClientSecretParamName",
    ] {
        if let Some(value) = source.simple_return(method).and_then(|node| source.resolve_expr(node, &BTreeMap::new())) {
            overrides.strings.insert(method.to_owned(), value);
        }
    }
    if let Some(value) = source.simple_return("getResponseModel") {
        overrides.models.insert("getResponseModel".to_owned(), source.text(value).to_owned());
    }
    overrides.prompt = source
        .simple_return("getPromptValues")
        .map(|node| children(node).iter().any(|child| child.kind() == "array_element_initializer"));
    overrides
}

/// Earlier (more specific) overrides win.
fn merge(into: &mut Overrides, from: Overrides) {
    for (key, value) in from.strings {
        into.strings.entry(key).or_insert(value);
    }
    for (key, value) in from.models {
        into.models.entry(key).or_insert(value);
    }
    into.prompt = into.prompt.or(from.prompt);
}

fn extract(
    file: &str,
    source: &Source,
    constants: &BTreeMap<String, String>,
    models: &BTreeMap<String, Model>,
    routes: &mut BTreeMap<(bool, String), Route>,
    unresolved: &mut Vec<Unresolved>,
) {
    let vars = source.constructor_vars();
    let labels = source.calls("label");
    let sdk: Vec<_> = labels
        .into_iter()
        .filter(|node| {
            positional(*node, 0).and_then(|argument| literal(source.text(argument))).as_deref() == Some("sdk")
        })
        .collect();
    if sdk.is_empty() {
        return;
    }
    let mut response_path = source
        .calls("setHttpPath")
        .last()
        .and_then(|node| positional(*node, 0))
        .and_then(|node| source.resolve_expr(node, &vars));
    let mut method = source
        .calls("setHttpMethod")
        .last()
        .and_then(|node| positional(*node, 0))
        .and_then(|node| source.text(node).split_once("HTTP_REQUEST_METHOD_").map(|(_, method)| method.to_owned()));
    let legacy = if response_path.is_none() || method.is_none() {
        sdk.first().and_then(|label| source.legacy_route(*label))
    } else {
        None
    };
    if let Some((path, verb)) = legacy {
        response_path = Some(path);
        method = Some(verb);
    }
    let mut params = BTreeMap::new();
    for call in source.calls("param") {
        let Some(name_node) = positional(call, 0) else { continue };
        let Some(name) = source.resolve_expr(name_node, &vars) else { continue };
        let Some(validator) = positional(call, 2) else { continue };
        if !identifier(&name) {
            continue;
        }
        let optional = named(source, &args(call), "optional")
            .or_else(|| {
                // The fifth positional argument is `optional`; a named
                // argument there (`skipValidation`, `example`, `enum`, ...)
                // is not.
                let argument = args(call).get(4).copied()?;
                if argument.child_by_field_name("name").is_some() {
                    return None;
                }
                value(argument)
            })
            .is_some_and(|value| source.text(value) == "true");
        let aliases = named(source, &args(call), "aliases")
            .map(|node| {
                children(node)
                    .into_iter()
                    .filter_map(|element| children(element).last().and_then(|value| literal(source.text(*value))))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let description = positional(call, 3).and_then(|value| source.resolve_expr(value, &vars)).unwrap_or_default();
        params.insert(name, (validator, optional, description, aliases));
    }
    let desc = source
        .calls("desc")
        .last()
        .and_then(|node| positional(*node, 0))
        .and_then(|node| source.resolve_expr(node, &vars))
        .unwrap_or_default();
    for label in sdk {
        let line = label.end_position().row + 1;
        let mut report = |reason| unresolved.push(Unresolved { source: file.to_owned(), line, reason });
        let (Some(path), Some(method)) = (&response_path, &method) else {
            report("route or HTTP method requires runtime interpretation");
            continue;
        };
        if ["/v1/mock", "/v1/graphql", "/v1/account/sessions/oauth2"].iter().any(|prefix| path.starts_with(prefix))
            || !path.starts_with("/v1/")
        {
            continue;
        }
        if !matches!(method.as_str(), "GET" | "POST" | "DELETE" | "PATCH" | "PUT") {
            report("unsupported HTTP method");
            continue;
        }
        let Some(metadata) = positional(label, 1) else { continue };
        let mut methods = Vec::new();
        visit(metadata, &mut |node| {
            if node.kind() == "object_creation_expression"
                && children(node).first().is_some_and(|class| source.text(*class).rsplit('\\').next() == Some("Method"))
            {
                methods.push(node);
            }
        });
        if methods.is_empty() {
            report("SDK method metadata requires runtime interpretation");
        }
        for declaration in methods {
            let keys = args(declaration);
            let namespace = named(source, &keys, "namespace").and_then(|node| namespace(source, node, path));
            let name = named(source, &keys, "name").and_then(|node| source.resolve_expr(node, &vars));
            let Some(name) = namespace.zip(name).map(|(namespace, name)| namespace + &upper_first(&name)) else {
                report("SDK name or namespace requires runtime interpretation");
                continue;
            };
            if !identifier(&name) {
                report("invalid GraphQL field name");
                continue;
            }
            let mut model = None;
            if let Some(responses) = named(source, &keys, "responses") {
                visit(responses, &mut |node| {
                    if node.kind() == "object_creation_expression"
                        && let Some(node) = named(source, &args(node), "model")
                    {
                        model = source.model_list(node, constants).last().cloned().or_else(|| {
                            children(node)
                                .last()
                                .and_then(|item| children(*item).last().copied())
                                .and_then(|constant| model_name(source.text(constant), constants))
                        });
                    }
                });
            }
            if model.is_none() && path.ends_with("/query") && name.ends_with("CreateQuery") {
                model = path.rsplit('/').nth(1).and_then(|resource| match resource {
                    "rows" => Some("RowList".to_owned()),
                    "documents" => Some("DocumentList".to_owned()),
                    _ => None,
                });
            }
            let Some(model) = model.filter(|name| models.contains_key(name)) else {
                report("response model requires runtime interpretation");
                continue;
            };
            let mut overrides = BTreeMap::new();
            if let Some(parameters) = named(source, &keys, "parameters") {
                visit(parameters, &mut |node| {
                    if node.kind() != "object_creation_expression"
                        || children(node)
                            .first()
                            .is_none_or(|class| source.text(*class).rsplit('\\').next() != Some("Parameter"))
                    {
                        return;
                    }
                    let args = args(node);
                    if let Some(name) = named(source, &args, "name")
                        .or_else(|| positional(node, 0))
                        .and_then(|node| literal(source.text(node)))
                    {
                        overrides.insert(name, args);
                    }
                });
            }
            let mut arguments = BTreeMap::new();
            for (name, (filter, optional, description, _aliases)) in &params {
                if name == "prompt"
                    && source.overrides.prompt.or_else(|| {
                        source
                            .simple_return("getPromptValues")
                            .map(|node| children(node).iter().any(|child| child.kind() == "array_element_initializer"))
                    }) == Some(false)
                {
                    continue;
                }
                let special = overrides.get(name);
                if !overrides.is_empty() && special.is_none() {
                    continue;
                }
                if special.and_then(|args| named(source, args, "hide")).is_some_and(|node| source.text(node) == "true")
                {
                    continue;
                }
                let optional = special
                    .and_then(|args| named(source, args, "optional"))
                    .map_or(*optional, |node| source.text(node) == "true");
                let filter = special.and_then(|args| named(source, args, "validator")).unwrap_or(*filter);
                let description = special
                    .and_then(|args| named(source, args, "description"))
                    .and_then(|node| source.resolve_expr(node, &vars))
                    .unwrap_or_else(|| description.clone());
                let graphql_type = if name == "queries" {
                    if optional { "[String]" } else { "[String]!" }.to_owned()
                } else {
                    validator(source, filter, !optional)
                };
                arguments.insert(name.clone(), Argument { graphql_type, description });
            }
            let mut path_args = BTreeMap::new();
            for segment in path.split('/').filter_map(|segment| segment.strip_prefix(':')) {
                if arguments.contains_key(segment) {
                    continue;
                }
                let Some((name, _)) =
                    params.iter().find(|(_, (_, _, _, aliases))| aliases.iter().any(|alias| alias == segment))
                else {
                    report("URL parameter is absent from the SDK metadata");
                    continue;
                };
                path_args.insert(segment.to_owned(), name.clone());
            }
            if path
                .split('/')
                .filter_map(|segment| segment.strip_prefix(':'))
                .any(|segment| !arguments.contains_key(segment) && !path_args.contains_key(segment))
            {
                report("URL parameter is absent from the SDK metadata");
                continue;
            }
            let route = Route {
                source: file.to_owned(),
                line,
                name: name.clone(),
                method: method.clone(),
                path: path.clone(),
                path_args,
                description: desc.clone(),
                model,
                args: arguments,
            };
            routes.insert((method == "GET", name), route);
        }
    }
}

impl Source {
    /// Legacy `Http::get('/v1/...')` registrations in app/controllers.
    fn legacy_route(&self, label: Node<'_>) -> Option<(String, String)> {
        if !self.calls("setHttpPath").is_empty() {
            return None;
        }
        let cutoff = label.child_by_field_name("name").map_or(label.start_byte(), |name| name.start_byte());
        let mut best = None;
        visit(self.tree.root_node(), &mut |node| {
            if node.kind() != "scoped_call_expression" || node.start_byte() >= cutoff {
                return;
            }
            let text = self.text(node);
            let Some(rest) = text.strip_prefix("Http::") else { return };
            let Some((verb, _)) = rest.split_once('(') else { return };
            let verb = match verb {
                "get" => "GET",
                "post" => "POST",
                "put" => "PUT",
                "patch" => "PATCH",
                "delete" => "DELETE",
                _ => return,
            };
            let Some(path) = positional(node, 0).and_then(|node| literal(self.text(node))) else { return };
            if path.starts_with("/v1/") {
                best = Some((path, verb.to_owned()));
            }
        });
        best
    }
}

fn php_files(path: &Path) -> io::Result<Vec<PathBuf>> {
    let mut pending = vec![path.to_owned()];
    let mut files = BTreeSet::new();
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let ty = entry.file_type()?;
            let path = entry.path();
            if ty.is_dir() {
                pending.push(path);
            } else if ty.is_file() && path.extension().is_some_and(|ext| ext == "php") {
                files.insert(path);
            }
        }
    }
    Ok(files.into_iter().collect())
}

pub fn generate(root: &Path, output: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let mut parser = Parser::new();
    parser.set_language(&tree_sitter_php::LANGUAGE_PHP.into())?;
    for input in [
        "src/Appwrite/Utopia/Response.php",
        "src/Appwrite/Utopia/Response/Model",
        "src/Appwrite/Platform/Modules",
        "app/controllers",
        "app/init/models.php",
    ] {
        println!("cargo:rerun-if-changed={}", root.join(input).display());
    }
    let (constants, models) = models(root, &mut parser)?;
    let (routes, unresolved) = routes(root, &mut parser, &constants, &models)?;
    if routes.is_empty() || models.is_empty() {
        return Err("GraphQL metadata has no routes or models".into());
    }
    let metadata = Metadata { routes, models, unresolved };
    serde_json::to_writer(io::BufWriter::new(fs::File::create(output)?), &metadata)?;
    Ok(())
}
