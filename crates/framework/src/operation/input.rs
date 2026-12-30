//! Metadata for the flat input model.
//!
//! An input struct opts in with `#[operation_input]`. The attribute adds
//! the framework's deserialization and schema derives and generates the
//! field-name/source metadata. Validation is opt-in via `Validate`.

use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use validator::Validate;

use crate::{
    error::{FrameworkError, FrameworkResult},
    transports::http::{binding::HttpMethod, request::flatten_validation_errors},
};

/// The transport source a field is read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InputSource {
    Path,
    Query,
    Body,
}

/// Metadata for one field of an input struct.
///
/// `source` is `None` for unannotated fields; the HTTP adapter resolves
/// them to the method default (body for POST/PUT/PATCH, query for
/// GET/DELETE).
#[derive(Debug, Clone)]
pub struct InputField {
    pub name: String,
    /// Canonical wire name used for deserialization, HTTP extraction, and OpenAPI schemas.
    pub wire_name: String,
    /// Additional accepted wire names from `#[serde(alias = "...")]`.
    pub aliases: Vec<String>,
    pub source: Option<InputSource>,
}

impl InputField {
    pub fn new(name: impl Into<String>, source: Option<InputSource>) -> Self {
        let name = name.into();
        Self {
            wire_name: name.clone(),
            name,
            aliases: Vec::new(),
            source,
        }
    }

    /// Returns whether `candidate` matches this field's canonical wire name or any alias.
    pub fn matches_wire_name(&self, candidate: &str) -> bool {
        self.wire_name == candidate || self.aliases.iter().any(|alias| alias == candidate)
    }
}

/// Implemented by input structs that declare their fields' sources.
pub trait OperationInput: DeserializeOwned + JsonSchema {
    fn input_fields() -> Vec<InputField>;

    /// Validate this input. The attribute macro generates a `Validate`
    /// call only when the struct explicitly derives `Validate`.
    fn validate_input(&self, _prefix: &str) -> FrameworkResult<()> {
        Ok(())
    }
}

/// Marker for a type that can be used as an operation's complete input.
/// Built-in request wrappers implement this only when their component
/// body/query/path types implement [`OperationInput`].
pub trait OperationBody: crate::transports::http::request::FromRequest {
    fn validate_http_binding(_method: HttpMethod, _route_path: &str) -> Result<(), String> {
        Ok(())
    }
}

impl<T> OperationBody for T
where
    T: OperationInput + crate::transports::http::request::FromRequest,
{
    fn validate_http_binding(method: HttpMethod, route_path: &str) -> Result<(), String> {
        resolve_input::<T>(method, Some(route_path)).map(|_| ())
    }
}

/// Verify that a request component used for path parameters matches the
/// placeholders in its operation route.
pub fn validate_path_input<T: OperationInput>(route_path: &str) -> Result<(), String> {
    let placeholders = route_placeholders(route_path);
    let fields = T::input_fields();
    for field in &fields {
        if !field.aliases.is_empty() {
            return Err(format!(
                "path field '{}' may not declare serde aliases ({})",
                field.name,
                field.aliases.join(", ")
            ));
        }
        if !placeholders.contains(&field.wire_name) {
            return Err(format!(
                "route '{route_path}' has no placeholder for path field '{}'",
                field.wire_name
            ));
        }
    }
    for placeholder in placeholders {
        if !fields.iter().any(|field| field.wire_name == placeholder) {
            return Err(format!(
                "route '{route_path}' has placeholder '{placeholder}' but no path input field declares it"
            ));
        }
    }
    Ok(())
}

/// Adapter used by generated implementations for structs deriving
/// `validator::Validate`.
#[doc(hidden)]
pub fn validate_operation_input<T: Validate>(value: &T, prefix: &str) -> FrameworkResult<()> {
    match value.validate() {
        Ok(()) => Ok(()),
        Err(errors) => {
            let mut flat = Vec::new();
            flatten_validation_errors(errors, prefix, &mut flat);
            Err(FrameworkError::validation_errors(flat))
        }
    }
}

/// Combine validation results from multiple request sources into one 422.
/// Non-validation errors (for example extraction failures) still return
/// immediately.
pub(crate) fn combine_input_validation(
    results: impl IntoIterator<Item = FrameworkResult<()>>,
) -> FrameworkResult<()> {
    let mut errors = Vec::new();
    for result in results {
        let Err(error) = result else {
            continue;
        };
        if error.status != 422 || error.code != "validation_failed" {
            return Err(error);
        }
        let Some(items) = error
            .details
            .get("errors")
            .and_then(|value| value.as_array())
        else {
            return Err(error);
        };
        let mut parsed_any = false;
        for item in items {
            if let (Some(field), Some(message)) = (
                item.get("field").and_then(|value| value.as_str()),
                item.get("message").and_then(|value| value.as_str()),
            ) {
                errors.push((field.to_owned(), message.to_owned()));
                parsed_any = true;
            }
        }
        if !parsed_any {
            return Err(error);
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(FrameworkError::validation_errors(errors))
    }
}

/// A field of a resolved input table: its name, wire names, and final source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedInputField {
    pub name: String,
    pub wire_name: String,
    pub aliases: Vec<String>,
    pub source: InputSource,
}

impl ResolvedInputField {
    /// Returns whether `candidate` matches this field's canonical wire name or any alias.
    pub fn matches_wire_name(&self, candidate: &str) -> bool {
        self.wire_name == candidate || self.aliases.iter().any(|alias| alias == candidate)
    }
}

/// The resolved field table for one operation's input.
#[derive(Debug, Clone, Default)]
pub struct InputTable {
    pub fields: Vec<ResolvedInputField>,
}

impl InputTable {
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }
}

/// Resolve the metadata of an input struct against an HTTP method and
/// route path.
///
/// Unannotated fields get the method default: body for POST/PUT/PATCH,
/// query for GET/DELETE. The route path must have exactly one
/// `#[http(path)]` field per placeholder.
pub fn resolve_input<T: OperationInput>(
    method: HttpMethod,
    route_path: Option<&str>,
) -> Result<InputTable, String> {
    let mut fields = Vec::new();
    for field in T::input_fields() {
        let source = match field.source {
            Some(source) => source,
            None => default_source(method),
        };
        if source == InputSource::Path && !field.aliases.is_empty() {
            return Err(format!(
                "path field '{}' may not declare serde aliases ({})",
                field.name,
                field.aliases.join(", ")
            ));
        }
        fields.push(ResolvedInputField {
            name: field.name,
            wire_name: field.wire_name,
            aliases: field.aliases,
            source,
        });
    }

    if let Some(route_path) = route_path {
        let placeholders = route_placeholders(route_path);
        for field in &fields {
            if field.source == InputSource::Path && !placeholders.contains(&field.wire_name) {
                return Err(format!(
                    "route '{route_path}' has no placeholder for path field '{}'",
                    field.wire_name
                ));
            }
        }
        for placeholder in &placeholders {
            if !fields
                .iter()
                .any(|field| field.source == InputSource::Path && field.wire_name == *placeholder)
            {
                return Err(format!(
                    "route '{route_path}' has placeholder '{placeholder}' but no `#[http(path)]` field declares it"
                ));
            }
        }
    }

    Ok(InputTable { fields })
}

fn default_source(method: HttpMethod) -> InputSource {
    match method {
        HttpMethod::Post | HttpMethod::Put | HttpMethod::Patch => InputSource::Body,
        HttpMethod::Get | HttpMethod::Delete | HttpMethod::Head | HttpMethod::Options => {
            InputSource::Query
        }
    }
}

/// Extract the `{name}` placeholders from an HTTP route path.
pub fn route_placeholders(path: &str) -> Vec<String> {
    let mut out = Vec::new();
    for segment in path.split('/') {
        if let Some(name) = segment.strip_prefix('{').and_then(|s| s.strip_suffix('}'))
            && !out.contains(&name.to_string())
        {
            out.push(name.to_string());
        }
    }
    out
}
