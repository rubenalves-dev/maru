use std::{
    any::{Any, TypeId},
    collections::HashMap,
    fmt,
    future::Future,
    marker::PhantomData,
    net::SocketAddr,
    pin::Pin,
    sync::{Arc, RwLock},
};

use async_trait::async_trait;
use axum::{
    Json, Router,
    body::{Body as AxumBody, to_bytes},
    extract::Path as AxumPath,
    http::{Extensions, HeaderMap, Method, Request as HttpRequest, StatusCode},
    response::{IntoResponse, Response},
    routing::any,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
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

impl fmt::Display for HttpMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
        })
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
    type Input: FromRequest + Send + 'static;
    type Output: IntoOperationResponse + Send + 'static;
}

#[derive(Debug, Clone)]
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
}

pub trait IntoOperationResponse {
    fn into_operation_response(self) -> FrameworkResult<OperationResponse>;
}

impl<T: Serialize> IntoOperationResponse for T {
    fn into_operation_response(self) -> FrameworkResult<OperationResponse> {
        let body = serde_json::to_value(self).map_err(|error| {
            FrameworkError::internal(format!("Failed to serialize operation output: {error}"))
        })?;
        Ok(OperationResponse::new(StatusCode::OK, Some(body)))
    }
}

#[derive(Debug, Clone)]
pub struct Created<T>(pub T);

impl<T: Serialize> IntoOperationResponse for Created<T> {
    fn into_operation_response(self) -> FrameworkResult<OperationResponse> {
        let mut response = self.0.into_operation_response()?;
        response.status = StatusCode::CREATED;
        Ok(response)
    }
}

#[derive(Debug, Clone)]
pub struct Accepted<T>(pub T);

impl<T: Serialize> IntoOperationResponse for Accepted<T> {
    fn into_operation_response(self) -> FrameworkResult<OperationResponse> {
        let mut response = self.0.into_operation_response()?;
        response.status = StatusCode::ACCEPTED;
        Ok(response)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct NoContent;

impl IntoOperationResponse for NoContent {
    fn into_operation_response(self) -> FrameworkResult<OperationResponse> {
        Ok(OperationResponse::new(StatusCode::NO_CONTENT, None))
    }
}

#[derive(Debug, Clone)]
pub struct WithStatus<T>(pub StatusCode, pub T);

impl<T: Serialize> IntoOperationResponse for WithStatus<T> {
    fn into_operation_response(self) -> FrameworkResult<OperationResponse> {
        let mut response = self.1.into_operation_response()?;
        response.status = self.0;
        Ok(response)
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
}

impl<R: IntoOperationResponse> IntoOperationResponse for WithHeaders<R> {
    fn into_operation_response(self) -> FrameworkResult<OperationResponse> {
        let mut response = self.inner.into_operation_response()?;
        for (name, value) in self.headers {
            let name: axum::http::header::HeaderName = name.parse().map_err(|error| {
                FrameworkError::internal(format!("Invalid response header name: {error}"))
            })?;
            let value = axum::http::HeaderValue::from_str(&value).map_err(|error| {
                FrameworkError::internal(format!("Invalid response header value: {error}"))
            })?;
            response.headers.insert(name, value);
        }
        Ok(response)
    }
}

// ============================================================
// 5. EXECUTION CONTEXT
// ============================================================

#[derive(Default)]
struct StateMap {
    values: HashMap<TypeId, Box<dyn Any + Send + Sync>>,
}

impl StateMap {
    fn insert<T: Send + Sync + 'static>(&mut self, value: T) {
        self.values.insert(TypeId::of::<T>(), Box::new(value));
    }

    fn get<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.values.get(&TypeId::of::<T>())?.downcast_ref::<T>()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Principal(String);

impl Principal {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Principal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Tenant(String);

impl Tenant {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Tenant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone)]
pub struct Context {
    pub request_id: Uuid,
    pub operation_id: String,
    pub method: Method,
    pub path: String,
    headers: HeaderMap,
    extensions: Arc<RwLock<Extensions>>,
    state: Arc<StateMap>,
}

impl fmt::Debug for Context {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Context")
            .field("request_id", &self.request_id)
            .field("operation_id", &self.operation_id)
            .field("method", &self.method)
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl Context {
    pub fn new(operation_id: impl Into<String>) -> Self {
        Self::with_state_map(operation_id, Arc::new(StateMap::default()))
    }

    fn with_state_map(operation_id: impl Into<String>, state: Arc<StateMap>) -> Self {
        Self {
            request_id: Uuid::new_v4(),
            operation_id: operation_id.into(),
            method: Method::GET,
            path: String::new(),
            headers: HeaderMap::new(),
            extensions: Arc::new(RwLock::new(Extensions::new())),
            state,
        }
    }

    fn with_request(
        operation_id: impl Into<String>,
        method: Method,
        path: String,
        headers: HeaderMap,
        extensions: Extensions,
        state: Arc<StateMap>,
    ) -> Self {
        Self {
            request_id: Uuid::new_v4(),
            operation_id: operation_id.into(),
            method,
            path,
            headers,
            extensions: Arc::new(RwLock::new(extensions)),
            state,
        }
    }

    pub fn method(&self) -> &Method {
        &self.method
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    pub fn header(&self, name: impl AsRef<str>) -> Option<&str> {
        self.headers
            .get(name.as_ref())
            .and_then(|value| value.to_str().ok())
    }

    pub fn extension<T: Clone + Send + Sync + 'static>(&self) -> Option<T> {
        self.extensions
            .read()
            .unwrap_or_else(|poison| poison.into_inner())
            .get::<T>()
            .cloned()
    }

    pub fn insert_extension<T: Clone + Send + Sync + 'static>(&self, value: T) {
        self.extensions
            .write()
            .unwrap_or_else(|poison| poison.into_inner())
            .insert(value);
    }

    pub fn with_extension<T: Clone + Send + Sync + 'static>(self, value: T) -> Self {
        self.insert_extension(value);
        self
    }

    pub fn principal(&self) -> Option<Principal> {
        self.extension::<Principal>()
    }

    pub fn set_principal(&self, principal: Principal) {
        self.insert_extension(principal);
    }

    pub fn tenant(&self) -> Option<Tenant> {
        self.extension::<Tenant>()
    }

    pub fn set_tenant(&self, tenant: Tenant) {
        self.insert_extension(tenant);
    }

    pub fn state<T: Send + Sync + 'static>(&self) -> FrameworkResult<&T> {
        self.state.get::<T>().ok_or_else(|| {
            FrameworkError::internal(format!(
                "application state is missing: {}",
                std::any::type_name::<T>()
            ))
        })
    }

    pub fn with_state<T: Send + Sync + 'static>(mut self, value: T) -> Self {
        Arc::get_mut(&mut self.state)
            .expect("context state is already shared")
            .insert(value);
        self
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

pub type Policy = Arc<
    dyn for<'a> Fn(
            &'a OperationInfo,
            &'a Context,
        ) -> Pin<Box<dyn Future<Output = FrameworkResult<()>> + Send + 'a>>
        + Send
        + Sync,
>;

pub fn policy<F>(f: F) -> Policy
where
    F: for<'a> Fn(
            &'a OperationInfo,
            &'a Context,
        ) -> Pin<Box<dyn Future<Output = FrameworkResult<()>> + Send + 'a>>
        + Send
        + Sync
        + 'static,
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
        F: for<'a> Fn(
                &'a OperationInfo,
                &'a Context,
            )
                -> Pin<Box<dyn Future<Output = FrameworkResult<()>> + Send + 'a>>
            + Send
            + Sync
            + 'static,
    {
        self.policies.push(policy(f));
        self
    }
}

// ============================================================
// 9. TYPE-ERASED OPERATION REGISTRY
// ============================================================

type BoxFuture<'a> = Pin<Box<dyn Future<Output = FrameworkResult<OperationResponse>> + Send + 'a>>;

trait ErasedOperation: Send + Sync {
    fn info(&self) -> &OperationInfo;

    fn http(&self) -> Option<&HttpConfig>;

    fn invoke<'a>(
        &'a self,
        ctx: Context,
        parts: RequestParts,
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
        parts: RequestParts,
        global_policies: &'a [Policy],
    ) -> BoxFuture<'a> {
        Box::pin(async move {
            // Global middleware first.
            for middleware in global_policies {
                middleware(&self.definition.info, &ctx).await?;
            }

            // Operation-specific middleware.
            for middleware in &self.definition.policies {
                middleware(&self.definition.info, &ctx).await?;
            }

            // Deserialize each request source into its typed slot.
            let input = O::Input::from_request(parts)?;

            // Execute strongly typed handler.
            let output = self.handler.handle(&ctx, input).await?;

            output.into_operation_response()
        })
    }
}

// ============================================================
// 10. APPLICATION REGISTRATION
// ============================================================

pub struct Application {
    operations: Vec<Arc<dyn ErasedOperation>>,
    operation_ids: HashMap<String, ()>,
    http_routes: HashMap<(HttpMethod, String), String>,
    policies: Vec<Policy>,
    state: StateMap,
}

impl Application {
    pub fn new() -> Self {
        Self {
            operations: Vec::new(),
            operation_ids: HashMap::new(),
            http_routes: HashMap::new(),
            policies: Vec::new(),
            state: StateMap::default(),
        }
    }

    pub fn state<T: Send + Sync + 'static>(&mut self, value: T) -> &mut Self {
        self.state.insert(value);
        self
    }

    pub fn middleware<F>(&mut self, f: F) -> &mut Self
    where
        F: for<'a> Fn(
                &'a OperationInfo,
                &'a Context,
            )
                -> Pin<Box<dyn Future<Output = FrameworkResult<()>> + Send + 'a>>
            + Send
            + Sync
            + 'static,
    {
        self.policies.push(policy(f));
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

        if let Some(http) = &definition.http {
            let route = (http.method, http.path.clone());

            if let Some(existing) = self.http_routes.get(&route) {
                return Err(FrameworkError::new(
                    409,
                    "route_collision",
                    format!(
                        "HTTP route {} {} is already registered by operation '{existing}'",
                        http.method, http.path
                    ),
                ));
            }

            self.http_routes.insert(route, id.clone());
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
        let state = Arc::new(self.app.state);
        let body_limit = self.body_limit;

        let mut router = Router::new();

        for (path, operations) in routes {
            let operations = Arc::new(operations);
            let global_policies = Arc::clone(&global_policies);
            let state = Arc::clone(&state);

            let handler = move |AxumPath(path_params): AxumPath<HashMap<String, String>>,
                                request: HttpRequest<AxumBody>| {
                let operations = Arc::clone(&operations);
                let global_policies = Arc::clone(&global_policies);
                let state = Arc::clone(&state);

                async move {
                    let (parts, body) = request.into_parts();
                    let path = parts.uri.path().to_string();
                    let query = parts.uri.query().map(str::to_owned);
                    let method = parts.method;
                    let headers = parts.headers;
                    let extensions = parts.extensions;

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

                    let request = RequestParts {
                        body: bytes.to_vec(),
                        query,
                        path: path_params,
                    };

                    let operation_id = operation.info().id.clone();
                    let ctx = Context::with_request(
                        operation_id,
                        method,
                        path,
                        headers,
                        extensions,
                        Arc::clone(&state),
                    );

                    match operation.invoke(ctx, request, &global_policies).await {
                        Ok(output) => operation_response(output),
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
// 12. REQUEST INPUT
// ============================================================

/// Placeholder for a request source that an operation does not read.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
pub struct Empty {}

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
}

/// Deserializes a typed [`Request`] from its raw sources.
pub trait FromRequest: Sized {
    fn from_request(parts: RequestParts) -> FrameworkResult<Self>;
}

impl<B, Q, P> FromRequest for Request<B, Q, P>
where
    B: DeserializeOwned,
    Q: DeserializeOwned,
    P: DeserializeOwned,
{
    fn from_request(parts: RequestParts) -> FrameworkResult<Self> {
        // An absent body is treated as an empty JSON object so that
        // optional/default body fields keep working on read routes.
        let body = if parts.body.is_empty() {
            serde_json::from_slice::<B>(b"{}")
        } else {
            serde_json::from_slice::<B>(&parts.body)
        }
        .map_err(|error| FrameworkError::bad_request(format!("Invalid JSON body: {error}")))?;

        let query = serde_urlencoded::from_str::<Q>(parts.query.as_deref().unwrap_or("")).map_err(
            |error| FrameworkError::bad_request(format!("Invalid query parameters: {error}")),
        )?;

        // Path captures arrive decoded as a map. Re-encode so the
        // urlencoded deserializer can apply the same string coercion
        // (numbers, booleans, enums) it uses for query parameters.
        let encoded_path = serde_urlencoded::to_string(&parts.path).map_err(|error| {
            FrameworkError::internal(format!("Failed to encode path parameters: {error}"))
        })?;
        let path = serde_urlencoded::from_str::<P>(&encoded_path).map_err(|error| {
            FrameworkError::bad_request(format!("Invalid path parameters: {error}"))
        })?;

        Ok(Request { body, query, path })
    }
}

// ============================================================
// 13. HTTP ERROR RESPONSE
// ============================================================

fn operation_response(response: OperationResponse) -> Response {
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
// 14. PUBLIC PRELUDE
// ============================================================

pub mod prelude {
    pub use crate::{
        Accepted, Application, Body, BodyPath, BodyQuery, Context, Created, Empty, FrameworkError,
        FrameworkResult, FromRequest, Handler, HttpMethod, HttpServer, IntoOperationResponse,
        NoContent, Operation, OperationDef, OperationInfo, OperationResponse, Path, Principal,
        Query, QueryPath, Request, RequestParts, Tenant, WithHeaders, WithStatus, policy,
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    struct Echo;

    #[derive(Deserialize)]
    struct EchoInput {}

    #[derive(Serialize)]
    struct EchoOutput {}

    impl Operation for Echo {
        type Input = Body<EchoInput>;
        type Output = EchoOutput;
    }

    struct EchoHandler;

    #[async_trait]
    impl Handler<Echo> for EchoHandler {
        async fn handle(
            &self,
            _ctx: &Context,
            _input: Body<EchoInput>,
        ) -> FrameworkResult<EchoOutput> {
            Ok(EchoOutput {})
        }
    }

    fn echo(id: &str, method: HttpMethod, path: &str) -> OperationDef<Echo> {
        OperationDef::new(id).http(method, path)
    }

    #[test]
    fn duplicate_path_and_method_is_rejected() {
        let mut app = Application::new();

        app.command(echo("items.get", HttpMethod::Get, "/items"), EchoHandler)
            .unwrap();

        let error = app
            .command(echo("items.other", HttpMethod::Get, "/items"), EchoHandler)
            .err()
            .unwrap();

        assert_eq!(error.status, 409);
        assert_eq!(error.code, "route_collision");

        // The same path with another method is a different route.
        app.command(
            echo("items.create", HttpMethod::Post, "/items"),
            EchoHandler,
        )
        .unwrap();
    }

    #[test]
    fn context_exposes_request_data_and_identity() {
        let mut headers = HeaderMap::new();
        headers.insert("authorization", "Bearer token".parse().unwrap());

        let ctx = Context::with_request(
            "items.get",
            Method::POST,
            "/items".to_string(),
            headers,
            Extensions::new(),
            Arc::new(StateMap::default()),
        );

        assert_eq!(ctx.method(), &Method::POST);
        assert_eq!(ctx.path(), "/items");
        assert_eq!(ctx.header("authorization"), Some("Bearer token"));

        ctx.set_principal(Principal::new("user-1"));
        ctx.set_tenant(Tenant::new("acme"));
        ctx.insert_extension(42u64);

        assert_eq!(ctx.principal().unwrap().as_str(), "user-1");
        assert_eq!(ctx.tenant().unwrap().as_str(), "acme");
        assert_eq!(ctx.extension::<u64>(), Some(42));
    }

    #[derive(Debug, Deserialize)]
    struct SearchQuery {
        limit: Option<usize>,
        in_stock: Option<bool>,
    }

    #[derive(Debug, Deserialize)]
    struct NumericBody {
        limit: usize,
    }

    #[derive(Debug, Deserialize)]
    struct SkuQuery {
        sku: Option<String>,
    }

    #[derive(Debug, Deserialize)]
    struct BodyA {
        a: i32,
    }

    #[derive(Debug, Deserialize)]
    struct QueryA {
        a: Option<i32>,
    }

    #[derive(Debug, Deserialize)]
    struct IdPath {
        id: usize,
    }

    fn parts(body: &[u8], query: Option<&str>) -> RequestParts {
        RequestParts {
            body: body.to_vec(),
            query: query.map(str::to_owned),
            path: HashMap::new(),
        }
    }

    #[test]
    fn query_values_are_coerced_to_numbers_and_booleans() {
        let request =
            Request::<Empty, SearchQuery>::from_request(parts(b"", Some("limit=5&in_stock=true")))
                .unwrap();

        assert_eq!(request.query.limit, Some(5));
        assert_eq!(request.query.in_stock, Some(true));
    }

    #[test]
    fn numeric_looking_strings_stay_strings() {
        let request =
            Request::<Empty, SkuQuery>::from_request(parts(b"", Some("sku=12345"))).unwrap();

        assert_eq!(request.query.sku.as_deref(), Some("12345"));
    }

    #[test]
    fn body_numbers_still_work() {
        let request = Request::<NumericBody>::from_request(parts(br#"{"limit":5}"#, None)).unwrap();

        assert_eq!(request.body.limit, 5);
    }

    #[test]
    fn query_cannot_override_a_body_field() {
        let request =
            Request::<BodyA, QueryA>::from_request(parts(br#"{"a":1}"#, Some("a=9"))).unwrap();

        assert_eq!(request.body.a, 1);
        assert_eq!(request.query.a, Some(9));
    }

    #[test]
    fn path_values_are_typed() {
        let mut path = HashMap::new();
        path.insert("id".to_string(), "7".to_string());

        let request = Request::<Empty, Empty, IdPath>::from_request(RequestParts {
            body: Vec::new(),
            query: None,
            path,
        })
        .unwrap();

        assert_eq!(request.path.id, 7);
    }

    #[test]
    fn non_object_bodies_are_accepted() {
        let request = Request::<Vec<i32>>::from_request(parts(b"[1,2,3]", None)).unwrap();
        assert_eq!(request.body, vec![1, 2, 3]);
    }

    #[test]
    fn empty_body_satisfies_an_empty_body_type() {
        let request = Request::<Empty, Empty, Empty>::from_request(parts(b"", None)).unwrap();
        let _ = request;
    }

    #[test]
    fn invalid_query_is_a_bad_request() {
        let error =
            Request::<Empty, SearchQuery>::from_request(parts(b"", Some("limit=abc"))).unwrap_err();

        assert_eq!(error.status, 400);
    }
}
