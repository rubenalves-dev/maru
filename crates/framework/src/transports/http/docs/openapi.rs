use std::collections::{BTreeMap, BTreeSet};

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

#[derive(Debug, Serialize)]
struct OpenApiSpec {
    openapi: &'static str,
    info: OpenApiInfo,
    servers: Vec<OpenApiServer>,
    paths: BTreeMap<String, BTreeMap<String, OperationObject>>,
    components: OpenApiComponents,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    security: Vec<BTreeMap<String, Vec<String>>>,
}

#[derive(Debug, Serialize)]
struct OpenApiInfo {
    title: String,
    version: String,
}

#[derive(Debug, Serialize)]
struct OpenApiServer {
    url: String,
}

#[derive(Debug, Serialize)]
struct OpenApiComponents {
    schemas: BTreeMap<String, Value>,
    #[serde(rename = "securitySchemes", skip_serializing_if = "BTreeMap::is_empty")]
    security_schemes: BTreeMap<String, SecuritySchemeObject>,
}

#[derive(Debug, Serialize)]
struct SecuritySchemeObject {
    #[serde(rename = "type")]
    kind: &'static str,
    scheme: String,
    #[serde(rename = "bearerFormat", skip_serializing_if = "Option::is_none")]
    bearer_format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
}

#[derive(Debug, Serialize)]
struct OperationObject {
    #[serde(rename = "operationId")]
    operation_id: String,
    #[serde(rename = "x-operation-kind")]
    operation_kind: String,
    #[serde(rename = "x-public")]
    is_public: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tags: Vec<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    deprecated: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    parameters: Vec<ParameterObject>,
    #[serde(rename = "requestBody", skip_serializing_if = "Option::is_none")]
    request_body: Option<RequestBodyObject>,
    responses: BTreeMap<String, ResponseObject>,
    #[serde(skip_serializing_if = "Option::is_none")]
    security: Option<Vec<BTreeMap<String, Vec<String>>>>,
}

#[derive(Debug, Serialize)]
struct ParameterObject {
    name: String,
    #[serde(rename = "in")]
    location: &'static str,
    required: bool,
    schema: Value,
}

#[derive(Debug, Serialize)]
struct RequestBodyObject {
    required: bool,
    content: BTreeMap<String, MediaTypeObject>,
}

#[derive(Debug, Serialize)]
struct MediaTypeObject {
    schema: Value,
}

#[derive(Debug, Serialize)]
struct ResponseObject {
    description: String,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    content: BTreeMap<String, MediaTypeObject>,
}

pub(crate) fn schema_properties(schema: &Value) -> (BTreeMap<String, Value>, BTreeSet<String>) {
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

/// Recursively hoists `$defs` entries into `components.schemas` and rewrites
/// local `#/$defs/...` references to `#/components/schemas/...`.
fn hoist_schema(schema: &Value, components: &mut BTreeMap<String, Value>) -> Value {
    let mut v = schema.clone();
    hoist_defs(&mut v, components);
    rewrite_refs(&mut v);
    v
}

fn hoist_defs(value: &mut Value, components: &mut BTreeMap<String, Value>) {
    if let Some(obj) = value.as_object_mut()
        && let Some(defs) = obj.remove("$defs").and_then(|d| d.as_object().cloned())
    {
        for (name, mut def) in defs {
            hoist_defs(&mut def, components);
            rewrite_refs(&mut def);
            components.entry(name).or_insert(def);
        }
    }
}

fn schema_component_ref(schema: &Value, components: &mut BTreeMap<String, Value>) -> Value {
    let v = hoist_schema(schema, components);
    if let Some(name) = v.get("title").and_then(|t| t.as_str()) {
        let name = name.to_string();
        components.entry(name.clone()).or_insert(v);
        return json!({ "$ref": format!("#/components/schemas/{name}") });
    }
    v
}

fn framework_error_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "code": { "type": "string" },
            "message": { "type": "string" },
            "request_id": { "type": "string", "format": "uuid" },
            "errors": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "field": { "type": "string" },
                        "message": { "type": "string" }
                    },
                    "required": ["field", "message"]
                }
            }
        },
        "required": ["code", "message"],
        "additionalProperties": true
    })
}

fn build_parameters(
    doc: &OperationDoc,
    path: &str,
    components: &mut BTreeMap<String, Value>,
) -> Vec<ParameterObject> {
    let mut params = Vec::new();
    if let Some(schema) = &doc.path_schema {
        let schema = hoist_schema(schema, components);
        let (props, required) = schema_properties(&schema);
        for seg in path.split('/') {
            if let Some(name) = seg.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
                let sch = props
                    .get(name)
                    .cloned()
                    .unwrap_or_else(|| json!({ "type": "string" }));
                params.push(ParameterObject {
                    name: name.to_owned(),
                    location: "path",
                    required: true,
                    schema: sch,
                });
            }
        }
        for (name, sch) in &props {
            if !path.contains(&format!("{{{name}}}")) {
                params.push(ParameterObject {
                    name: name.clone(),
                    location: "path",
                    required: required.contains(name),
                    schema: sch.clone(),
                });
            }
        }
    }
    if let Some(schema) = &doc.query_schema {
        let schema = hoist_schema(schema, components);
        let (props, required) = schema_properties(&schema);
        for (name, sch) in props {
            params.push(ParameterObject {
                required: required.contains(&name),
                name,
                location: "query",
                schema: sch,
            });
        }
    }
    params
}

fn build_responses(
    doc: &OperationDoc,
    components: &mut BTreeMap<String, Value>,
) -> BTreeMap<String, ResponseObject> {
    let mut responses = BTreeMap::new();
    for resp in &doc.responses {
        let mut content = BTreeMap::new();
        if let Some(schema) = &resp.schema {
            content.insert(
                "application/json".to_owned(),
                MediaTypeObject {
                    schema: schema_component_ref(schema, components),
                },
            );
        } else if resp.status >= 400 {
            content.insert(
                "application/json".to_owned(),
                MediaTypeObject {
                    schema: json!({ "$ref": "#/components/schemas/FrameworkError" }),
                },
            );
        }
        responses.insert(
            resp.status.to_string(),
            ResponseObject {
                description: resp.description.clone(),
                content,
            },
        );
    }
    responses
}

fn build_security(doc: &OperationDoc) -> Option<Vec<BTreeMap<String, Vec<String>>>> {
    if doc.is_public {
        return Some(Vec::new());
    }
    if doc.security.is_empty() {
        return None;
    }
    let mut reqs = Vec::new();
    for name in &doc.security {
        if name == "__global__" {
            // Use global default; omit per-operation override.
            return None;
        }
        let mut req = BTreeMap::new();
        req.insert(name.clone(), Vec::new());
        reqs.push(req);
    }
    (!reqs.is_empty()).then_some(reqs)
}

pub(crate) fn build_openapi(docs: &[OperationDoc], config: &DocsConfig) -> Value {
    let mut paths: BTreeMap<String, BTreeMap<String, OperationObject>> = BTreeMap::new();
    let mut schemas = BTreeMap::from([("FrameworkError".to_owned(), framework_error_schema())]);
    let mut security_schemes = BTreeMap::new();
    let mut global_security = Vec::new();

    for security in &config.security_schemes {
        security_schemes.insert(
            security.name.clone(),
            SecuritySchemeObject {
                kind: "http",
                scheme: security.scheme.clone(),
                bearer_format: security.bearer_format.clone(),
                description: security.description.clone(),
            },
        );
    }
    if let Some(default_name) = &config.default_security {
        let mut req = BTreeMap::new();
        req.insert(default_name.clone(), Vec::new());
        global_security.push(req);
    }

    for doc in docs
        .iter()
        .filter(|d| d.path.is_some() && d.method.is_some())
    {
        let path = doc.path.clone().unwrap();
        let method = doc.method.clone().unwrap().to_lowercase();
        let parameters = build_parameters(doc, &path, &mut schemas);
        let request_body = doc.request_body_schema.as_ref().map(|schema| {
            let media_type = doc
                .request_body_media_type
                .as_deref()
                .unwrap_or("application/json")
                .to_owned();
            let mut content = BTreeMap::new();
            content.insert(
                media_type,
                MediaTypeObject {
                    schema: schema_component_ref(schema, &mut schemas),
                },
            );
            RequestBodyObject {
                required: true,
                content,
            }
        });
        let responses = build_responses(doc, &mut schemas);
        let security = build_security(doc);

        let op = OperationObject {
            operation_id: doc.id.clone(),
            operation_kind: doc.kind.to_string(),
            is_public: doc.is_public,
            summary: doc.summary.clone(),
            description: doc.description.clone(),
            tags: doc.tags.clone(),
            deprecated: doc.deprecated,
            parameters,
            request_body,
            responses,
            security,
        };

        paths.entry(path).or_default().insert(method, op);
    }

    let spec = OpenApiSpec {
        openapi: "3.1.0",
        info: OpenApiInfo {
            title: config.title.clone(),
            version: config.version.clone(),
        },
        servers: vec![OpenApiServer {
            url: config.server_url.clone(),
        }],
        paths,
        components: OpenApiComponents {
            schemas,
            security_schemes,
        },
        security: global_security,
    };

    serde_json::to_value(spec).unwrap_or_else(|_| json!({}))
}

pub fn render_openapi_json(docs: &[OperationDoc], config: &DocsConfig) -> String {
    serde_json::to_string_pretty(&build_openapi(docs, config)).unwrap_or_else(|_| "{}".into())
}
