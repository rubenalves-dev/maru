use std::{
    collections::HashMap, future::Future, marker::PhantomData, net::SocketAddr, pin::Pin, sync::Arc,
};

use async_trait::async_trait;
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Path, Query as QueryParams},
    http::{Method, Request, StatusCode},
    response::{IntoResponse, Response},
    routing::any,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use uuid::Uuid;

// ============================================================
// 1. ERROR HANDLING
// ============================================================

pub type FrameworkResult<T> = Result<T, FrameworkError>;

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct FrameworkError {
    pub status: u16,
    pub code: String,
    pub message: String,
}

impl FrameworkError {
    pub fn new(status: u16, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            status,
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(400, "bad_request", message)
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

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(500, "internal_error", message)
    }
}

// ============================================================
// 2. OPERATION METADATA
// ============================================================

#[derive(Debug, Clone)]
pub struct OperationInfo {
    pub id: String,
    pub summary: Option<String>,
    pub description: Option<String>,
    pub tags: Vec<String>,
    pub deprecated: bool,
    pub hidden: bool,
}

impl OperationInfo {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            summary: None,
            description: None,
            tags: Vec::new(),
            deprecated: false,
            hidden: false,
        }
    }

    pub fn summary(mut self, value: impl Into<String>) -> Self {
        self.summary = Some(value.into());
        self
    }

    pub fn description(mut self, value: impl Into<String>) -> Self {
        self.description = Some(value.into());
        self
    }

    pub fn tag(mut self, value: impl Into<String>) -> Self {
        self.tags.push(value.into());
        self
    }

    pub fn deprecated(mut self, value: bool) -> Self {
        self.deprecated = value;
        self
    }

    pub fn hidden(mut self, value: bool) -> Self {
        self.hidden = value;
        self
    }
}

// ============================================================
// 3. HTTP CONFIGURATION
// ============================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

impl HttpMethod {
    pub fn matches(self, method: &Method) -> bool {
        match self {
            Self::Get => *method == Method::GET,
            Self::Post => *method == Method::POST,
            Self::Put => *method == Method::PUT,
            Self::Patch => *method == Method::PATCH,
            Self::Delete => *method == Method::DELETE,
        }
    }
}

#[derive(Debug, Clone)]
pub struct HttpConfig {
    pub method: HttpMethod,
    pub path: String,
}

// ============================================================
// 4. OPERATION CONTRACTS
// ============================================================

pub trait Operation: Send + Sync + 'static {
    type Input: DeserializeOwned + Send + 'static;
    type Output: Serialize + Send + 'static;
}

// ============================================================
// 5. EXECUTION CONTEXT
// ============================================================

#[derive(Debug, Clone)]
pub struct Context {
    pub request_id: Uuid,
    pub operation_id: String,
}

impl Context {
    pub fn new(operation_id: impl Into<String>) -> Self {
        Self {
            request_id: Uuid::new_v4(),
            operation_id: operation_id.into(),
        }
    }
}

// ============================================================
// 6. HANDLER CONTRACT
// ============================================================

#[async_trait]
pub trait Handler<O>: Send + Sync + 'static
where
    O: Operation,
{
    async fn handle(&self, ctx: &Context, input: O::Input) -> FrameworkResult<O::Output>;
}

// ============================================================
// 7. MIDDLEWARE / POLICIES
// ============================================================

pub type Policy = Arc<dyn Fn(&OperationInfo, &Context) -> FrameworkResult<()> + Send + Sync>;

pub fn policy<F>(f: F) -> Policy
where
    F: Fn(&OperationInfo, &Context) -> FrameworkResult<()> + Send + Sync + 'static,
{
    Arc::new(f)
}

// ============================================================
// 8. OPERATION DEFINITION
// ============================================================

pub struct OperationDef<O: Operation> {
    pub info: OperationInfo,
    pub http: Option<HttpConfig>,
    pub policies: Vec<Policy>,
    marker: PhantomData<fn() -> O>,
}

impl<O: Operation> OperationDef<O> {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            info: OperationInfo::new(id),
            http: None,
            policies: Vec::new(),
            marker: PhantomData,
        }
    }

    pub fn summary(mut self, value: impl Into<String>) -> Self {
        self.info = self.info.summary(value);
        self
    }

    pub fn description(mut self, value: impl Into<String>) -> Self {
        self.info = self.info.description(value);
        self
    }

    pub fn tag(mut self, value: impl Into<String>) -> Self {
        self.info = self.info.tag(value);
        self
    }

    pub fn deprecated(mut self, value: bool) -> Self {
        self.info = self.info.deprecated(value);
        self
    }

    pub fn hidden(mut self, value: bool) -> Self {
        self.info = self.info.hidden(value);
        self
    }

    pub fn http(mut self, method: HttpMethod, path: impl Into<String>) -> Self {
        self.http = Some(HttpConfig {
            method,
            path: path.into(),
        });
        self
    }

    pub fn policy<F>(mut self, f: F) -> Self
    where
        F: Fn(&OperationInfo, &Context) -> FrameworkResult<()> + Send + Sync + 'static,
    {
        self.policies.push(Arc::new(f));
        self
    }
}

// ============================================================
// 9. TYPE-ERASED OPERATION REGISTRY
// ============================================================

type BoxFuture<'a> = Pin<Box<dyn Future<Output = FrameworkResult<Value>> + Send + 'a>>;

trait ErasedOperation: Send + Sync {
    fn info(&self) -> &OperationInfo;

    fn http(&self) -> Option<&HttpConfig>;

    fn invoke<'a>(
        &'a self,
        ctx: Context,
        input: Value,
        global_policies: &'a [Policy],
    ) -> BoxFuture<'a>;
}

struct RegisteredOperation<O, H>
where
    O: Operation,
    H: Handler<O>,
{
    definition: OperationDef<O>,
    handler: H,
}

impl<O, H> ErasedOperation for RegisteredOperation<O, H>
where
    O: Operation,
    H: Handler<O>,
{
    fn info(&self) -> &OperationInfo {
        &self.definition.info
    }

    fn http(&self) -> Option<&HttpConfig> {
        self.definition.http.as_ref()
    }

    fn invoke<'a>(
        &'a self,
        ctx: Context,
        input: Value,
        global_policies: &'a [Policy],
    ) -> BoxFuture<'a> {
        Box::pin(async move {
            // Global middleware first.
            for middleware in global_policies {
                middleware(&self.definition.info, &ctx)?;
            }

            // Operation-specific middleware.
            for middleware in &self.definition.policies {
                middleware(&self.definition.info, &ctx)?;
            }

            // Deserialize operation input.
            let input: O::Input = serde_json::from_value(input).map_err(|error| {
                FrameworkError::bad_request(format!("Invalid operation input: {error}"))
            })?;

            // Execute strongly typed handler.
            let output = self.handler.handle(&ctx, input).await?;

            // Serialize output for runtime dispatch.
            serde_json::to_value(output).map_err(|error| {
                FrameworkError::internal(format!("Failed to serialize operation output: {error}"))
            })
        })
    }
}

// ============================================================
// 10. APPLICATION REGISTRATION
// ============================================================

pub struct Application {
    operations: Vec<Arc<dyn ErasedOperation>>,
    operation_ids: HashMap<String, ()>,
    policies: Vec<Policy>,
}

impl Application {
    pub fn new() -> Self {
        Self {
            operations: Vec::new(),
            operation_ids: HashMap::new(),
            policies: Vec::new(),
        }
    }

    pub fn middleware<F>(&mut self, f: F) -> &mut Self
    where
        F: Fn(&OperationInfo, &Context) -> FrameworkResult<()> + Send + Sync + 'static,
    {
        self.policies.push(Arc::new(f));
        self
    }

    pub fn command<O, H>(
        &mut self,
        definition: OperationDef<O>,
        handler: H,
    ) -> FrameworkResult<&mut Self>
    where
        O: Operation,
        H: Handler<O>,
    {
        self.register(definition, handler)
    }

    pub fn query<O, H>(
        &mut self,
        definition: OperationDef<O>,
        handler: H,
    ) -> FrameworkResult<&mut Self>
    where
        O: Operation,
        H: Handler<O>,
    {
        self.register(definition, handler)
    }

    fn register<O, H>(
        &mut self,
        definition: OperationDef<O>,
        handler: H,
    ) -> FrameworkResult<&mut Self>
    where
        O: Operation,
        H: Handler<O>,
    {
        let id = definition.info.id.clone();

        if self.operation_ids.contains_key(&id) {
            return Err(FrameworkError::new(
                409,
                "duplicate_operation",
                format!("Operation '{id}' is already registered"),
            ));
        }

        self.operation_ids.insert(id, ());

        self.operations.push(Arc::new(RegisteredOperation::<O, H> {
            definition,
            handler,
        }));

        Ok(self)
    }
}

impl Default for Application {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================
// 11. HTTP SERVER
// ============================================================

pub struct HttpServer {
    app: Application,
    body_limit: usize,
}

impl HttpServer {
    pub fn new(app: Application) -> Self {
        Self {
            app,
            body_limit: 1024 * 1024,
        }
    }

    pub fn body_limit(mut self, bytes: usize) -> Self {
        self.body_limit = bytes;
        self
    }

    pub fn router(self) -> Router {
        let mut routes: HashMap<String, Vec<Arc<dyn ErasedOperation>>> = HashMap::new();

        // Only operations exposed through HTTP are registered.
        for operation in self.app.operations {
            if let Some(http) = operation.http() {
                routes.entry(http.path.clone()).or_default().push(operation);
            }
        }

        let global_policies = Arc::new(self.app.policies);
        let body_limit = self.body_limit;

        let mut router = Router::new();

        for (path, operations) in routes {
            let operations = Arc::new(operations);
            let global_policies = Arc::clone(&global_policies);

            let handler = move |Path(path_params): Path<HashMap<String, String>>,
                                QueryParams(query_params): QueryParams<HashMap<String, String>>,
                                request: Request<Body>| {
                let operations = Arc::clone(&operations);
                let global_policies = Arc::clone(&global_policies);

                async move {
                    let method = request.method().clone();
                    let (_, body) = request.into_parts();

                    // Resolve the operation by HTTP method.
                    let operation = operations.iter().find(|operation| {
                        operation
                            .http()
                            .is_some_and(|config| config.method.matches(&method))
                    });

                    let Some(operation) = operation else {
                        return (
                            StatusCode::METHOD_NOT_ALLOWED,
                            Json(json!({
                                "code": "method_not_allowed",
                                "message": "Method not allowed"
                            })),
                        )
                            .into_response();
                    };

                    // Read request body.
                    let bytes = match to_bytes(body, body_limit).await {
                        Ok(bytes) => bytes,
                        Err(error) => {
                            return error_response(FrameworkError::bad_request(format!(
                                "Invalid request body: {error}"
                            )));
                        }
                    };

                    // Combine body, query and path parameters.
                    // Precedence: body < query < path.
                    let mut input = Map::new();

                    if !bytes.is_empty() {
                        let body_value: Value = match serde_json::from_slice(&bytes) {
                            Ok(value) => value,
                            Err(error) => {
                                return error_response(FrameworkError::bad_request(format!(
                                    "Invalid JSON: {error}"
                                )));
                            }
                        };

                        match body_value {
                            Value::Object(object) => {
                                input.extend(object);
                            }
                            _ => {
                                return error_response(FrameworkError::bad_request(
                                    "Request body must be a JSON object",
                                ));
                            }
                        }
                    }

                    for (key, value) in query_params {
                        input.insert(key, Value::String(value));
                    }

                    for (key, value) in path_params {
                        input.insert(key, Value::String(value));
                    }

                    let operation_id = operation.info().id.clone();
                    let ctx = Context::new(operation_id);

                    match operation
                        .invoke(ctx, Value::Object(input), &global_policies)
                        .await
                    {
                        Ok(output) => (StatusCode::OK, Json(output)).into_response(),
                        Err(error) => error_response(error),
                    }
                }
            };

            router = router.route(&path, any(handler));
        }

        router
    }

    pub async fn serve(self, address: SocketAddr) -> std::io::Result<()> {
        let listener = tokio::net::TcpListener::bind(address).await?;

        axum::serve(listener, self.router()).await
    }
}

// ============================================================
// 12. HTTP ERROR RESPONSE
// ============================================================

fn error_response(error: FrameworkError) -> Response {
    let status = StatusCode::from_u16(error.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);

    (
        status,
        Json(json!({
            "code": error.code,
            "message": error.message
        })),
    )
        .into_response()
}

// ============================================================
// 13. PUBLIC PRELUDE
// ============================================================

pub mod prelude {
    pub use crate::{
        Application, Context, FrameworkError, FrameworkResult, Handler, HttpMethod, HttpServer,
        Operation, OperationDef, OperationInfo, policy,
    };
}
