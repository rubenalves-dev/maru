use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{Value, json};

use crate::{operation::OperationKind, transports::http::response::ResponseSpec};

use super::DocsConfig;

#[derive(Debug, Clone, Serialize)]
pub struct OperationDoc {
    pub id: String,
    pub summary: Option<String>,
    pub description: Option<String>,
    pub tags: Vec<String>,
    pub deprecated: bool,
    pub hidden: bool,
    pub kind: OperationKind,
    pub is_public: bool,
    pub method: Option<String>,
    pub path: Option<String>,
    pub request_body_schema: Option<Value>,
    pub request_body_media_type: Option<String>,
    pub query_schema: Option<Value>,
    pub path_schema: Option<Value>,
    pub responses: Vec<ResponseSpec>,
    pub security: Vec<String>,
    pub input_type: &'static str,
    pub output_type: &'static str,
}

pub(crate) fn schema_properties(
    schema: &Value,
) -> (BTreeMap<String, Value>, std::collections::BTreeSet<String>) {
    let props = schema
        .get("properties")
        .and_then(|v| v.as_object())
        .map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    let required = schema
        .get("required")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    (props, required)
}

fn rewrite_refs(value: &mut Value) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(r)) = map.get_mut("$ref")
                && let Some(name) = r.strip_prefix("#/$defs/")
            {
                *r = format!("#/components/schemas/{name}");
            }
            for v in map.values_mut() {
                rewrite_refs(v);
            }
        }
        Value::Array(arr) => {
            for v in arr {
                rewrite_refs(v);
            }
        }
        _ => {}
    }
}

fn hoist_schema(schema: &Value, components: &mut BTreeMap<String, Value>) -> Value {
    let mut v = schema.clone();
    if let Some(obj) = v.as_object_mut()
        && let Some(defs) = obj.remove("$defs").and_then(|d| d.as_object().cloned())
    {
        for (name, mut def) in defs {
            rewrite_refs(&mut def);
            // hoist nested defs inside def
            if let Some(inner) = def.as_object_mut()
                && let Some(nested) = inner.remove("$defs").and_then(|d| d.as_object().cloned())
            {
                for (n, mut nd) in nested {
                    rewrite_refs(&mut nd);
                    components.entry(n).or_insert(nd);
                }
            }
            components.entry(name).or_insert(def);
        }
    }
    rewrite_refs(&mut v);
    v
}

fn schema_component_ref(schema: &Value, components: &mut BTreeMap<String, Value>) -> Value {
    let v = hoist_schema(schema, components);
    if let Some(name) = v.get("title").and_then(|t| t.as_str()) {
        let name = name.to_string();
        if !components.contains_key(&name) {
            components.insert(name.clone(), v);
        }
        return json!({"$ref": format!("#/components/schemas/{name}")});
    }
    v
}

pub(crate) fn build_openapi(docs: &[OperationDoc], config: &DocsConfig) -> Value {
    let mut paths: BTreeMap<String, BTreeMap<String, Value>> = BTreeMap::new();
    let mut components: BTreeMap<String, Value> = BTreeMap::new();
    let mut security_schemes = serde_json::Map::new();
    let mut global_security: Vec<Value> = Vec::new();

    for security in &config.security_schemes {
        let mut scheme = serde_json::Map::new();
        scheme.insert("type".into(), Value::String("http".into()));
        scheme.insert("scheme".into(), Value::String(security.scheme.clone()));
        if let Some(format) = &security.bearer_format {
            scheme.insert("bearerFormat".into(), Value::String(format.clone()));
        }
        if let Some(description) = &security.description {
            scheme.insert("description".into(), Value::String(description.clone()));
        }
        security_schemes.insert(security.name.clone(), Value::Object(scheme));
    }
    if let Some(default_name) = &config.default_security {
        let mut req = serde_json::Map::new();
        req.insert(default_name.clone(), Value::Array(Vec::new()));
        global_security.push(Value::Object(req));
    }

    components.insert(
        "FrameworkError".into(),
        json!({
            "type": "object",
            "properties": {
                "code": {"type": "string"},
                "message": {"type": "string"},
                "request_id": {"type": "string", "format": "uuid"},
                "errors": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "field": {"type": "string"},
                            "message": {"type": "string"}
                        },
                        "required": ["field", "message"]
                    }
                }
            },
            "required": ["code", "message"],
            "additionalProperties": true
        }),
    );

    for doc in docs
        .iter()
        .filter(|d| d.path.is_some() && d.method.is_some())
    {
        let path = doc.path.clone().unwrap();
        let method = doc.method.clone().unwrap().to_lowercase();
        let mut op = serde_json::Map::new();
        op.insert("operationId".into(), Value::String(doc.id.clone()));
        op.insert(
            "x-operation-kind".into(),
            Value::String(doc.kind.to_string()),
        );
        op.insert("x-public".into(), Value::Bool(doc.is_public));
        if let Some(summary) = &doc.summary {
            op.insert("summary".into(), Value::String(summary.clone()));
        }
        if let Some(description) = &doc.description {
            op.insert("description".into(), Value::String(description.clone()));
        }
        if !doc.tags.is_empty() {
            op.insert(
                "tags".into(),
                Value::Array(doc.tags.iter().cloned().map(Value::String).collect()),
            );
        }
        if doc.deprecated {
            op.insert("deprecated".into(), Value::Bool(true));
        }

        let mut params: Vec<Value> = Vec::new();
        if let Some(schema) = &doc.path_schema {
            let schema = hoist_schema(schema, &mut components);
            let (props, required) = schema_properties(&schema);
            for seg in path.split('/') {
                if let Some(name) = seg.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
                    let sch = props
                        .get(name)
                        .cloned()
                        .unwrap_or_else(|| json!({"type":"string"}));
                    params.push(json!({
                        "name": name,
                        "in": "path",
                        "required": true,
                        "schema": sch
                    }));
                }
            }
            for (name, sch) in &props {
                if !path.contains(&format!("{{{name}}}")) {
                    params.push(json!({"name": name, "in": "path", "required": required.contains(name), "schema": sch}));
                }
            }
        }
        if let Some(schema) = &doc.query_schema {
            let schema = hoist_schema(schema, &mut components);
            let (props, required) = schema_properties(&schema);
            for (name, sch) in props {
                params.push(json!({
                    "name": name,
                    "in": "query",
                    "required": required.contains(&name),
                    "schema": sch
                }));
            }
        }
        if !params.is_empty() {
            op.insert("parameters".into(), Value::Array(params));
        }

        if let Some(schema) = &doc.request_body_schema {
            let schema = schema_component_ref(schema, &mut components);
            let media_type = doc
                .request_body_media_type
                .as_deref()
                .unwrap_or("application/json");
            let mut content = serde_json::Map::new();
            content.insert(media_type.to_owned(), json!({ "schema": schema }));
            op.insert(
                "requestBody".into(),
                json!({
                    "required": true,
                    "content": content
                }),
            );
        }

        let mut responses = serde_json::Map::new();
        for resp in &doc.responses {
            let mut entry = serde_json::Map::new();
            entry.insert(
                "description".into(),
                Value::String(resp.description.clone()),
            );
            if let Some(schema) = &resp.schema {
                let schema = schema_component_ref(schema, &mut components);
                entry.insert(
                    "content".into(),
                    json!({"application/json": {"schema": schema}}),
                );
            } else if resp.status >= 400 {
                entry.insert(
                    "content".into(),
                    json!({"application/json": {"schema": {"$ref": "#/components/schemas/FrameworkError"}}}),
                );
            }
            responses.insert(resp.status.to_string(), Value::Object(entry));
        }
        op.insert("responses".into(), Value::Object(responses));

        if doc.is_public {
            op.insert("security".into(), Value::Array(Vec::new()));
        } else if !doc.security.is_empty() {
            let mut reqs: Vec<Value> = Vec::new();
            for name in &doc.security {
                if name == "__global__" {
                    // use global default; omit per-op override
                    reqs.clear();
                    break;
                }
                let mut req = serde_json::Map::new();
                req.insert(name.clone(), Value::Array(Vec::new()));
                reqs.push(Value::Object(req));
            }
            if !reqs.is_empty() {
                op.insert("security".into(), Value::Array(reqs));
            }
        }

        paths
            .entry(path)
            .or_default()
            .insert(method, Value::Object(op));
    }

    let mut components_obj = serde_json::Map::new();
    components_obj.insert("schemas".into(), json!(components));
    if !security_schemes.is_empty() {
        components_obj.insert("securitySchemes".into(), Value::Object(security_schemes));
    }

    let mut spec = serde_json::Map::new();
    spec.insert("openapi".into(), Value::String("3.1.0".into()));
    spec.insert(
        "info".into(),
        json!({"title": config.title, "version": config.version}),
    );
    spec.insert("servers".into(), json!([{"url": config.server_url}]));
    spec.insert("paths".into(), json!(paths));
    spec.insert("components".into(), Value::Object(components_obj));
    if !global_security.is_empty() {
        spec.insert("security".into(), Value::Array(global_security));
    }

    Value::Object(spec)
}

pub fn render_openapi_json(docs: &[OperationDoc], config: &DocsConfig) -> String {
    serde_json::to_string_pretty(&build_openapi(docs, config)).unwrap_or_else(|_| "{}".into())
}
