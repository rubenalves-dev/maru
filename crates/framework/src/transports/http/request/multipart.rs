use std::{
    collections::HashMap,
    future::Future,
    pin::pin,
    task::{Context, Poll, Waker},
};

use axum::body::Body as AxumBody;
use schemars::JsonSchema;
use validator::{Validate, ValidationErrors};

use crate::error::{FrameworkError, FrameworkResult};
use crate::operation::input::{OperationBody, OperationInput, validate_path_input};

use super::{
    Empty, FromRequest, RequestParts, RequestSchema, ensure_media_type, parse_path, parse_query,
    schema_for_type,
};

/// A parsed `multipart/form-data` request body.
#[derive(Debug, Clone, Default, JsonSchema)]
pub struct Multipart {
    pub fields: HashMap<String, String>,
    pub files: Vec<UploadedFile>,
}

/// A single uploaded file inside a [`Multipart`] body.
#[derive(Debug, Clone, JsonSchema)]
pub struct UploadedFile {
    pub field: String,
    pub file_name: Option<String>,
    pub content_type: Option<String>,
    pub bytes: Vec<u8>,
}

impl Validate for Multipart {
    fn validate(&self) -> Result<(), ValidationErrors> {
        Ok(())
    }
}

/// Read a `multipart/form-data` body.
#[derive(Debug, Clone)]
pub struct MultipartRequest<Query = Empty, Path = Empty> {
    pub body: Multipart,
    pub query: Query,
    pub path: Path,
}

/// Read only a multipart body.
pub type MultipartBody = MultipartRequest<Empty, Empty>;
/// Read a multipart body and query parameters.
pub type MultipartBodyQuery<Q> = MultipartRequest<Q, Empty>;
/// Read a multipart body and path parameters.
pub type MultipartBodyPath<P> = MultipartRequest<Empty, P>;

impl<Q, P> FromRequest for MultipartRequest<Q, P>
where
    Q: OperationInput + 'static,
    P: OperationInput + 'static,
{
    fn from_request(parts: RequestParts) -> FrameworkResult<Self> {
        let body = decode_multipart(&parts)?;
        let query = parse_query::<Q>(&parts)?;
        let path = parse_path::<P>(&parts)?;
        query.validate_input("query")?;
        path.validate_input("path")?;
        Ok(MultipartRequest { body, query, path })
    }

    fn request_schema() -> RequestSchema {
        RequestSchema {
            body: schema_for_type::<Multipart>(),
            query: schema_for_type::<Q>(),
            path: schema_for_type::<P>(),
            body_media_type: Some("multipart/form-data"),
        }
    }
}

impl<Q, P> OperationBody for MultipartRequest<Q, P>
where
    Q: OperationInput + 'static,
    P: OperationInput + 'static,
{
    fn validate_http_binding(
        _method: crate::transports::http::binding::HttpMethod,
        route_path: &str,
    ) -> Result<(), String> {
        validate_path_input::<P>(route_path)
    }
}

fn decode_multipart(parts: &RequestParts) -> FrameworkResult<Multipart> {
    ensure_media_type(parts, "multipart/form-data", true)?;
    let content_type = parts.content_type().unwrap_or_default();
    let boundary = multer::parse_boundary(content_type)
        .map_err(|_| FrameworkError::bad_request("Multipart request is missing a boundary"))?;

    let stream = AxumBody::from(parts.body.clone()).into_data_stream();
    let mut parser = multer::Multipart::new(stream, boundary);

    poll_ready(parse_fields(&mut parser))
}

async fn parse_fields(parser: &mut multer::Multipart<'_>) -> FrameworkResult<Multipart> {
    let mut result = Multipart::default();
    while let Some(field) = parser
        .next_field()
        .await
        .map_err(|err| FrameworkError::bad_request(format!("Malformed multipart body: {err}")))?
    {
        let name = field.name().map(str::to_owned).ok_or_else(|| {
            FrameworkError::bad_request("Malformed multipart part: missing field name")
        })?;
        let file_name = field.file_name().map(str::to_owned);
        let content_type = field.content_type().map(|mime| mime.to_string());
        let bytes = field.bytes().await.map_err(|err| {
            FrameworkError::bad_request(format!("Malformed multipart part: {err}"))
        })?;

        if let Some(file_name) = file_name {
            result.files.push(UploadedFile {
                field: name,
                file_name: Some(file_name),
                content_type,
                bytes: bytes.to_vec(),
            });
        } else {
            result
                .fields
                .insert(name, String::from_utf8_lossy(&bytes).into_owned());
        }
    }
    Ok(result)
}

/// Polls an in-memory multipart future to completion without needing an async executor.
fn poll_ready<F: Future>(future: F) -> F::Output {
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let mut future = pin!(future);
    match future.as_mut().poll(&mut cx) {
        Poll::Ready(output) => output,
        Poll::Pending => unreachable!("in-memory multipart stream must resolve immediately"),
    }
}
