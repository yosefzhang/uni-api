use serde::Deserialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

pub(crate) const PATH: &str = "/v1/model-capabilities";
const KEY: &str = "model_capabilities";

pub(crate) fn validate(config: &Value) -> Result<(), &'static str> {
    if let Some(value) = config.get("preferences").and_then(|prefs| prefs.get(KEY)) {
        for (model, record) in value
            .as_object()
            .ok_or("model_capabilities must be an object")?
        {
            if !valid_model(model) || !valid_record(record) {
                return Err("Invalid model_capabilities entry");
            }
        }
    }
    Ok(())
}

fn valid_model(model: &str) -> bool {
    !model.is_empty() && model.trim() == model && !model.chars().any(char::is_control)
}

fn valid_record(record: &Value) -> bool {
    record.as_object().is_some_and(|fields| {
        fields.iter().all(|(field, value)| match field.as_str() {
            "context_window" | "max_output_tokens" => {
                value.is_null() || value.as_u64().is_some_and(|n| n > 0)
            }
            "supports_vision" => value.is_null() || value.is_boolean(),
            _ => false,
        })
    })
}

pub(crate) fn records(config: &Value) -> Option<&Map<String, Value>> {
    config.get("preferences")?.get(KEY)?.as_object()
}

pub(crate) fn resolve<'a>(map: &'a Map<String, Value>, model: &str) -> Option<&'a Value> {
    map.get(model).or_else(|| {
        model
            .rmatch_indices('-')
            .find_map(|(index, _)| map.get(&model[..index]))
    })
}

fn revision(map: &Map<String, Value>) -> String {
    // serde_json uses sorted object keys (including each record's fields).
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(map).expect("JSON capability map"))
    )
}

pub(crate) fn view(config: &Value, writable: bool) -> Value {
    let empty = Map::new();
    let map = records(config).unwrap_or(&empty);
    json!({"revision": revision(map), "data": map, "writable": writable})
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Edit {
    revision: String,
    model: String,
    // The field is required; explicit JSON null means delete.
    capabilities: Value,
}

#[derive(Debug)]
pub(crate) enum EditError {
    Invalid,
    Stale,
}

impl Edit {
    pub(crate) fn apply(self, config: &mut Value) -> Result<Value, EditError> {
        if !valid_model(&self.model)
            || (!self.capabilities.is_null() && !valid_record(&self.capabilities))
        {
            return Err(EditError::Invalid);
        }
        validate(config).map_err(|_| EditError::Invalid)?;
        let empty = Map::new();
        if self.revision != revision(records(config).unwrap_or(&empty)) {
            return Err(EditError::Stale);
        }
        if self.capabilities.is_null() {
            if let Some(map) = config
                .pointer_mut("/preferences/model_capabilities")
                .and_then(Value::as_object_mut)
            {
                map.remove(&self.model);
            }
        } else {
            let root = config.as_object_mut().ok_or(EditError::Invalid)?;
            let preferences = root.entry("preferences").or_insert_with(|| json!({}));
            if preferences.is_null() {
                *preferences = json!({});
            }
            let map = preferences
                .as_object_mut()
                .ok_or(EditError::Invalid)?
                .entry(KEY)
                .or_insert_with(|| json!({}));
            map.as_object_mut()
                .ok_or(EditError::Invalid)?
                .insert(self.model, self.capabilities);
        }
        Ok(view(config, true))
    }
}
