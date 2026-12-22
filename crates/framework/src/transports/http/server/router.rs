use std::{collections::HashMap, sync::Arc};

use axum::{
    Json, Router,
    body::{Body as AxumBody, to_bytes},
    extract::Path as AxumPath,
    http::{Method, Request as HttpRequest, StatusCode},
    response::IntoResponse,
    routing::{any, get},
};
use serde_json::{Value, json};
use tokio::sync::watch;
use tracing::Instrument;

use crate::{
    application::registry::ErasedOperation,
    context::{CancellationToken, Context, wait_cancelled},
    error::{FrameworkError, FrameworkResult},
    transports::http::{
        docs::{
            DocsConfig, build_openapi, docs_asset_path_allowed, docs_asset_response,
            render_docs_page,
        },
        request::RequestParts,
        response::OperationResponse,
    },
};

use super::{
    HttpServer,
    cors::cors_layer,
    pipeline::{complete_request, operation_response, resolve_request_id},
};

impl HttpServer {
    pub(super) fn build_router(self, cancelled: watch::Receiver<bool>) -> Router {
        if let Err(error) = self.app.validate_state() {
            panic!("{}", error.message);
        }
        let docs = self.docs.clone();
        let docs_spec = docs.as_ref().map(|cfg| self.openapi_spec(cfg));
        let cors = self.cors;
        let mut routes: HashMap<String, Vec<Arc<dyn ErasedOperation>>> = HashMap::new();

        // Only operations exposed through HTTP are registered.
        for operation in self.app.operations {
            if let Some(http) = operation.http() {
                routes.entry(http.path.clone()).or_default().push(operation);
            }
        }

        let global_middleware = Arc::new(self.app.middlewares);
        let state = Arc::new(self.app.state);
        let body_limit = self.body_limit;
        let timeout = self.timeout;
        let observer = self.observer;

        let mut router = Router::new();

        let registered_paths: std::collections::HashSet<String> = routes.keys().cloned().collect();
        for (path, operations) in routes {
            let operations = Arc::new(operations);
            let global_middleware = Arc::clone(&global_middleware);
            let state = Arc::clone(&state);
            let cancelled = cancelled.clone();
            let observer = observer.clone();

            let handler = move |AxumPath(path_params): AxumPath<HashMap<String, String>>,
                                request: HttpRequest<AxumBody>| {
                let operations = Arc::clone(&operations);
                let global_middleware = Arc::clone(&global_middleware);
                let state = Arc::clone(&state);
                let cancelled = cancelled.clone();
                let observer = observer.clone();

                async move {
                    let (parts, body) = request.into_parts();
                    let path = parts.uri.path().to_string();
                    let query = parts.uri.query().map(str::to_owned);
                    let method = parts.method;
                    let headers = parts.headers;
                    let extensions = parts.extensions;

                    let request_id = resolve_request_id(&headers);
                    let started = tokio::time::Instant::now();
                    let span = tracing::info_span!(
                        "http_request",
                        request_id = %request_id,
                        operation_id = tracing::field::Empty,
                        method = %method,
                        path = %path,
                    );

                    // Resolve the operation by HTTP method. A HEAD request
                    // without an explicit HEAD operation falls back to GET.
                    let mut operation = operations.iter().find(|operation| {
                        operation
                            .http()
                            .is_some_and(|config| config.method.matches(&method))
                    });
                    if operation.is_none() && method == Method::HEAD {
                        operation = operations.iter().find(|operation| {
                            operation
                                .http()
                                .is_some_and(|config| config.method.matches(&Method::GET))
                        });
                    }

                    let Some(operation) = operation else {
                        let response = (
                            StatusCode::METHOD_NOT_ALLOWED,
                            Json(json!({
                                "code": "method_not_allowed",
                                "message": "Method not allowed"
                            })),
                        )
                            .into_response();
                        return complete_request(
                            &span,
                            response,
                            request_id,
                            &method,
                            &path,
                            None,
                            started.elapsed().as_millis() as u64,
                            Some("method_not_allowed"),
                            observer.as_deref(),
                        );
                    };
                    let operation_id = operation.info().id.clone();
                    span.record("operation_id", operation_id.as_str());

                    // Read request body.
                    let bytes = match to_bytes(body, body_limit).await {
                        Ok(bytes) => bytes,
                        Err(error) => {
                            let error = FrameworkError::bad_request(format!(
                                "Invalid request body: {error}"
                            ));
                            let code = error.code.clone();
                            let response = error.into_response();
                            return complete_request(
                                &span,
                                response,
                                request_id,
                                &method,
                                &path,
                                Some(&operation_id),
                                started.elapsed().as_millis() as u64,
                                Some(&code),
                                observer.as_deref(),
                            );
                        }
                    };

                    let request = RequestParts {
                        body: bytes.to_vec(),
                        query: query.clone(),
                        path: path_params,
                        headers: headers.clone(),
                    };

                    let token = CancellationToken::new();
                    let deadline = timeout.map(|duration| tokio::time::Instant::now() + duration);
                    let ctx = Context::with_request(
                        request_id,
                        operation_id.clone(),
                        method.clone(),
                        path.clone(),
                        query,
                        headers,
                        extensions,
                        Arc::clone(&state),
                        token.clone(),
                        deadline,
                    );

                    let (response, error_code) = async move {
                        let mut invoke = operation.invoke(ctx, request, &global_middleware);

                        enum Completion {
                            Invoked(FrameworkResult<OperationResponse>),
                            TimedOut,
                            Shutdown,
                        }

                        let completion = match timeout {
                            Some(duration) => {
                                let sleep = tokio::time::sleep(duration);
                                tokio::select! {
                                    result = &mut invoke => Completion::Invoked(result),
                                    _ = sleep => Completion::TimedOut,
                                    _ = wait_cancelled(cancelled) => Completion::Shutdown,
                                }
                            }
                            None => {
                                tokio::select! {
                                    result = &mut invoke => Completion::Invoked(result),
                                    _ = wait_cancelled(cancelled) => Completion::Shutdown,
                                }
                            }
                        };

                        let result = match completion {
                            Completion::Invoked(result) => result,
                            Completion::TimedOut => {
                                token.cancel();
                                drop(invoke);
                                Err(FrameworkError::gateway_timeout(
                                    "request_timeout",
                                    "Request timed out",
                                ))
                            }
                            Completion::Shutdown => {
                                token.cancel();
                                match deadline {
                                    Some(deadline) => tokio::time::timeout_at(deadline, invoke)
                                        .await
                                        .unwrap_or_else(|_| {
                                            Err(FrameworkError::gateway_timeout(
                                                "request_timeout",
                                                "Request timed out",
                                            ))
                                        }),
                                    None => invoke.await,
                                }
                            }
                        };

                        let mut error_code = None;
                        let response = match result {
                            Ok(output) => operation_response(output),
                            Err(mut error) => {
                                error_code = Some(error.code.clone());
                                error.details.insert("request_id".into(), json!(request_id));
                                error.into_response()
                            }
                        };
                        (response, error_code)
                    }
                    .instrument(span.clone())
                    .await;

                    complete_request(
                        &span,
                        response,
                        request_id,
                        &method,
                        &path,
                        Some(&operation_id),
                        started.elapsed().as_millis() as u64,
                        error_code.as_deref(),
                        observer.as_deref(),
                    )
                }
            };

            router = router.route(&path, any(handler));
        }

        if let (Some(cfg), Some(spec)) = (docs, docs_spec) {
            let openapi_path = cfg.openapi_path.clone();
            let docs_path = cfg.docs_path.clone();
            if registered_paths.contains(&openapi_path) {
                tracing::warn!(
                    path = %openapi_path,
                    "docs: skipping route (conflicts with an existing route)"
                );
            } else {
                let spec_for_route = spec.clone();
                router = router.route(
                    &openapi_path,
                    get(move || {
                        let spec = spec_for_route.clone();
                        async move { (StatusCode::OK, Json(spec)) }
                    }),
                );
            }
            if registered_paths.contains(&docs_path) {
                tracing::warn!(
                    path = %docs_path,
                    "docs: skipping route (conflicts with an existing route)"
                );
            } else {
                let html = render_docs_page(&cfg.ui, &cfg.title, &openapi_path);
                router = router.route(
                    &docs_path,
                    get(move || {
                        let html = html.clone();
                        async move {
                            (
                                StatusCode::OK,
                                [("content-type", "text/html; charset=utf-8")],
                                html,
                            )
                        }
                    }),
                );
            }
            let mut asset_paths = std::collections::HashSet::new();
            for asset in &cfg.assets {
                if !docs_asset_path_allowed(&asset.path, &docs_path) {
                    tracing::warn!(
                        path = %asset.path,
                        docs_path = %docs_path,
                        "docs: skipping asset (path must be under docs_path)"
                    );
                    continue;
                }
                if registered_paths.contains(&asset.path)
                    || asset.path == openapi_path
                    || asset.path == docs_path
                    || !asset_paths.insert(asset.path.clone())
                {
                    tracing::warn!(
                        path = %asset.path,
                        "docs: skipping asset (conflicts with an existing route)"
                    );
                    continue;
                }
                let bytes = asset.bytes;
                let content_type = asset.content_type;
                router = router.route(
                    &asset.path,
                    get(move || async move { docs_asset_response(bytes, content_type) }),
                );
            }
        }

        if let Some(config) = cors {
            router = router.layer(cors_layer(config));
        }

        router
    }

    pub fn openapi_spec(&self, config: &DocsConfig) -> Value {
        build_openapi(&self.app.operation_docs(), config)
    }
}
