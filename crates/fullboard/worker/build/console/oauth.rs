use std::{collections::BTreeMap, fs, path::Path};

use serde_json::{Value, json};
use tree_sitter::{Node, Parser, Tree};

use super::{BuildResult, boolean, children, elements, literal, properties, required, write};

pub(super) fn generate(parser: &mut Parser, root: &Path, output: &Path) -> BuildResult<()> {
    let actions = root.join("src/Appwrite/Platform/Modules/Project/Http/Project/OAuth2");
    let config = Php::read(parser, &root.join("app/config/oAuthProviders.php"))?;
    let base = Php::read(parser, &actions.join("Base.php"))?;
    let registry = base.method("getProviderActions").ok_or("OAuth2 provider registry is missing")?;
    let provider_classes = properties(registry, &base.source)?;
    let array = children(config.tree.root_node())
        .find(|node| node.kind() == "return_statement")
        .and_then(|node| node.named_child(0))
        .ok_or("OAuth2 provider configuration is missing")?;
    let mut result = Vec::new();
    let mut project_providers = Vec::new();
    let mut known_ids = Vec::new();
    let mut native_mock_ids = Vec::new();
    let mut native_profiles = BTreeMap::new();
    for provider in elements(array)? {
        let id = literal(required(provider, 0)?, &config.source)?;
        known_ids.push(id.clone());
        let settings = properties(required(provider, 1)?, &config.source)?;
        let mock = boolean(&settings, "mock", &config.source)? == Some(true);
        if let Some(profile) = settings.get("idToken") {
            let profile = properties(*profile, &config.source)?;
            let issuers = elements(*profile.get("issuers").ok_or("missing ID token issuers")?)?
                .map(|entry| literal(required(entry, 0)?, &config.source))
                .collect::<BuildResult<Vec<_>>>()?;
            native_profiles.insert(
                id.clone(),
                json!({
                    "issuers": issuers,
                    "jwks_url": literal(*profile.get("jwksUrl").ok_or("missing ID token JWKS URL")?, &config.source)?,
                    "nonce_required": boolean(&profile, "nonceRequired", &config.source)?.unwrap_or_default(),
                    "mock": mock,
                }),
            );
        }
        if mock && settings.contains_key("idToken") {
            native_mock_ids.push(id.clone());
        }
        let Some(action) = provider_classes.get(&id) else { continue };
        if boolean(&settings, "enabled", &config.source)? != Some(true) || mock {
            continue;
        }
        let class = action
            .utf8_text(base.source.as_bytes())?
            .strip_suffix("\\Update::class")
            .ok_or("OAuth2 registry has an unexpected action")?;
        let action = Php::read(parser, &actions.join(class).join("Update.php"))?;
        let parent = match action.parent()? {
            "Base" => None,
            alias => {
                let name = alias.strip_suffix("Update").ok_or("OAuth2 action has an unknown base")?;
                Some(Php::read(parser, &actions.join(name).join("Update.php"))?)
            }
        };
        let methods = std::iter::once(&action).chain(parent.iter()).chain([&base]).collect::<Vec<_>>();
        let prompt_values = method_list(&methods, "getPromptValues")?;
        project_providers.push(json!({
            "id": id,
            "client_id": method_string(&methods, "getClientIdParamName")?,
            "secret": if id == "apple" { "p8File".to_owned() } else {
                method_string(&methods, "getClientSecretParamName")?
            },
            "prompt": if prompt_values.is_empty() { None } else {
                Some(method_list(&methods, "getPromptDefault")?)
            },
            "prompt_limit": prompt_limit(&methods, &base, prompt_values.len())?,
            "prompt_values": prompt_values,
            "native": settings.contains_key("idToken"),
        }));
        let params = provider_parameters(&methods, &base)?;
        result.push(json!({"$id":id,"parameters":params}));
    }
    write(output, "console-oauth2-providers.json", &result)?;
    write(output, "native-oidc-providers.json", &native_profiles)?;
    write(
        output,
        "project-oauth2-providers.json",
        &json!({
            "known_ids":known_ids,
            "providers":project_providers,
            "native_mock_ids":native_mock_ids,
        }),
    )
}

fn prompt_limit(actions: &[&Php], base: &Php, default: usize) -> BuildResult<usize> {
    for action in actions.iter().copied().take_while(|action| !std::ptr::eq(*action, base)) {
        if let Some(node) = action.method("getPromptLimit") {
            return Ok(node.utf8_text(action.source.as_bytes())?.parse()?);
        }
    }
    Ok(default)
}

fn provider_parameters(chain: &[&Php], base: &Php) -> BuildResult<Vec<Value>> {
    let leaf = chain
        .iter()
        .take_while(|action| !std::ptr::eq(**action, base))
        .find_map(|action| action.method("getParameters").map(|expr| (expr, *action)));
    let mut generated = Vec::new();
    let fields = match leaf {
        Some((node, action)) if node.kind() == "array_creation_expression" => Some((node, action)),
        other => {
            for suffix in ["ClientId", "ClientSecret"] {
                let name = method_string(chain, &format!("get{suffix}Name"))?;
                if !name.is_empty() {
                    generated.push(json!({
                        "$id":method_string(chain,&format!("get{suffix}ParamName"))?,
                        "name":name,
                        "example":method_string(chain,&format!("get{suffix}Example"))?,
                        "hint":method_string(chain,&format!("get{suffix}Hint"))?,
                    }));
                }
            }
            let values = method_list(chain, "getPromptValues")?;
            if let Some(first) = values.first() {
                let default = method_list(chain, "getPromptDefault")?;
                let example = if default.is_empty() {
                    serde_json::to_string(&[first])?
                } else {
                    serde_json::to_string(&default)?
                };
                generated.push(json!({"$id":"prompt","name":"Prompt","example":example,"hint":""}));
            }
            other
                .map(|(node, action)| -> BuildResult<_> {
                    let call = required(node, 0)?.utf8_text(action.source.as_bytes())?;
                    if node.kind() != "function_call_expression" || call.trim_start_matches('\\') != "array_merge" {
                        return Err("unsupported OAuth2 parameter extension".into());
                    }
                    let args = required(node, 1)?;
                    let parent = required(required(args, 0)?, 0)?;
                    if parent.utf8_text(action.source.as_bytes())? != "parent::getParameters()" {
                        return Err("OAuth2 parameter extension must include its parent".into());
                    }
                    Ok((required(required(args, 1)?, 0)?, action))
                })
                .transpose()?
        }
    };
    if let Some((array, action)) = fields {
        for element in elements(array)? {
            let entries = properties(required(element, 0)?, &action.source)?;
            let mut output = BTreeMap::new();
            for field in ["$id", "name", "example", "hint"] {
                let node = entries.get(field).ok_or("OAuth2 parameter is missing a public field")?;
                let raw = node.utf8_text(action.source.as_bytes())?;
                let value = match raw.strip_prefix("static::").and_then(|call| call.strip_suffix("()")) {
                    Some(method) => method_string(chain, method)?,
                    None => literal(*node, &action.source)?,
                };
                output.insert(field, value);
            }
            generated.push(serde_json::to_value(output)?);
        }
    }
    Ok(generated)
}

fn method_string(actions: &[&Php], name: &str) -> BuildResult<String> {
    for action in actions {
        if let Some(node) = action.method(name) {
            return literal(node, &action.source);
        }
    }
    Err(format!("OAuth2 provider is missing {name}").into())
}

fn method_list(actions: &[&Php], name: &str) -> BuildResult<Vec<String>> {
    for action in actions {
        if let Some(node) = action.method(name) {
            return elements(node)?.map(|entry| literal(required(entry, 0)?, &action.source)).collect();
        }
    }
    Err(format!("OAuth2 provider is missing {name}").into())
}

struct Php {
    source: String,
    tree: Tree,
}

impl Php {
    fn read(parser: &mut Parser, path: &Path) -> BuildResult<Self> {
        println!("cargo:rerun-if-changed={}", path.display());
        let source = fs::read_to_string(path)?;
        let tree = parser.parse(&source, None).ok_or("unable to parse OAuth2 metadata")?;
        Ok(Self { source, tree })
    }

    fn method(&self, name: &str) -> Option<Node<'_>> {
        let class = children(self.tree.root_node()).find(|candidate| candidate.kind() == "class_declaration")?;
        let method = children(class.child_by_field_name("body")?).find(|candidate| {
            candidate.kind() == "method_declaration"
                && candidate
                    .child_by_field_name("name")
                    .is_some_and(|method| method.utf8_text(self.source.as_bytes()) == Ok(name))
        })?;
        children(method.child_by_field_name("body")?)
            .find(|candidate| candidate.kind() == "return_statement")?
            .named_child(0)
    }

    fn parent(&self) -> BuildResult<&str> {
        let class = children(self.tree.root_node())
            .find(|candidate| candidate.kind() == "class_declaration")
            .ok_or("missing OAuth2 action class")?;
        let extends =
            children(class).find(|candidate| candidate.kind() == "base_clause").ok_or("OAuth2 action has no parent")?;
        let parent = required(extends, 0)?;
        Ok(parent.utf8_text(self.source.as_bytes())?)
    }
}
