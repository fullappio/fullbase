use std::sync::LazyLock;

use serde_json::{Map, Value};

static MODELS: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("compute_models.json")).expect("valid Appwrite compute response models")
});

pub fn defaults(model: &str) -> &'static Map<String, Value> {
    MODELS[model].as_object().expect("registered compute response model")
}

#[cfg(not(target_arch = "wasm32"))]
pub fn document(model: &str, input: &Map<String, Value>) -> Map<String, Value> {
    defaults(model)
        .iter()
        .map(|(field, default)| {
            let value = match input.get(field) {
                Some(Value::Array(vars)) if field == "vars" => {
                    let vars = vars.iter().filter_map(Value::as_object).map(variable).collect();
                    Value::Array(vars)
                }
                Some(Value::Array(items)) if default.is_array() => {
                    Value::Array(items.iter().filter(|value| value.is_string()).cloned().collect())
                }
                Some(value) if matches_type(field, default, value) => value.clone(),
                _ => default.clone(),
            };
            (field.clone(), value)
        })
        .collect()
}

#[cfg(not(target_arch = "wasm32"))]
fn variable(input: &Map<String, Value>) -> Value {
    let mut safe = document("variable", input);
    if !matches!(input.get("secret"), None | Some(Value::Null | Value::Bool(false))) {
        safe.insert("secret".to_owned(), Value::Bool(true));
        safe.insert("value".to_owned(), Value::Null);
    }
    Value::Object(safe)
}

#[cfg(not(target_arch = "wasm32"))]
fn matches_type(field: &str, default: &Value, value: &Value) -> bool {
    match default {
        Value::Null if field == "interval" => value.as_i64().is_some() || value.is_null(),
        Value::Null => value.is_string() || value.is_null(),
        Value::Number(_) => value.as_i64().is_some() || value.as_u64().is_some(),
        Value::String(_) => value.is_string(),
        Value::Bool(_) => value.is_boolean(),
        _ => false,
    }
}
