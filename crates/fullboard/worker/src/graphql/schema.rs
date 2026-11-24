use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, LazyLock},
};

use async_graphql::{
    Value as GraphValue,
    dynamic::{Field, FieldFuture, FieldValue, InputValue, Object, Scalar, Schema, TypeRef, Union},
};
use serde::Deserialize;
use serde_json::{Map, Value};
use worker::{Env, Result, send::SendFuture};

use super::{ResolverContext, internal};

const SCALARS: &[&str] = &["String", "Int", "Float", "Boolean", "ID", "Json", "Assoc", "InputFile"];

static METADATA: LazyLock<std::result::Result<Metadata, serde_json::Error>> =
    LazyLock::new(|| serde_json::from_str(include_str!(concat!(env!("OUT_DIR"), "/graphql-metadata.json"))));

thread_local! {
    static COMPILED: RefCell<Option<(Config, Schema)>> = const { RefCell::new(None) };
}

#[derive(Deserialize)]
struct Metadata {
    routes: Vec<Route>,
    models: BTreeMap<String, Model>,
}

#[derive(Deserialize)]
pub(super) struct Route {
    name: String,
    pub(super) method: String,
    pub(super) path: String,
    #[serde(default)]
    pub(super) path_args: BTreeMap<String, String>,
    description: String,
    pub(super) model: String,
    pub(super) args: BTreeMap<String, Argument>,
}

impl Route {
    /// The argument that fills a `:segment`, following the reference's param aliases.
    pub(super) fn argument<'a>(&'a self, segment: &'a str) -> &'a str {
        self.path_args.get(segment).map(String::as_str).unwrap_or(segment)
    }
}

#[derive(Deserialize)]
pub(super) struct Argument {
    pub(super) graphql_type: String,
    description: String,
}

#[derive(Deserialize)]
struct Model {
    any: bool,
    fields: BTreeMap<String, Property>,
}

#[derive(Deserialize)]
struct Property {
    types: Vec<String>,
    array: bool,
    description: String,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) struct Config {
    pub(super) max_batch: usize,
    pub(super) max_complexity: Option<usize>,
    pub(super) max_depth: Option<usize>,
    introspection: bool,
}

static LIST_FIELDS: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    METADATA
        .as_ref()
        .into_iter()
        .flat_map(|metadata| metadata.routes.iter())
        .filter(|route| route.args.contains_key("queries"))
        .map(|route| route.name.as_str())
        .collect()
});

pub(super) fn list_field(name: &str) -> bool {
    LIST_FIELDS.contains(name)
}

impl Config {
    pub(super) fn new(env: &Env) -> Self {
        let number = |key, default, cap| {
            env.var(key)
                .ok()
                .and_then(|value| value.to_string().parse::<usize>().ok())
                .filter(|value| *value > 0)
                .unwrap_or(default)
                .min(cap)
        };
        let enabled = |key| env.var(key).ok().is_none_or(|value| value.to_string() != "disabled");
        let guard = enabled("_APP_OPTIONS_ABUSE");
        Self {
            max_batch: number("_APP_GRAPHQL_MAX_BATCH_SIZE", 10, 100),
            max_complexity: guard.then(|| number("_APP_GRAPHQL_MAX_COMPLEXITY", 250, 100_000)),
            max_depth: guard.then(|| number("_APP_GRAPHQL_MAX_DEPTH", 3, 32)),
            introspection: enabled("_APP_GRAPHQL_INTROSPECTION"),
        }
    }
}

pub(super) fn compiled(config: &Config) -> Result<Schema> {
    COMPILED.with(|cell| {
        if let Some((old, schema)) = &*cell.borrow()
            && old == config
        {
            return Ok(schema.clone());
        }
        let metadata = METADATA.as_ref().map_err(|error| worker::Error::RustError(error.to_string()))?;
        let schema = build(metadata, config).map_err(|error| worker::Error::RustError(error.to_string()))?;
        cell.replace(Some((*config, schema.clone())));
        Ok(schema)
    })
}

fn build(
    metadata: &'static Metadata,
    config: &Config,
) -> std::result::Result<Schema, async_graphql::dynamic::SchemaError> {
    let mut query = Object::new("Query");
    let mut mutation = Object::new("Mutation");
    let mut discovered = BTreeSet::new();
    let mut needed = Vec::new();
    for route in &metadata.routes {
        needed.push(route.model.as_str());
        let mut field = Field::new(route.name.as_str(), TypeRef::named(&route.model), move |context| {
            FieldFuture::new(SendFuture::new(async move {
                let input = context.data::<Arc<ResolverContext>>()?;
                let mut values = Map::new();
                for (name, value) in context.args.iter() {
                    let mut value = value.as_value().clone().into_json().map_err(|_| internal())?;
                    if let Some(argument) = route.args.get(name.as_str()) {
                        let declared = argument.graphql_type.trim_end_matches('!');
                        // GraphQL list input coercion: a single value for a list
                        // argument is a list of one, as webonyx does before a
                        // resolver receives its arguments.
                        if declared.starts_with('[') && declared.ends_with(']') && !value.is_null() && !value.is_array()
                        {
                            value = Value::Array(vec![value]);
                        }
                        if declared == "Assoc"
                            && let Some(encoded) = value.as_str()
                        {
                            value = serde_json::from_str(encoded)
                                .map_err(|_| async_graphql::Error::new("Invalid associative JSON argument."))?;
                        }
                    }
                    values.insert(name.to_string(), value);
                }
                let value = match input.execute(route, values).await {
                    Ok(value) => Some(FieldValue::owned_any(value)),
                    Err(error) => {
                        // Report the resolver failure against the field so the
                        // response keeps the partial data graph and the error
                        // path, like graphql-php.
                        let error = context.set_error_path(error.into_server_error(context.item.pos));
                        context.add_error(error);
                        None
                    }
                };
                Ok(value)
            }))
        });
        field = field.description(&route.description);
        for (name, arg) in &route.args {
            field = field.argument(
                InputValue::new(name, parse_type(&argument_type(&route.name, name, &arg.graphql_type)))
                    .description(&arg.description),
            );
        }
        if route.method == "GET" {
            query = query.field(field);
        } else {
            mutation = mutation.field(field);
        }
    }

    let mut builder = Schema::build("Query", Some("Mutation"), None)
        .register(query)
        .register(mutation)
        .register(Scalar::new("Json").description("The JSON scalar type represents JSON values."))
        .register(Scalar::new("Assoc").description("The Assoc scalar type represents associative array values."))
        .register(Scalar::new("InputFile").description("A file from the GraphQL multipart request."));
    let mut unions = BTreeMap::<String, BTreeSet<&str>>::new();
    while let Some(name) = needed.pop() {
        let Some(model) = metadata.models.get(name) else { continue };
        if !discovered.insert(name) {
            continue;
        }
        let mut object = Object::new(name);
        let mut has_fields = false;
        if model.any {
            object = object.field(
                Field::new("data", TypeRef::named(TypeRef::STRING), |context| {
                    FieldFuture::from_value(
                        context
                            .parent_value
                            .try_downcast_ref::<Value>()
                            .ok()
                            .and_then(Value::as_object)
                            .and_then(|record| {
                                let data: Map<String, Value> = record
                                    .iter()
                                    .filter(|(key, _)| !key.starts_with(['$', '_']))
                                    .map(|(key, value)| (key.clone(), value.clone()))
                                    .collect();
                                serde_json::to_string(&data).ok()
                            })
                            .map(GraphValue::from),
                    )
                })
                .description("Additional data"),
            );
            has_fields = true;
        }
        for (key, property) in &model.fields {
            let types: Vec<_> = property
                .types
                .iter()
                .filter(|name| SCALARS.contains(&name.as_str()) || metadata.models.contains_key(*name))
                .collect();
            if types.is_empty() {
                continue;
            }
            let name = key.replace('$', "_");
            let ty = if types.len() == 1 {
                types[0].to_owned()
            } else {
                let mut chars = name.chars();
                let union = chars.next().expect("nonempty field").to_ascii_uppercase().to_string() + chars.as_str();
                unions.entry(union.clone()).or_default().extend(types.iter().map(|ty| ty.as_str()));
                union
            };
            needed.extend(types.iter().map(|type_name| type_name.as_str()));
            let reference = if property.array { TypeRef::named_list(&ty) } else { TypeRef::named(&ty) };
            let field = Field::new(name, reference, move |context| {
                let result = context.parent_value.try_downcast_ref::<Value>().and_then(|parent| {
                    let value = parent.get(key).cloned().unwrap_or(Value::Null);
                    if property.array {
                        let Value::Array(items) = value else { return convert(value, &ty, &types) };
                        let values = items
                            .into_iter()
                            .map(|value| convert(value, &ty, &types))
                            .collect::<async_graphql::Result<Vec<_>>>()?;
                        return Ok(
                            FieldValue::list(values.into_iter().map(|value| value.unwrap_or(FieldValue::NULL))).into()
                        );
                    }
                    convert(value, &ty, &types)
                });
                FieldFuture::new(async move { result })
            })
            .description(&property.description);
            object = object.field(field);
            has_fields = true;
        }
        if !has_fields {
            object = object.field(
                Field::new("status", TypeRef::named(TypeRef::STRING), |_| {
                    FieldFuture::from_value(Some(GraphValue::from("OK")))
                })
                .description("Status"),
            );
        }
        builder = builder.register(object);
    }
    for (name, variants) in unions {
        let mut union = Union::new(name);
        for variant in variants {
            union = union.possible_type(variant);
        }
        builder = builder.register(union);
    }
    if !config.introspection {
        builder = builder.disable_introspection();
    }
    builder.finish()
}

fn argument_type<'a>(route: &str, name: &str, declared: &'a str) -> &'a str {
    // The FCM validator (`Utopia\Validator\JSON\FCM`) maps to the JSON scalar
    // in the reference schema builder, while the generated metadata records it
    // as a string. FCM service accounts are objects, not JSON text.
    if route.starts_with("messaging") && name == "serviceAccountJSON" { "Json" } else { declared }
}

fn parse_type(input: &str) -> TypeRef {
    if let Some(inner) = input.strip_suffix('!') {
        return TypeRef::NonNull(Box::new(parse_type(inner)));
    }
    if let Some(inner) = input.strip_prefix('[').and_then(|inner| inner.strip_suffix(']')) {
        return TypeRef::List(Box::new(parse_type(inner)));
    }
    TypeRef::named(input)
}

fn convert(value: Value, ty: &str, types: &[&String]) -> async_graphql::Result<Option<FieldValue<'static>>> {
    if value.is_null() {
        return Ok(None);
    }
    let field = if types.len() > 1 {
        let variant = union_type(ty, &value)
            .filter(|name| types.iter().any(|ty| ty.as_str() == name))
            .ok_or_else(|| async_graphql::Error::new("Unknown union type."))?;
        FieldValue::owned_any(value).with_type(variant)
    } else if SCALARS.contains(&ty) {
        let value = coerce(ty, value);
        FieldValue::value(GraphValue::from_json(value).map_err(|_| internal())?)
    } else {
        FieldValue::owned_any(value)
    };
    Ok(Some(field))
}

/// graphql-php scalar output coercion: scalars accept the JSON shape a REST
/// handler returns and serialize it as the declared model type.
fn coerce(ty: &str, value: Value) -> Value {
    match ty {
        "String" => match value {
            Value::Number(_) | Value::Bool(_) => Value::String(value.to_string()),
            value => value,
        },
        "ID" => match value {
            Value::Number(_) => Value::String(value.to_string()),
            value => value,
        },
        "Int" => match value {
            Value::Bool(flag) => Value::from(u8::from(flag)),
            value => value,
        },
        "Float" => match value {
            Value::Bool(flag) => Value::from(u8::from(flag)),
            value => value,
        },
        "Boolean" => match value {
            Value::Number(number) => Value::Bool(number.as_f64().is_some_and(|number| number != 0.0)),
            value => value,
        },
        "Assoc" => {
            if value.is_string() {
                value
            } else {
                Value::String(value.to_string())
            }
        }
        _ => value,
    }
}

fn union_type(ty: &str, value: &Value) -> Option<String> {
    let source_type = value.get("type")?.as_str()?;
    if ty == "HashOptions" {
        return Some(
            match source_type {
                "argon2" => "AlgoArgon2",
                "bcrypt" => "AlgoBcrypt",
                "md5" => "AlgoMd5",
                "phpass" => "AlgoPhpass",
                "scrypt" => "AlgoScrypt",
                "scryptMod" => "AlgoScryptModified",
                "sha" => "AlgoSha",
                _ => return None,
            }
            .to_owned(),
        );
    }
    let prefix = match ty {
        "Attributes" => "Attribute",
        "Columns" => "Column",
        _ => return None,
    };
    let subtype = match source_type {
        "string" => match value.get("format").and_then(Value::as_str) {
            Some("email") => "Email",
            Some("url") => "Url",
            Some("ip") => "Ip",
            _ => "String",
        },
        "enum" => "String",
        "integer" => "Integer",
        "double" => "Float",
        "boolean" => "Boolean",
        "datetime" => "Datetime",
        "relationship" => "Relationship",
        "point" => "Point",
        "linestring" => "Line",
        "polygon" => "Polygon",
        _ => return None,
    };
    Some(format!("{prefix}{subtype}"))
}
