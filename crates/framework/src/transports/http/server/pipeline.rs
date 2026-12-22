use axum::{
    Json,
    body::Body as AxumBody,
    http::{HeaderMap, HeaderValue, Method},
    response::{IntoResponse, Response},
};
use uuid::Uuid;

use crate::transports::http::{
    response::OperationResponse,
    server::{RequestMetrics, RequestObserver},
};

pub(crate) fn operation_response(response: OperationResponse) -> Response {
    let mut out = match response.body {
        Some(body) => (response.status, Json(body)).into_response(),
        None => {
            let mut r = Response::new(AxumBody::empty());
            *r.status_mut() = response.status;
            r
        }
    };

    out.headers_mut().extend(response.headers);
    out
}

pub const REQUEST_ID_HEADER: &str = "x-request-id";

pub(crate) fn resolve_request_id(headers: &HeaderMap) -> Uuid {
    headers
        .get(REQUEST_ID_HEADER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| Uuid::parse_str(value.trim()).ok())
        .unwrap_or_else(Uuid::new_v4)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn complete_request(
    span: &tracing::Span,
    mut response: Response,
    request_id: Uuid,
    method: &Method,
    path: &str,
    operation_id: Option<&str>,
    elapsed_ms: u64,
    error_code: Option<&str>,
    observer: Option<&dyn RequestObserver>,
) -> Response {
    with_request_id(&mut response, request_id);
    // A response to HEAD must never carry a body (RFC 9110 §9.3.2).
    if *method == Method::HEAD {
        *response.body_mut() = AxumBody::empty();
    }
    let status = response.status().as_u16();
    let metrics = RequestMetrics {
        request_id,
        operation_id: operation_id.map(str::to_owned),
        method: method.clone(),
        path: path.to_owned(),
        status,
        elapsed_ms,
        error_code: error_code.map(str::to_owned),
    };
    span.in_scope(|| {
        if status >= 500 {
            tracing::error!(
                status = status,
                elapsed_ms = elapsed_ms,
                code = metrics.error_code.as_deref().unwrap_or(""),
                "request failed"
            );
        } else if status >= 400 {
            tracing::warn!(
                status = status,
                elapsed_ms = elapsed_ms,
                code = metrics.error_code.as_deref().unwrap_or(""),
                "request rejected"
            );
        } else {
            tracing::info!(
                status = status,
                elapsed_ms = elapsed_ms,
                "request completed"
            );
        }
        if let Some(observer) = observer {
            observer.on_request(&metrics);
        }
    });
    response
}

fn with_request_id(response: &mut Response, request_id: Uuid) {
    let value =
        HeaderValue::from_str(&request_id.to_string()).expect("request id is a valid header value");
    response.headers_mut().insert(REQUEST_ID_HEADER, value);
}
