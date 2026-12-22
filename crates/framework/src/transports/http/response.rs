use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;

use crate::{
    error::{FrameworkError, FrameworkResult},
    transports::http::request::schema_for_type,
};

#[derive(Debug)]
pub struct OperationResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Option<Value>,
}

impl OperationResponse {
    pub fn new(status: StatusCode, body: Option<Value>) -> Self {
        Self {
            status,
            headers: HeaderMap::new(),
            body,
        }
    }

    pub fn json<T: Serialize>(status: StatusCode, body: &T) -> FrameworkResult<Self> {
        let body = serde_json::to_value(body).map_err(|error| {
            FrameworkError::internal(format!("Failed to serialize response body: {error}"))
                .caused_by(error)
        })?;
        Ok(Self::new(status, Some(body)))
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ResponseSpec {
    pub status: u16,
    pub description: String,
    pub schema: Option<Value>,
}

impl ResponseSpec {
    pub fn new(status: u16, description: impl Into<String>, schema: Option<Value>) -> Self {
        Self {
            status,
            description: description.into(),
            schema,
        }
    }

    pub fn json<T: JsonSchema + 'static>(status: u16, description: impl Into<String>) -> Self {
        Self::new(status, description, schema_for_type::<T>())
    }
}

pub trait IntoOperationResponse {
    fn into_operation_response(self) -> FrameworkResult<OperationResponse>;
    fn response_specs() -> Vec<ResponseSpec> {
        vec![ResponseSpec::new(200, "Success", None)]
    }
}

impl<T: Serialize + JsonSchema + 'static> IntoOperationResponse for T {
    fn into_operation_response(self) -> FrameworkResult<OperationResponse> {
        OperationResponse::json(StatusCode::OK, &self)
    }

    fn response_specs() -> Vec<ResponseSpec> {
        vec![ResponseSpec::new(200, "Success", schema_for_type::<T>())]
    }
}

#[derive(Debug, Clone)]
pub struct Created<T>(pub T);

impl<T: Serialize + JsonSchema + 'static> IntoOperationResponse for Created<T> {
    fn into_operation_response(self) -> FrameworkResult<OperationResponse> {
        OperationResponse::json(StatusCode::CREATED, &self.0)
    }

    fn response_specs() -> Vec<ResponseSpec> {
        vec![ResponseSpec::new(201, "Created", schema_for_type::<T>())]
    }
}

#[derive(Debug, Clone)]
pub struct Accepted<T>(pub T);

impl<T: Serialize + JsonSchema + 'static> IntoOperationResponse for Accepted<T> {
    fn into_operation_response(self) -> FrameworkResult<OperationResponse> {
        OperationResponse::json(StatusCode::ACCEPTED, &self.0)
    }

    fn response_specs() -> Vec<ResponseSpec> {
        vec![ResponseSpec::new(202, "Accepted", schema_for_type::<T>())]
    }
}

#[derive(Debug, Clone, Copy)]
pub struct NoContent;

impl IntoOperationResponse for NoContent {
    fn into_operation_response(self) -> FrameworkResult<OperationResponse> {
        Ok(OperationResponse::new(StatusCode::NO_CONTENT, None))
    }

    fn response_specs() -> Vec<ResponseSpec> {
        vec![ResponseSpec::new(204, "No content", None)]
    }
}

#[derive(Debug, Clone)]
pub struct WithHeaders<R> {
    inner: R,
    headers: Vec<(String, String)>,
}

impl<R> WithHeaders<R> {
    pub fn new(inner: R) -> Self {
        Self {
            inner,
            headers: Vec::new(),
        }
    }

    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn inner(&self) -> &R {
        &self.inner
    }

    pub fn into_inner(self) -> R {
        self.inner
    }

    pub fn headers(&self) -> &[(String, String)] {
        &self.headers
    }
}

impl<R: IntoOperationResponse> IntoOperationResponse for WithHeaders<R> {
    fn into_operation_response(self) -> FrameworkResult<OperationResponse> {
        let mut response = self.inner.into_operation_response()?;
        for (name, value) in self.headers {
            let name: HeaderName = name.parse().map_err(|error| {
                FrameworkError::internal(format!("Invalid response header name: {error}"))
                    .caused_by(error)
            })?;
            let value = HeaderValue::from_str(&value).map_err(|error| {
                FrameworkError::internal(format!("Invalid response header value: {error}"))
                    .caused_by(error)
            })?;
            response.headers.insert(name, value);
        }
        Ok(response)
    }

    fn response_specs() -> Vec<ResponseSpec> {
        R::response_specs()
    }
}
