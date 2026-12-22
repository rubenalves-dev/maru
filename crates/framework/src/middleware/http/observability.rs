use axum::http::{HeaderName, HeaderValue};
use tracing::Instrument;

use crate::middleware::{Middleware, middleware};

/// Adds `x-request-id` to every response (success or error).
pub fn request_id_middleware() -> Middleware {
    middleware(|_info, ctx, next| {
        let request_id = ctx.request_id.to_string();
        Box::pin(async move {
            let mut result = next(ctx).await;
            if let Ok(value) = HeaderValue::from_str(&request_id) {
                match &mut result {
                    Ok(response) => {
                        response.headers.insert("x-request-id", value);
                    }
                    Err(error) => {
                        error
                            .headers
                            .push((HeaderName::from_static("x-request-id"), value));
                    }
                }
            }
            result
        })
    })
}

/// Logs each operation through `tracing`.
///
/// The built-in HTTP server already emits one event per request, so this is
/// only needed for custom routers built directly from [`Application`].
pub fn log_middleware() -> Middleware {
    middleware(|info, ctx, next| {
        let operation_id = info.id.clone();
        let method = ctx.method().to_string();
        let path = ctx.path().to_string();
        let request_id = ctx.request_id;
        let span = tracing::info_span!(
            "http_request",
            request_id = %request_id,
            operation_id = %operation_id,
            method = %method,
            path = %path,
        );
        Box::pin(async move {
            let started = tokio::time::Instant::now();
            let result = next(ctx).instrument(span.clone()).await;
            let elapsed_ms = started.elapsed().as_millis() as u64;
            let (status, code) = match &result {
                Ok(response) => (response.status.as_u16(), None),
                Err(error) => (error.status, Some(error.code.as_str())),
            };
            span.in_scope(|| {
                if status >= 500 {
                    tracing::error!(
                        status = status,
                        elapsed_ms = elapsed_ms,
                        code = code.unwrap_or(""),
                        "request failed"
                    );
                } else if status >= 400 {
                    tracing::warn!(
                        status = status,
                        elapsed_ms = elapsed_ms,
                        code = code.unwrap_or(""),
                        "request rejected"
                    );
                } else {
                    tracing::info!(
                        status = status,
                        elapsed_ms = elapsed_ms,
                        "request completed"
                    );
                }
            });
            result
        })
    })
}
