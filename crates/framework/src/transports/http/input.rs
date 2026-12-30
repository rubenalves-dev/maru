//! Extraction and operation-aware schema generation for flat input structs.

use std::collections::{HashMap, HashSet};

use schemars::{JsonSchema, schema_for};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::error::{FrameworkError, FrameworkResult};
use crate::operation::input::{
    InputSource, InputTable, OperationInput, ResolvedInputField, resolve_input,
};
use crate::transports::http::binding::HttpMethod;
use crate::transports::http::request::{FromRequest, RequestParts, RequestSchema};

impl InputTable {
    /// Extract the input struct `T` from the request parts, using this
    /// table to decide where each field comes from.
    pub fn extract<T>(&self, parts: &RequestParts) -> FrameworkResult<T>
    where
        T: OperationInput + DeserializeOwned + JsonSchema + 'static,
    {
        let path_map: HashMap<String, String> = parts.path.clone();
        let query_map = parse_query_map(parts.query.as_deref());
        let body_map = parse_body_map(parts)?;

        check_sources(self, &path_map, &query_map, &body_map)?;

        let schema = input_schema::<T>();
        let mut object = Map::new();
        for field in &self.fields {
            match field.source {
                InputSource::Path => {
                    let Some(value) = path_map.get(&field.wire_name) else {
                        return Err(FrameworkError::bad_request(format!(
                            "missing path parameter '{}' for input field '{}'",
                            field.wire_name, field.name
                        )));
                    };
                    let json = string_to_json(field_schema(&schema, &field.wire_name)?, value)?;
                    object.insert(field.wire_name.clone(), json);
                }
                InputSource::Query => {
                    if let Some((_key, value)) = lookup_with_aliases(&query_map, field) {
                        let json = string_to_json(field_schema(&schema, &field.wire_name)?, value)?;
                        object.insert(field.wire_name.clone(), json);
                    }
                }
                InputSource::Body => {
                    if let Some((_key, value)) = lookup_with_aliases(&body_map, field) {
                        object.insert(field.wire_name.clone(), value.clone());
                    }
                }
            }
        }

        let value = if self.fields.is_empty()
            && schema.get("type").and_then(Value::as_str) == Some("null")
        {
            Value::Null
        } else {
            Value::Object(object)
        };
        let input: T = serde_json::from_value(value)
            .map_err(|error| FrameworkError::bad_request(format!("Invalid JSON body: {error}")))?;

        input.validate_input("")?;
        Ok(input)
    }

    /// Split a full JSON schema for `T` into body, query, and path schemas
    /// according to this resolved field table.
    pub fn split_schema(&self, full_schema: &Value) -> RequestSchema {
        let Some(root_obj) = full_schema.as_object() else {
            return RequestSchema::default();
        };
        let props = root_obj.get("properties").and_then(Value::as_object);
        let required: HashSet<&str> = root_obj
            .get("required")
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();

        let body = build_source_schema(self, InputSource::Body, root_obj, props, &required);
        let query = build_source_schema(self, InputSource::Query, root_obj, props, &required);
        let path = build_source_schema(self, InputSource::Path, root_obj, props, &required);
        let body_media_type = body.as_ref().map(|_| "application/json");

        RequestSchema {
            body,
            query,
            path,
            body_media_type,
        }
    }
}

fn build_source_schema(
    table: &InputTable,
    source: InputSource,
    root_obj: &Map<String, Value>,
    root_props: Option<&Map<String, Value>>,
    root_required: &HashSet<&str>,
) -> Option<Value> {
    let mut props = Map::new();
    let mut required = Vec::new();
    let mut has_fields = false;

    for field in &table.fields {
        if field.source != source {
            continue;
        }
        has_fields = true;
        if let Some(prop_schema) = root_props.and_then(|p| p.get(&field.wire_name)) {
            props.insert(field.wire_name.clone(), prop_schema.clone());
        }
        if root_required.contains(field.wire_name.as_str()) {
            required.push(Value::String(field.wire_name.clone()));
        }
    }

    if !has_fields {
        return None;
    }

    let mut out = Map::new();
    out.insert("type".to_string(), Value::String("object".to_string()));
    out.insert("properties".to_string(), Value::Object(props));
    if !required.is_empty() {
        out.insert("required".to_string(), Value::Array(required));
    }
    for defs_key in ["$defs", "definitions"] {
        if let Some(defs) = root_obj.get(defs_key) {
            out.insert(defs_key.to_string(), defs.clone());
        }
    }
    if source == InputSource::Body
        && let Some(title) = root_obj.get("title")
    {
        out.insert("title".to_string(), title.clone());
    }
    Some(Value::Object(out))
}

fn lookup_with_aliases<'a, V>(
    map: &'a HashMap<String, V>,
    field: &ResolvedInputField,
) -> Option<(&'a str, &'a V)> {
    if let Some((key, value)) = map.get_key_value(&field.wire_name) {
        return Some((key.as_str(), value));
    }
    for alias in &field.aliases {
        if let Some((key, value)) = map.get_key_value(alias) {
            return Some((key.as_str(), value));
        }
    }
    None
}

fn parse_query_map(query: Option<&str>) -> HashMap<String, String> {
    let mut map = HashMap::new();
    if let Some(query) = query
        && let Ok(pairs) = serde_urlencoded::from_str::<Vec<(String, String)>>(query)
    {
        for (key, value) in pairs {
            map.insert(key, value);
        }
    }
    map
}

fn parse_body_map(parts: &RequestParts) -> FrameworkResult<HashMap<String, Value>> {
    let mut map = HashMap::new();
    if parts.body.is_empty() {
        return Ok(map);
    }
    let value: Value = serde_json::from_slice(&parts.body)
        .map_err(|error| FrameworkError::bad_request(format!("Invalid JSON body: {error}")))?;
    if let Value::Object(object) = value {
        for (key, value) in object {
            map.insert(key, value);
        }
    }
    Ok(map)
}

fn check_sources(
    table: &InputTable,
    path_map: &HashMap<String, String>,
    query_map: &HashMap<String, String>,
    body_map: &HashMap<String, Value>,
) -> FrameworkResult<()> {
    let mut provided: HashMap<InputSource, HashSet<String>> = HashMap::new();
    provided.insert(InputSource::Path, path_map.keys().cloned().collect());
    provided.insert(InputSource::Query, query_map.keys().cloned().collect());
    provided.insert(InputSource::Body, body_map.keys().cloned().collect());

    // A provided key that names a field (canonical wire name or alias) must
    // match that field's resolved source.
    for (source, keys) in &provided {
        for key in keys {
            if let Some(field) = table.fields.iter().find(|f| f.matches_wire_name(key))
                && &field.source != source
            {
                return Err(FrameworkError::bad_request(format!(
                    "field '{}' is supplied in {source:?} but is declared as {:?}",
                    key, field.source
                )));
            }
        }
    }

    Ok(())
}

fn input_schema<T: JsonSchema>() -> Value {
    match serde_json::to_value(schema_for!(T)) {
        Ok(schema) => schema,
        Err(_) => Value::Null,
    }
}

fn field_schema<'a>(schema: &'a Value, name: &str) -> Result<&'a Value, FrameworkError> {
    schema
        .get("properties")
        .and_then(|properties| properties.get(name))
        .ok_or_else(|| FrameworkError::internal(format!("input schema has no property '{name}'")))
}

fn string_to_json(schema: &Value, value: &str) -> Result<Value, FrameworkError> {
    let schema_type = match schema.get("type") {
        Some(Value::String(s)) => Some(s.as_str()),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .find(|t| *t != "null"),
        _ => None,
    };
    match schema_type {
        Some("integer") => match value.parse::<u64>() {
            Ok(number) => Ok(Value::Number(serde_json::Number::from(number))),
            Err(_) => Ok(Value::String(value.to_string())),
        },
        Some("number") => match value.parse::<f64>() {
            Ok(number) => match serde_json::Number::from_f64(number) {
                Some(number) => Ok(Value::Number(number)),
                None => Ok(Value::String(value.to_string())),
            },
            Err(_) => Ok(Value::String(value.to_string())),
        },
        Some("boolean") => match value {
            "true" => Ok(Value::Bool(true)),
            "false" => Ok(Value::Bool(false)),
            _ => Ok(Value::String(value.to_string())),
        },
        _ => Ok(Value::String(value.to_string())),
    }
}

// Flat input structs (those implementing `OperationInput`) are extracted
// through their `FromRequest` impl. Registered operations pass their HTTP
// method and route so unannotated fields get the correct source default.
impl<T> FromRequest for T
where
    T: OperationInput + DeserializeOwned + JsonSchema + 'static,
{
    fn from_request(parts: RequestParts) -> FrameworkResult<Self> {
        Self::from_operation_request(parts, HttpMethod::Post, None)
    }

    fn from_operation_request(
        parts: RequestParts,
        method: HttpMethod,
        route_path: Option<&str>,
    ) -> FrameworkResult<Self> {
        let table = resolve_input::<T>(method, route_path).map_err(FrameworkError::bad_request)?;
        table.extract(&parts)
    }

    fn request_schema() -> RequestSchema {
        Self::request_schema_for_operation(HttpMethod::Post, None)
    }

    fn request_schema_for_operation(method: HttpMethod, route_path: Option<&str>) -> RequestSchema {
        let Ok(table) = resolve_input::<T>(method, route_path) else {
            return RequestSchema::default();
        };
        let full = input_schema::<T>();
        table.split_schema(&full)
    }
}
