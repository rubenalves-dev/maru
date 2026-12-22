use std::error::Error as StdError;

use axum::http::{HeaderName, HeaderValue};
use serde_json::{Map as JsonMap, Value, json};

pub type FrameworkResult<T> = Result<T, FrameworkError>;

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct FrameworkError {
    pub status: u16,
    pub code: String,
    pub message: String,
    pub headers: Vec<(HeaderName, HeaderValue)>,
    pub details: JsonMap<String, Value>,
    #[source]
    pub source: Option<Box<dyn StdError + Send + Sync>>,
}

impl FrameworkError {
    pub fn new(status: u16, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            status,
            code: code.into(),
            message: message.into(),
            headers: Vec::new(),
            details: JsonMap::new(),
            source: None,
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(400, "bad_request", message)
    }

    pub fn unsupported_media_type(message: impl Into<String>) -> Self {
        Self::new(415, "unsupported_media_type", message)
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(401, "unauthorized", message)
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(403, "forbidden", message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(404, "not_found", message)
    }

    pub fn conflict(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(409, code, message)
    }

    pub fn unprocessable_entity(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(422, code, message)
    }

    pub fn too_many_requests(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(429, code, message)
    }

    pub fn gateway_timeout(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(504, code, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(500, "internal_error", message)
    }

    pub fn validation_errors<I, F, M>(errors: I) -> Self
    where
        I: IntoIterator<Item = (F, M)>,
        F: Into<String>,
        M: Into<String>,
    {
        let errors = errors
            .into_iter()
            .map(|(field, message)| json!({ "field": field.into(), "message": message.into() }))
            .collect();
        Self::unprocessable_entity("validation_failed", "Validation failed")
            .detail("errors", Value::Array(errors))
    }

    pub fn header(self, name: &str, value: &str) -> FrameworkResult<Self> {
        let name: HeaderName = name.parse().map_err(|error| {
            Self::internal(format!("Invalid error header name: {error}")).caused_by(error)
        })?;
        let value = HeaderValue::from_str(value).map_err(|error| {
            Self::internal(format!("Invalid error header value: {error}")).caused_by(error)
        })?;
        Ok(self.with_header(name, value))
    }

    pub fn with_header(mut self, name: HeaderName, value: HeaderValue) -> Self {
        self.headers.push((name, value));
        self
    }

    pub fn detail(mut self, key: impl Into<String>, value: Value) -> Self {
        self.details.insert(key.into(), value);
        self
    }

    pub fn caused_by(mut self, source: impl StdError + Send + Sync + 'static) -> Self {
        self.source = Some(Box::new(source));
        self
    }
}
