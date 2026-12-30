use std::collections::HashMap;

use axum::http::{HeaderMap, header::CONTENT_TYPE};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use validator::{Validate, ValidationErrors};

use crate::error::FrameworkResult;
use crate::operation::input::{
    InputField, OperationBody, OperationInput, combine_input_validation, validate_path_input,
};
use crate::transports::http::binding::HttpMethod;

mod decoding;
mod form;
mod multipart;
mod raw;

pub(crate) use decoding::{
    decode_json, ensure_media_type, flatten_validation_errors, parse_path, parse_query,
    schema_for_type,
};
pub use form::{FormBody, FormBodyPath, FormBodyQuery, FormQueryPath, FormRequest};
pub use multipart::{
    Multipart, MultipartBody, MultipartBodyPath, MultipartBodyQuery, MultipartRequest, UploadedFile,
};
pub use raw::{Raw, RawBody, RawPath, RawQuery, RawRequest};

#[derive(Debug, Clone, Copy, Default, Deserialize, JsonSchema)]
pub struct Empty {}

impl OperationInput for Empty {
    fn input_fields() -> Vec<InputField> {
        Vec::new()
    }
}

impl Validate for Empty {
    fn validate(&self) -> Result<(), ValidationErrors> {
        Ok(())
    }
}

/// A request split by source. Every field is deserialized from exactly
/// one place: JSON body, query string, or path parameters. A parameter
/// can therefore never override a body field.
#[derive(Debug, Clone)]
pub struct Request<Body = Empty, Query = Empty, Path = Empty> {
    pub body: Body,
    pub query: Query,
    pub path: Path,
}

impl<B, Q, P> Request<B, Q, P>
where
    Q: Default,
    P: Default,
{
    pub fn new(body: B) -> Self {
        Self {
            body,
            query: Q::default(),
            path: P::default(),
        }
    }
}

/// Read only the JSON body.
pub type Body<T> = Request<T, Empty, Empty>;
/// Read only query parameters.
pub type Query<T> = Request<Empty, T, Empty>;
/// Read only path parameters.
pub type Path<T> = Request<Empty, Empty, T>;
/// Read a JSON body and query parameters.
pub type BodyQuery<B, Q> = Request<B, Q, Empty>;
/// Read a JSON body and path parameters.
pub type BodyPath<B, P> = Request<B, Empty, P>;
/// Read query and path parameters.
pub type QueryPath<Q, P> = Request<Empty, Q, P>;

/// Raw request sources handed to [`FromRequest`].
pub struct RequestParts {
    pub body: Vec<u8>,
    pub query: Option<String>,
    pub path: HashMap<String, String>,
    pub headers: HeaderMap,
}

impl RequestParts {
    pub fn new(body: Vec<u8>, query: Option<String>, path: HashMap<String, String>) -> Self {
        Self {
            body,
            query,
            path,
            headers: HeaderMap::new(),
        }
    }

    /// Returns the request's `Content-Type` header, if present and valid UTF-8.
    pub fn content_type(&self) -> Option<&str> {
        self.headers
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
    }
}

/// Schema information for an operation's inputs.
#[derive(Debug, Clone, Default)]
pub struct RequestSchema {
    pub body: Option<Value>,
    pub query: Option<Value>,
    pub path: Option<Value>,
    pub body_media_type: Option<&'static str>,
}

/// Deserializes a typed [`Request`] from its raw sources.
pub trait FromRequest: Sized {
    fn from_request(parts: RequestParts) -> FrameworkResult<Self>;

    /// Extract this input with the operation's HTTP method and route.
    /// Non-flat request wrappers keep their regular source-based behavior.
    fn from_operation_request(
        parts: RequestParts,
        _method: HttpMethod,
        _route_path: Option<&str>,
    ) -> FrameworkResult<Self> {
        Self::from_request(parts)
    }

    fn request_schema() -> RequestSchema {
        RequestSchema::default()
    }

    /// Build the request schema for a specific HTTP operation.
    /// Non-flat request wrappers keep their regular source-based schema.
    fn request_schema_for_operation(
        _method: HttpMethod,
        _route_path: Option<&str>,
    ) -> RequestSchema {
        Self::request_schema()
    }
}

impl<B, Q, P> FromRequest for Request<B, Q, P>
where
    B: OperationInput + 'static,
    Q: OperationInput + 'static,
    P: OperationInput + 'static,
{
    fn from_request(parts: RequestParts) -> FrameworkResult<Self> {
        let body = decode_json::<B>(&parts)?;
        let query = parse_query::<Q>(&parts)?;
        let path = parse_path::<P>(&parts)?;
        combine_input_validation([
            body.validate_input("body"),
            query.validate_input("query"),
            path.validate_input("path"),
        ])?;
        Ok(Request { body, query, path })
    }

    fn request_schema() -> RequestSchema {
        RequestSchema {
            body: schema_for_type::<B>(),
            query: schema_for_type::<Q>(),
            path: schema_for_type::<P>(),
            body_media_type: Some("application/json"),
        }
    }
}

impl<B, Q, P> OperationBody for Request<B, Q, P>
where
    B: OperationInput + 'static,
    Q: OperationInput + 'static,
    P: OperationInput + 'static,
{
    fn validate_http_binding(_method: HttpMethod, route_path: &str) -> Result<(), String> {
        validate_path_input::<P>(route_path)
    }
}
