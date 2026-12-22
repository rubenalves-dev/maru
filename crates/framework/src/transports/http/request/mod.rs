use std::collections::HashMap;

use axum::http::{HeaderMap, header::CONTENT_TYPE};
use schemars::JsonSchema;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use validator::{Validate, ValidationErrors};

use crate::error::FrameworkResult;

mod decoding;
mod form;
mod multipart;
mod raw;

pub(crate) use decoding::{
    decode_json, ensure_media_type, flatten_validation_errors, parse_path, parse_query,
    schema_for_type, validate_sources,
};
pub use form::{FormBody, FormBodyPath, FormBodyQuery, FormQueryPath, FormRequest};
pub use multipart::{
    Multipart, MultipartBody, MultipartBodyPath, MultipartBodyQuery, MultipartRequest, UploadedFile,
};
pub use raw::{Raw, RawBody, RawPath, RawQuery, RawRequest};

#[derive(Debug, Clone, Copy, Default, Deserialize, JsonSchema)]
pub struct Empty {}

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
    fn request_schema() -> RequestSchema {
        RequestSchema::default()
    }
}

impl<B, Q, P> FromRequest for Request<B, Q, P>
where
    B: DeserializeOwned + JsonSchema + Validate + 'static,
    Q: DeserializeOwned + JsonSchema + Validate + 'static,
    P: DeserializeOwned + JsonSchema + Validate + 'static,
{
    fn from_request(parts: RequestParts) -> FrameworkResult<Self> {
        let body = decode_json::<B>(&parts)?;
        let query = parse_query::<Q>(&parts)?;
        let path = parse_path::<P>(&parts)?;
        validate_sources(&body, &query, &path)?;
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
