use std::{
    any::{Any, TypeId},
    collections::{BTreeMap, HashMap},
    error::Error as StdError,
    fmt,
    future::Future,
    marker::PhantomData,
    net::SocketAddr,
    pin::Pin,
    sync::{Arc, RwLock},
    time::Duration,
};

use async_trait::async_trait;
use axum::{
    Json, Router,
    body::{Body as AxumBody, to_bytes},
    extract::Path as AxumPath,
    http::{
        Extensions, HeaderMap, HeaderName, HeaderValue, Method, Request as HttpRequest, StatusCode,
    },
    response::{IntoResponse, Response},
    routing::{any, get},
};
use schemars::{JsonSchema, schema_for};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map as JsonMap, Value, json};
use tokio::sync::watch;
use tower_http::cors::{Any as CorsAny, CorsLayer};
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

impl IntoResponse for FrameworkError {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let mut body = self.details;
        body.insert("code".into(), Value::String(self.code));
        body.insert("message".into(), Value::String(self.message));

        let mut response = (status, Json(Value::Object(body))).into_response();
        response.headers_mut().extend(self.headers);
        response
    }
}

// ============================================================
// 2. OPERATION METADATA
// ============================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OperationKind {
    Command,
    Query,
}

impl fmt::Display for OperationKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Command => "command",
            Self::Query => "query",
        })
    }
}

#[derive(Debug, Clone)]
pub struct OperationInfo {
    pub id: String,
    pub summary: Option<String>,
    pub description: Option<String>,
    pub tags: Vec<String>,
    pub deprecated: bool,
    pub hidden: bool,
    pub kind: OperationKind,
    pub is_public: bool,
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
            kind: OperationKind::Command,
            is_public: false,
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
    cancelled: watch::Receiver<bool>,
    deadline: Option<tokio::time::Instant>,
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
        let (_tx, cancelled) = watch::channel(false);
        Self {
            request_id: Uuid::new_v4(),
            operation_id: operation_id.into(),
            method: Method::GET,
            path: String::new(),
            headers: HeaderMap::new(),
            extensions: Arc::new(RwLock::new(Extensions::new())),
            state,
            cancelled,
            deadline: None,
        }
    }

    fn with_request(
        operation_id: impl Into<String>,
        method: Method,
        path: String,
        headers: HeaderMap,
        extensions: Extensions,
        state: Arc<StateMap>,
        cancelled: watch::Receiver<bool>,
        deadline: Option<tokio::time::Instant>,
    ) -> Self {
        Self {
            request_id: Uuid::new_v4(),
            operation_id: operation_id.into(),
            method,
            path,
            headers,
            extensions: Arc::new(RwLock::new(extensions)),
            state,
            cancelled,
            deadline,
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

    /// Becomes `true` when the server begins graceful shutdown.
    pub fn cancelled(&self) -> watch::Receiver<bool> {
        self.cancelled.clone()
    }

    pub fn is_cancelled(&self) -> bool {
        *self.cancelled.borrow()
    }

    pub fn deadline(&self) -> Option<tokio::time::Instant> {
        self.deadline
    }

    pub fn remaining(&self) -> Option<Duration> {
        self.deadline
            .map(|deadline| deadline.saturating_duration_since(tokio::time::Instant::now()))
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

type BoxFuture<'a> = Pin<Box<dyn Future<Output = FrameworkResult<OperationResponse>> + Send + 'a>>;

/// Continuation: run the rest of the chain (remaining middleware + handler).
pub type Next<'a> = Box<dyn FnOnce(Context) -> BoxFuture<'a> + Send + 'a>;

/// Around-middleware. Receives the context and a `next` continuation.
/// May run code before/after `next`, inspect or replace the result, or short-circuit.
pub type Middleware =
    Arc<dyn for<'a> Fn(&'a OperationInfo, Context, Next<'a>) -> BoxFuture<'a> + Send + Sync>;

/// Back-compat alias: a before-only policy is a middleware that short-circuits on error.
pub type Policy = Middleware;

pub fn middleware<F>(f: F) -> Middleware
where
    F: for<'a> Fn(&'a OperationInfo, Context, Next<'a>) -> BoxFuture<'a> + Send + Sync + 'static,
{
    Arc::new(f)
}

/// A before-hook. Runs before the handler; returning `Err` short-circuits.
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
    let f = Arc::new(f);
    middleware(move |info, ctx, next| {
        let f = f.clone();
        Box::pin(async move {
            f(info, &ctx).await?;
            next(ctx).await
        })
    })
}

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
                        error.headers.push((HeaderName::from_static("x-request-id"), value));
                    }
                }
            }
            result
        })
    })
}

/// Logs each operation with status and elapsed time to stderr.
pub fn log_middleware() -> Middleware {
    middleware(|info, ctx, next| {
        let operation_id = info.id.clone();
        let method = ctx.method().to_string();
        let path = ctx.path().to_string();
        let request_id = ctx.request_id;
        Box::pin(async move {
            let started = tokio::time::Instant::now();
            let result = next(ctx).await;
            let elapsed_ms = started.elapsed().as_millis();
            match &result {
                Ok(response) => eprintln!(
                    "request_id={request_id} operation={operation_id} method={method} path={path} status={} elapsed_ms={elapsed_ms}",
                    response.status.as_u16()
                ),
                Err(error) => eprintln!(
                    "request_id={request_id} operation={operation_id} method={method} path={path} status={} code={} elapsed_ms={elapsed_ms}",
                    error.status, error.code
                ),
            }
            result
        })
    })
}

/// Rejects requests without an authenticated principal.
pub fn require_authenticated() -> Policy {
    policy(|_info, ctx| {
        Box::pin(async move {
            if ctx.principal().is_none() {
                return Err(FrameworkError::unauthorized("Authentication required"));
            }
            Ok(())
        })
    })
}

/// Rejects requests without a tenant.
pub fn require_tenant() -> Policy {
    policy(|_info, ctx| {
        Box::pin(async move {
            if ctx.tenant().is_none() {
                return Err(FrameworkError::bad_request("Tenant is required"));
            }
            Ok(())
        })
    })
}

// ============================================================
// 8. OPERATION DEFINITION
// ============================================================

pub struct OperationDef<O: Operation> {
    pub info: OperationInfo,
    pub http: Option<HttpConfig>,
    pub middlewares: Vec<Middleware>,
    pub responses: Vec<ResponseSpec>,
    pub security: Vec<String>,
    marker: PhantomData<fn() -> O>,
}

impl<O: Operation> OperationDef<O> {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            info: OperationInfo::new(id),
            http: None,
            middlewares: Vec::new(),
            responses: Vec::new(),
            security: Vec::new(),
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

    /// Around-middleware: can inspect/replace the result and run code after the handler.
    pub fn middleware(mut self, mw: Middleware) -> Self {
        self.middlewares.push(mw);
        self
    }

    /// Before-only hook (back-compat). Returning `Err` short-circuits.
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
        self.middlewares.push(policy(f));
        self
    }

    pub fn response(mut self, status: u16, description: impl Into<String>) -> Self {
        self.responses
            .push(ResponseSpec::new(status, description, None));
        self
    }

    pub fn response_schema<T: JsonSchema + 'static>(
        mut self,
        status: u16,
        description: impl Into<String>,
    ) -> Self {
        self.responses.push(ResponseSpec::new(
            status,
            description,
            schema_for_type::<T>(),
        ));
        self
    }

    pub fn secured_by(mut self, scheme: impl Into<String>) -> Self {
        let scheme = scheme.into();
        if !self.security.iter().any(|s| s == &scheme) {
            self.security.push(scheme);
        }
        self
    }
}

// ============================================================
// 9. TYPE-ERASED OPERATION REGISTRY
// ============================================================

#[derive(Debug, Clone, Serialize)]
pub struct OperationDoc {
    pub id: String,
    pub summary: Option<String>,
    pub description: Option<String>,
    pub tags: Vec<String>,
    pub deprecated: bool,
    pub hidden: bool,
    pub kind: OperationKind,
    pub is_public: bool,
    pub method: Option<String>,
    pub path: Option<String>,
    pub request_body_schema: Option<Value>,
    pub query_schema: Option<Value>,
    pub path_schema: Option<Value>,
    pub responses: Vec<ResponseSpec>,
    pub security: Vec<String>,
    pub input_type: &'static str,
    pub output_type: &'static str,
}

trait ErasedOperation: Send + Sync {
    fn info(&self) -> &OperationInfo;

    fn http(&self) -> Option<&HttpConfig>;

    fn doc(&self) -> OperationDoc;

    fn invoke<'a>(
        &'a self,
        ctx: Context,
        parts: RequestParts,
        global_middleware: &'a [Middleware],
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

    fn doc(&self) -> OperationDoc {
        let (request_body_schema, query_schema, path_schema) = O::Input::request_schema();
        let mut responses = O::Output::response_specs();
        responses.extend(self.definition.responses.clone());
        if responses.is_empty() {
            responses.push(ResponseSpec::new(200, "Success", None));
        }
        let mut security = self.definition.security.clone();
        if !self.definition.info.is_public && security.is_empty() {
            // Back-compat: protected ops without explicit scheme fall back to global security.
            security.push("__global__".into());
        }
        OperationDoc {
            id: self.definition.info.id.clone(),
            summary: self.definition.info.summary.clone(),
            description: self.definition.info.description.clone(),
            tags: self.definition.info.tags.clone(),
            deprecated: self.definition.info.deprecated,
            hidden: self.definition.info.hidden,
            kind: self.definition.info.kind,
            is_public: self.definition.info.is_public,
            method: self.definition.http.as_ref().map(|h| h.method.to_string()),
            path: self.definition.http.as_ref().map(|h| h.path.clone()),
            request_body_schema,
            query_schema,
            path_schema,
            responses,
            security,
            input_type: std::any::type_name::<O::Input>(),
            output_type: std::any::type_name::<O::Output>(),
        }
    }

    fn invoke<'a>(
        &'a self,
        ctx: Context,
        parts: RequestParts,
        global_middleware: &'a [Middleware],
    ) -> BoxFuture<'a> {
        let info = &self.definition.info;

        // Core handler: parse request, run handler, convert to response.
        let handler: Next<'a> = Box::new(move |ctx: Context| {
            Box::pin(async move {
                let input = O::Input::from_request(parts)?;
                let output = self.handler.handle(&ctx, input).await?;
                output.into_operation_response()
            })
        });

        // Fold middleware around the handler: global outermost, operation innermost.
        let mut next = handler;
        for mw in self.definition.middlewares.iter().rev() {
            let mw = mw.clone();
            let inner = next;
            next = Box::new(move |ctx: Context| mw(info, ctx, inner));
        }
        for mw in global_middleware.iter().rev() {
            let mw = mw.clone();
            let inner = next;
            next = Box::new(move |ctx: Context| mw(info, ctx, inner));
        }
        next(ctx)
    }
}

// ============================================================
// 10. APPLICATION REGISTRATION
// ============================================================

pub struct Application {
    operations: Vec<Arc<dyn ErasedOperation>>,
    operation_ids: HashMap<String, ()>,
    http_routes: HashMap<(HttpMethod, String), String>,
    middlewares: Vec<Middleware>,
    state: StateMap,
}

impl Application {
    pub fn new() -> Self {
        Self {
            operations: Vec::new(),
            operation_ids: HashMap::new(),
            http_routes: HashMap::new(),
            middlewares: Vec::new(),
            state: StateMap::default(),
        }
    }

    pub fn operation_docs(&self) -> Vec<OperationDoc> {
        let mut docs: Vec<OperationDoc> = self
            .operations
            .iter()
            .map(|op| op.doc())
            .filter(|doc| !doc.hidden)
            .collect();
        docs.sort_by(|a, b| a.id.cmp(&b.id));
        docs
    }

    pub fn openapi(&self, config: &DocsConfig) -> Value {
        build_openapi(&self.operation_docs(), config)
    }

    pub fn state<T: Send + Sync + 'static>(&mut self, value: T) -> &mut Self {
        self.state.insert(value);
        self
    }

    /// Global around-middleware (outermost). Can inspect/mutate the result.
    pub fn around<F>(&mut self, f: F) -> &mut Self
    where
        F: for<'a> Fn(&'a OperationInfo, Context, Next<'a>) -> BoxFuture<'a>
            + Send
            + Sync
            + 'static,
    {
        self.middlewares.push(middleware(f));
        self
    }

    /// Global before-hook (back-compat). Runs before every operation; `Err` short-circuits.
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
        self.middlewares.push(policy(f));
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
        self.register(definition, handler, OperationKind::Command, false)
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
        self.register(definition, handler, OperationKind::Query, false)
    }

    pub fn public_command<O, H>(
        &mut self,
        definition: OperationDef<O>,
        handler: H,
    ) -> FrameworkResult<&mut Self>
    where
        O: Operation,
        H: Handler<O>,
    {
        self.register(definition, handler, OperationKind::Command, true)
    }

    pub fn public_query<O, H>(
        &mut self,
        definition: OperationDef<O>,
        handler: H,
    ) -> FrameworkResult<&mut Self>
    where
        O: Operation,
        H: Handler<O>,
    {
        self.register(definition, handler, OperationKind::Query, true)
    }

    fn register<O, H>(
        &mut self,
        mut definition: OperationDef<O>,
        handler: H,
        kind: OperationKind,
        is_public: bool,
    ) -> FrameworkResult<&mut Self>
    where
        O: Operation,
        H: Handler<O>,
    {
        let id = definition.info.id.clone();
        validate_operation_id(&id)?;

        definition.info.kind = kind;
        definition.info.is_public = is_public;

        if self.operation_ids.contains_key(&id) {
            return Err(FrameworkError::conflict(
                "duplicate_operation",
                format!("Operation '{id}' is already registered"),
            ));
        }

        if let Some(http) = &definition.http {
            let route = (http.method, http.path.clone());

            if let Some(existing) = self.http_routes.get(&route) {
                return Err(FrameworkError::conflict(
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

#[derive(Debug, Clone)]
pub struct SecurityScheme {
    pub name: String,
    pub scheme: String,
    pub bearer_format: Option<String>,
    pub description: Option<String>,
}

impl SecurityScheme {
    pub fn bearer(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            scheme: "bearer".into(),
            bearer_format: None,
            description: None,
        }
    }

    pub fn bearer_format(mut self, value: impl Into<String>) -> Self {
        self.bearer_format = Some(value.into());
        self
    }

    pub fn description(mut self, value: impl Into<String>) -> Self {
        self.description = Some(value.into());
        self
    }
}

#[derive(Debug, Clone)]
pub struct DocsConfig {
    pub title: String,
    pub version: String,
    pub openapi_path: String,
    pub docs_path: String,
    pub server_url: String,
    pub security_schemes: Vec<SecurityScheme>,
    pub default_security: Option<String>,
}

impl DocsConfig {
    pub fn new(title: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            version: version.into(),
            openapi_path: "/openapi.json".into(),
            docs_path: "/docs".into(),
            server_url: "/".into(),
            security_schemes: Vec::new(),
            default_security: None,
        }
    }

    pub fn openapi_path(mut self, path: impl Into<String>) -> Self {
        self.openapi_path = path.into();
        self
    }

    pub fn docs_path(mut self, path: impl Into<String>) -> Self {
        self.docs_path = path.into();
        self
    }

    pub fn server_url(mut self, url: impl Into<String>) -> Self {
        self.server_url = url.into();
        self
    }

    pub fn security_scheme(mut self, scheme: SecurityScheme) -> Self {
        if self.default_security.is_none() {
            self.default_security = Some(scheme.name.clone());
        }
        self.security_schemes.push(scheme);
        self
    }

    pub fn bearer_auth(mut self, scheme: SecurityScheme) -> Self {
        let name = scheme.name.clone();
        self.security_schemes.retain(|s| s.name != name);
        self.security_schemes.push(scheme);
        self.default_security = Some(name);
        self
    }
}

pub struct HttpServer {
    app: Application,
    body_limit: usize,
    docs: Option<DocsConfig>,
    timeout: Option<Duration>,
    cors: bool,
}

impl HttpServer {
    pub fn new(app: Application) -> Self {
        Self {
            app,
            body_limit: 1024 * 1024,
            docs: None,
            timeout: None,
            cors: false,
        }
    }

    pub fn body_limit(mut self, bytes: usize) -> Self {
        self.body_limit = bytes;
        self
    }

    /// Per-request deadline. Exceeding it returns `504 request_timeout`.
    pub fn timeout(mut self, duration: Duration) -> Self {
        self.timeout = Some(duration);
        self
    }

    pub fn with_docs(mut self, docs: DocsConfig) -> Self {
        self.docs = Some(docs);
        self
    }

    /// Permissive CORS (any origin/method/header). Needed when the docs UI runs on another origin.
    pub fn cors_permissive(mut self) -> Self {
        self.cors = true;
        self
    }

    pub fn router(self) -> Router {
        let (_tx, cancelled) = watch::channel(false);
        self.build_router(cancelled)
    }

    /// Builds the router, then applies `layers` (e.g. CORS, compression).
    /// For TLS or custom accept, use `router()`/`router_with()` with `axum::serve`.
    pub fn router_with<F>(self, layers: F) -> Router
    where
        F: FnOnce(Router) -> Router,
    {
        layers(self.router())
    }

    fn build_router(self, cancelled: watch::Receiver<bool>) -> Router {
        let cors = self.cors;
        let docs = self.docs.clone();
        let docs_spec = docs.as_ref().map(|cfg| self.openapi_spec(cfg));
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

        let mut router = Router::new();

        let registered_paths: std::collections::HashSet<String> = routes.keys().cloned().collect();
        for (path, operations) in routes {
            let operations = Arc::new(operations);
            let global_middleware = Arc::clone(&global_middleware);
            let state = Arc::clone(&state);
            let cancelled = cancelled.clone();

            let handler = move |AxumPath(path_params): AxumPath<HashMap<String, String>>,
                                request: HttpRequest<AxumBody>| {
                let operations = Arc::clone(&operations);
                let global_middleware = Arc::clone(&global_middleware);
                let state = Arc::clone(&state);
                let cancelled = cancelled.clone();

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
                            return FrameworkError::bad_request(format!(
                                "Invalid request body: {error}"
                            ))
                            .into_response();
                        }
                    };

                    let request = RequestParts {
                        body: bytes.to_vec(),
                        query,
                        path: path_params,
                    };

                    let deadline = timeout.map(|duration| tokio::time::Instant::now() + duration);
                    let ctx = Context::with_request(
                        operation.info().id.clone(),
                        method,
                        path,
                        headers,
                        extensions,
                        Arc::clone(&state),
                        cancelled,
                        deadline,
                    );
                    let request_id = ctx.request_id;
                    let operation_id = ctx.operation_id.clone();
                    let started = tokio::time::Instant::now();
                    let invoke = operation.invoke(ctx, request, &global_middleware);

                    let result = match timeout {
                        Some(duration) => tokio::time::timeout(duration, invoke)
                            .await
                            .unwrap_or_else(|_| {
                                Err(FrameworkError::gateway_timeout(
                                    "request_timeout",
                                    "Request timed out",
                                ))
                            }),
                        None => invoke.await,
                    };

                    let mut response = match result {
                        Ok(output) => operation_response(output),
                        Err(mut error) => {
                            error.details.insert("request_id".into(), json!(request_id));
                            error.into_response()
                        }
                    };
                    with_request_id(&mut response, request_id);
                    eprintln!(
                        "request_id={} operation_id={} status={} elapsed_ms={}",
                        request_id,
                        operation_id,
                        response.status().as_u16(),
                        started.elapsed().as_millis()
                    );
                    response
                }
            };

            router = router.route(&path, any(handler));
        }

        if let (Some(cfg), Some(spec)) = (docs, docs_spec) {
            let openapi_path = cfg.openapi_path.clone();
            let docs_path = cfg.docs_path.clone();
            if registered_paths.contains(&openapi_path) {
                eprintln!(
                    "docs: skipping {} (conflicts with an existing route)",
                    openapi_path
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
                eprintln!(
                    "docs: skipping {} (conflicts with an existing route)",
                    docs_path
                );
            } else {
                let openapi_path_for_ui = openapi_path.clone();
                router = router.route(
                    &docs_path,
                    get(move || {
                        let openapi_path = openapi_path_for_ui.clone();
                        async move {
                            (
                                StatusCode::OK,
                                [("content-type", "text/html; charset=utf-8")],
                                docs_html(&openapi_path),
                            )
                        }
                    }),
                );
            }
        }

        if cors {
            router = router.layer(
                CorsLayer::new()
                    .allow_origin(CorsAny)
                    .allow_methods(CorsAny)
                    .allow_headers(CorsAny),
            );
        }

        router
    }

    /// Serves the app. For custom layers/TLS use `router()`/`router_with()` with `axum::serve`.
    pub async fn serve(self, address: SocketAddr) -> std::io::Result<()> {
        let listener = tokio::net::TcpListener::bind(address).await?;
        axum::serve(listener, self.router()).await
    }

    /// Serves until `signal` resolves, then stops accepting connections,
    /// waits for in-flight requests, and marks [`Context::is_cancelled`].
    pub async fn serve_with_shutdown<F>(self, address: SocketAddr, signal: F) -> std::io::Result<()>
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let listener = tokio::net::TcpListener::bind(address).await?;
        let (tx, cancelled) = watch::channel(false);
        let router = self.build_router(cancelled);

        axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                signal.await;
                let _ = tx.send(true);
            })
            .await
    }

    pub fn openapi_spec(&self, config: &DocsConfig) -> Value {
        build_openapi(&self.app.operation_docs(), config)
    }
}

fn schema_properties(
    schema: &Value,
) -> (BTreeMap<String, Value>, std::collections::BTreeSet<String>) {
    let props = schema
        .get("properties")
        .and_then(|v| v.as_object())
        .map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    let required = schema
        .get("required")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    (props, required)
}

fn rewrite_refs(value: &mut Value) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(r)) = map.get_mut("$ref") {
                if let Some(name) = r.strip_prefix("#/$defs/") {
                    *r = format!("#/components/schemas/{name}");
                }
            }
            for v in map.values_mut() {
                rewrite_refs(v);
            }
        }
        Value::Array(arr) => {
            for v in arr {
                rewrite_refs(v);
            }
        }
        _ => {}
    }
}

fn hoist_schema(schema: &Value, components: &mut BTreeMap<String, Value>) -> Value {
    let mut v = schema.clone();
    if let Some(obj) = v.as_object_mut() {
        if let Some(defs) = obj.remove("$defs").and_then(|d| d.as_object().cloned()) {
            for (name, mut def) in defs {
                rewrite_refs(&mut def);
                // hoist nested defs inside def
                if let Some(inner) = def.as_object_mut() {
                    if let Some(nested) = inner.remove("$defs").and_then(|d| d.as_object().cloned())
                    {
                        for (n, mut nd) in nested {
                            rewrite_refs(&mut nd);
                            components.entry(n).or_insert(nd);
                        }
                    }
                }
                components.entry(name).or_insert(def);
            }
        }
    }
    rewrite_refs(&mut v);
    v
}

fn schema_component_ref(schema: &Value, components: &mut BTreeMap<String, Value>) -> Value {
    let v = hoist_schema(schema, components);
    if let Some(name) = v.get("title").and_then(|t| t.as_str()) {
        let name = name.to_string();
        if !components.contains_key(&name) {
            components.insert(name.clone(), v);
        }
        return json!({"$ref": format!("#/components/schemas/{name}")});
    }
    v
}

fn build_openapi(docs: &[OperationDoc], config: &DocsConfig) -> Value {
    let mut paths: BTreeMap<String, BTreeMap<String, Value>> = BTreeMap::new();
    let mut components: BTreeMap<String, Value> = BTreeMap::new();
    let mut security_schemes = serde_json::Map::new();
    let mut global_security: Vec<Value> = Vec::new();

    for security in &config.security_schemes {
        let mut scheme = serde_json::Map::new();
        scheme.insert("type".into(), Value::String("http".into()));
        scheme.insert("scheme".into(), Value::String(security.scheme.clone()));
        if let Some(format) = &security.bearer_format {
            scheme.insert("bearerFormat".into(), Value::String(format.clone()));
        }
        if let Some(description) = &security.description {
            scheme.insert("description".into(), Value::String(description.clone()));
        }
        security_schemes.insert(security.name.clone(), Value::Object(scheme));
    }
    if let Some(default_name) = &config.default_security {
        let mut req = serde_json::Map::new();
        req.insert(default_name.clone(), Value::Array(Vec::new()));
        global_security.push(Value::Object(req));
    }

    components.insert(
        "FrameworkError".into(),
        json!({
            "type": "object",
            "properties": {
                "code": {"type": "string"},
                "message": {"type": "string"},
                "request_id": {"type": "string", "format": "uuid"},
                "errors": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "field": {"type": "string"},
                            "message": {"type": "string"}
                        },
                        "required": ["field", "message"]
                    }
                }
            },
            "required": ["code", "message"],
            "additionalProperties": true
        }),
    );

    for doc in docs
        .iter()
        .filter(|d| d.path.is_some() && d.method.is_some())
    {
        let path = doc.path.clone().unwrap();
        let method = doc.method.clone().unwrap().to_lowercase();
        let mut op = serde_json::Map::new();
        op.insert("operationId".into(), Value::String(doc.id.clone()));
        op.insert(
            "x-operation-kind".into(),
            Value::String(doc.kind.to_string()),
        );
        op.insert("x-public".into(), Value::Bool(doc.is_public));
        if let Some(summary) = &doc.summary {
            op.insert("summary".into(), Value::String(summary.clone()));
        }
        if let Some(description) = &doc.description {
            op.insert("description".into(), Value::String(description.clone()));
        }
        if !doc.tags.is_empty() {
            op.insert(
                "tags".into(),
                Value::Array(doc.tags.iter().cloned().map(Value::String).collect()),
            );
        }
        if doc.deprecated {
            op.insert("deprecated".into(), Value::Bool(true));
        }

        let mut params: Vec<Value> = Vec::new();
        if let Some(schema) = &doc.path_schema {
            let schema = hoist_schema(schema, &mut components);
            let (props, required) = schema_properties(&schema);
            for seg in path.split('/') {
                if let Some(name) = seg.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
                    let sch = props
                        .get(name)
                        .cloned()
                        .unwrap_or_else(|| json!({"type":"string"}));
                    params.push(json!({
                        "name": name,
                        "in": "path",
                        "required": true,
                        "schema": sch
                    }));
                }
            }
            for (name, sch) in &props {
                if !path.contains(&format!("{{{name}}}")) {
                    params.push(json!({"name": name, "in": "path", "required": required.contains(name), "schema": sch}));
                }
            }
        }
        if let Some(schema) = &doc.query_schema {
            let schema = hoist_schema(schema, &mut components);
            let (props, required) = schema_properties(&schema);
            for (name, sch) in props {
                params.push(json!({
                    "name": name,
                    "in": "query",
                    "required": required.contains(&name),
                    "schema": sch
                }));
            }
        }
        if !params.is_empty() {
            op.insert("parameters".into(), Value::Array(params));
        }

        if let Some(schema) = &doc.request_body_schema {
            let schema = schema_component_ref(schema, &mut components);
            op.insert(
                "requestBody".into(),
                json!({
                    "required": true,
                    "content": { "application/json": { "schema": schema } }
                }),
            );
        }

        let mut responses = serde_json::Map::new();
        for resp in &doc.responses {
            let mut entry = serde_json::Map::new();
            entry.insert(
                "description".into(),
                Value::String(resp.description.clone()),
            );
            if let Some(schema) = &resp.schema {
                let schema = schema_component_ref(schema, &mut components);
                entry.insert(
                    "content".into(),
                    json!({"application/json": {"schema": schema}}),
                );
            } else if resp.status >= 400 {
                entry.insert(
                    "content".into(),
                    json!({"application/json": {"schema": {"$ref": "#/components/schemas/FrameworkError"}}}),
                );
            }
            responses.insert(resp.status.to_string(), Value::Object(entry));
        }
        op.insert("responses".into(), Value::Object(responses));

        if doc.is_public {
            op.insert("security".into(), Value::Array(Vec::new()));
        } else if !doc.security.is_empty() {
            let mut reqs: Vec<Value> = Vec::new();
            for name in &doc.security {
                if name == "__global__" {
                    // use global default; omit per-op override
                    reqs.clear();
                    break;
                }
                let mut req = serde_json::Map::new();
                req.insert(name.clone(), Value::Array(Vec::new()));
                reqs.push(Value::Object(req));
            }
            if !reqs.is_empty() {
                op.insert("security".into(), Value::Array(reqs));
            }
        }

        paths
            .entry(path)
            .or_default()
            .insert(method, Value::Object(op));
    }

    let mut components_obj = serde_json::Map::new();
    components_obj.insert("schemas".into(), json!(components));
    if !security_schemes.is_empty() {
        components_obj.insert("securitySchemes".into(), Value::Object(security_schemes));
    }

    let mut spec = serde_json::Map::new();
    spec.insert("openapi".into(), Value::String("3.1.0".into()));
    spec.insert(
        "info".into(),
        json!({"title": config.title, "version": config.version}),
    );
    spec.insert("servers".into(), json!([{"url": config.server_url}]));
    spec.insert("paths".into(), json!(paths));
    spec.insert("components".into(), Value::Object(components_obj));
    if !global_security.is_empty() {
        spec.insert("security".into(), Value::Array(global_security));
    }

    Value::Object(spec)
}

pub fn render_openapi_json(docs: &[OperationDoc], config: &DocsConfig) -> String {
    serde_json::to_string_pretty(&build_openapi(docs, config)).unwrap_or_else(|_| "{}".into())
}

pub struct DocsServer {
    spec: Value,
    docs_path: String,
    openapi_path: String,
}

impl DocsServer {
    pub fn new(spec: Value) -> Self {
        Self {
            spec,
            docs_path: "/docs".into(),
            openapi_path: "/openapi.json".into(),
        }
    }

    pub fn docs_path(mut self, path: impl Into<String>) -> Self {
        self.docs_path = path.into();
        self
    }

    pub fn openapi_path(mut self, path: impl Into<String>) -> Self {
        self.openapi_path = path.into();
        self
    }

    pub fn router(self) -> Router {
        let spec = self.spec;
        let openapi_path = self.openapi_path;
        let docs_path = self.docs_path;
        let spec_for_route = spec.clone();
        let openapi_for_ui = openapi_path.clone();
        Router::new()
            .route(
                &openapi_path,
                any(move || {
                    let spec = spec_for_route.clone();
                    async move { (StatusCode::OK, Json(spec)) }
                }),
            )
            .route(
                &docs_path,
                any(move || {
                    let openapi = openapi_for_ui.clone();
                    async move {
                        (
                            StatusCode::OK,
                            [("content-type", "text/html; charset=utf-8")],
                            docs_html(&openapi),
                        )
                    }
                }),
            )
    }

    /// Serves the app. For custom layers/TLS use `router()`/`router_with()` with `axum::serve`.
    pub async fn serve(self, address: SocketAddr) -> std::io::Result<()> {
        let listener = tokio::net::TcpListener::bind(address).await?;
        axum::serve(listener, self.router()).await
    }
}

fn docs_html(openapi_path: &str) -> String {
    format!(
        r##"<!doctype html>
<html>
  <head>
    <meta charset="utf-8" />
    <title>API Docs</title>
    <meta name="viewport" content="width=device-width, initial-scale=1" />
    <style>body{{margin:0}}</style>
  </head>
  <body>
    <script id="api-reference" data-url="{openapi_path}"></script>
    <script src="https://cdn.jsdelivr.net/npm/@scalar/api-reference"></script>
    <script>
      // Scalar stores client auth state in local storage. This forwards the
      // token from the public /auth/token response into Scalar's auth store.
      const originalFetch = window.fetch.bind(window);
      window.fetch = async (...args) => {{
        const response = await originalFetch(...args);
        try {{
          const req = args[0];
          const url = typeof req === 'string' ? req : req.url;
          if (url.includes('/auth/token') && response.ok) {{
            const body = await response.clone().json();
            if (body && typeof body.token === 'string') {{
              localStorage.setItem('scalar_auth_bearerAuth', JSON.stringify({{ token: body.token }}));
              localStorage.setItem('selectedSecuritySchemes', JSON.stringify(['bearerAuth']));
            }}
          }}
        }} catch (_) {{}}
        return response;
      }};
    </script>
  </body>
</html>"##
    )
}

// ============================================================
// 12. REQUEST INPUT
// ============================================================

/// Placeholder for a request source that an operation does not read.
#[derive(Debug, Clone, Copy, Default, Deserialize, JsonSchema)]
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

fn schema_for_type<T: JsonSchema + 'static>() -> Option<Value> {
    if std::any::TypeId::of::<T>() == std::any::TypeId::of::<Empty>() {
        return None;
    }
    serde_json::to_value(schema_for!(T)).ok()
}

/// Deserializes a typed [`Request`] from its raw sources.
pub trait FromRequest: Sized {
    fn from_request(parts: RequestParts) -> FrameworkResult<Self>;
    fn request_schema() -> (Option<Value>, Option<Value>, Option<Value>) {
        (None, None, None)
    }
}

impl<B, Q, P> FromRequest for Request<B, Q, P>
where
    B: DeserializeOwned + JsonSchema + 'static,
    Q: DeserializeOwned + JsonSchema + 'static,
    P: DeserializeOwned + JsonSchema + 'static,
{
    fn from_request(parts: RequestParts) -> FrameworkResult<Self> {
        // An absent body is treated as an empty JSON object so that
        // optional/default body fields keep working on read routes.
        let body = if parts.body.is_empty() {
            serde_json::from_slice::<B>(b"{}")
        } else {
            serde_json::from_slice::<B>(&parts.body)
        }
        .map_err(|error| {
            FrameworkError::bad_request(format!("Invalid JSON body: {error}")).caused_by(error)
        })?;

        let query = serde_urlencoded::from_str::<Q>(parts.query.as_deref().unwrap_or("")).map_err(
            |error| {
                FrameworkError::bad_request(format!("Invalid query parameters: {error}"))
                    .caused_by(error)
            },
        )?;

        // Path captures arrive decoded as a map. Re-encode so the
        // urlencoded deserializer can apply the same string coercion
        // (numbers, booleans, enums) it uses for query parameters.
        let encoded_path = serde_urlencoded::to_string(&parts.path).map_err(|error| {
            FrameworkError::internal(format!("Failed to encode path parameters: {error}"))
                .caused_by(error)
        })?;
        let path = serde_urlencoded::from_str::<P>(&encoded_path).map_err(|error| {
            FrameworkError::bad_request(format!("Invalid path parameters: {error}"))
                .caused_by(error)
        })?;

        Ok(Request { body, query, path })
    }

    fn request_schema() -> (Option<Value>, Option<Value>, Option<Value>) {
        (
            schema_for_type::<B>(),
            schema_for_type::<Q>(),
            schema_for_type::<P>(),
        )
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

fn validate_operation_id(id: &str) -> FrameworkResult<()> {
    let valid = !id.is_empty()
        && !id.starts_with('.')
        && !id.ends_with('.')
        && !id.contains("..")
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'));

    if !valid {
        return Err(FrameworkError::new(
            400,
            "invalid_operation_id",
            format!(
                "Operation id '{id}' is invalid; use lowercase dot-separated segments with [a-z0-9._-]"
            ),
        ));
    }

    Ok(())
}

fn with_request_id(response: &mut Response, request_id: Uuid) {
    let value =
        HeaderValue::from_str(&request_id.to_string()).expect("request id is a valid header value");
    response.headers_mut().insert("x-request-id", value);
}

// ============================================================
// 14. PUBLIC PRELUDE
// ============================================================

pub mod prelude {
    pub use crate::{
        Accepted, Application, Body, BodyPath, BodyQuery, Context, Created, DocsConfig, DocsServer,
        Empty, FrameworkError, FrameworkResult, FromRequest, Handler, HttpMethod, HttpServer,
        IntoOperationResponse, Middleware, Next, NoContent, Operation, OperationDef, OperationDoc,
        OperationInfo, OperationKind, OperationResponse, Path, Principal, Query, QueryPath,
        Request, RequestParts, ResponseSpec, SecurityScheme, Tenant, WithHeaders, log_middleware,
        middleware, policy, request_id_middleware, require_authenticated, require_tenant,
    };
    pub use schemars::JsonSchema;
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    struct Echo;

    #[derive(Deserialize, JsonSchema)]
    struct EchoInput {}

    #[derive(Serialize, JsonSchema)]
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
        let (_tx, cancelled) = watch::channel(false);

        let ctx = Context::with_request(
            "items.get",
            Method::POST,
            "/items".to_string(),
            headers,
            Extensions::new(),
            Arc::new(StateMap::default()),
            cancelled,
            None,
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
        assert!(!ctx.is_cancelled());
    }

    #[test]
    fn context_cancellation_and_deadline() {
        let (tx, cancelled) = watch::channel(false);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        let ctx = Context::with_request(
            "items.get",
            Method::GET,
            "/".into(),
            HeaderMap::new(),
            Extensions::new(),
            Arc::new(StateMap::default()),
            cancelled,
            Some(deadline),
        );

        assert!(!ctx.is_cancelled());
        assert_eq!(ctx.deadline(), Some(deadline));
        assert!(ctx.remaining().unwrap() <= Duration::from_secs(60));

        let _ = tx.send(true);
        assert!(ctx.is_cancelled());
    }

    #[derive(Debug, Deserialize, JsonSchema)]
    struct SearchQuery {
        limit: Option<usize>,
        in_stock: Option<bool>,
    }

    #[derive(Debug, Deserialize, JsonSchema)]
    struct NumericBody {
        limit: usize,
    }

    #[derive(Debug, Deserialize, JsonSchema)]
    struct SkuQuery {
        sku: Option<String>,
    }

    #[derive(Debug, Deserialize, JsonSchema)]
    struct BodyA {
        a: i32,
    }

    #[derive(Debug, Deserialize, JsonSchema)]
    struct QueryA {
        a: Option<i32>,
    }

    #[derive(Debug, Deserialize, JsonSchema)]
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
        assert!(StdError::source(&error).is_some());
    }

    #[tokio::test]
    async fn error_response_carries_headers_details_and_source() {
        let error = FrameworkError::unauthorized("invalid token")
            .header("www-authenticate", "Bearer")
            .unwrap()
            .detail("hint", json!("use a tenant token"))
            .caused_by(std::io::Error::other("token store unavailable"));

        assert_eq!(
            StdError::source(&error).unwrap().to_string(),
            "token store unavailable"
        );

        let response = error.into_response();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(response.headers()["www-authenticate"], "Bearer");

        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["code"], "unauthorized");
        assert_eq!(body["message"], "invalid token");
        assert_eq!(body["hint"], "use a tenant token");
    }

    #[test]
    fn validation_errors_build_a_structured_422() {
        let error = FrameworkError::validation_errors([("title", "is required")]);

        assert_eq!(error.status, 422);
        assert_eq!(error.code, "validation_failed");
        assert_eq!(error.details["errors"][0]["field"], "title");
        assert_eq!(error.details["errors"][0]["message"], "is required");
    }

    #[tokio::test]
    async fn error_details_cannot_override_code_and_message() {
        let error = FrameworkError::not_found("missing")
            .detail("code", json!("spoofed"))
            .detail("message", json!("spoofed"));
        let response = error.into_response();

        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["code"], "not_found");
        assert_eq!(body["message"], "missing");
    }

    #[test]
    fn request_id_is_added_to_success_and_failure_responses() {
        let request_id = Uuid::new_v4();
        let expected = request_id.to_string();

        let mut success = operation_response(OperationResponse::new(
            StatusCode::OK,
            Some(json!({ "ok": true })),
        ));
        with_request_id(&mut success, request_id);

        let mut failure = FrameworkError::not_found("missing").into_response();
        with_request_id(&mut failure, request_id);

        assert_eq!(success.headers()["x-request-id"], expected);
        assert_eq!(failure.headers()["x-request-id"], expected);
    }

    #[derive(Serialize, JsonSchema)]
    struct DocOut {
        ok: bool,
    }

    struct DocOp;
    impl Operation for DocOp {
        type Input = Body<Empty>;
        type Output = DocOut;
    }
    struct DocHandler;
    #[async_trait]
    impl Handler<DocOp> for DocHandler {
        async fn handle(&self, _ctx: &Context, _input: Body<Empty>) -> FrameworkResult<DocOut> {
            Ok(DocOut { ok: true })
        }
    }

    #[tokio::test]
    async fn middleware_runs_around_the_handler_and_sees_the_result() {
        let calls = Arc::new(RwLock::new(Vec::new()));

        let calls_outer = calls.clone();
        let outer = middleware(move |_info, ctx, next| {
            let calls = calls_outer.clone();
            Box::pin(async move {
                calls.write().unwrap().push("global.before");
                let mut result = next(ctx).await;
                if let Ok(response) = &mut result {
                    response.status = StatusCode::ACCEPTED;
                    response
                        .headers
                        .insert("x-after", "global".parse().unwrap());
                }
                calls.write().unwrap().push("global.after");
                result
            })
        });

        let calls_inner = calls.clone();
        let inner = middleware(move |_info, ctx, next| {
            let calls = calls_inner.clone();
            Box::pin(async move {
                calls.write().unwrap().push("op.before");
                let result = next(ctx).await;
                calls.write().unwrap().push("op.after");
                result
            })
        });

        let mut app = Application::new();
        app.around(move |info, ctx, next| {
            let outer = outer.clone();
            Box::pin(async move { outer(info, ctx, next).await })
        });
        app.command(
            echo("items.echo", HttpMethod::Post, "/items").middleware(inner),
            EchoHandler,
        )
        .unwrap();

        let operation = &app.operations[0];
        let global_middleware = &app.middlewares;
        let ctx = Context::new("items.echo");
        let result = operation
            .invoke(ctx, parts(b"{}", None), global_middleware)
            .await
            .unwrap();

        assert_eq!(result.status, StatusCode::ACCEPTED);
        assert_eq!(result.headers["x-after"], "global");
        assert_eq!(
            *calls.read().unwrap(),
            ["global.before", "op.before", "op.after", "global.after"]
        );
    }

    #[test]
    fn openapi_includes_security_and_explicit_responses() {
        let mut app = Application::new();
        app.query(
            OperationDef::<DocOp>::new("items.list")
                .http(HttpMethod::Get, "/items")
                .secured_by("bearerAuth")
                .response(401, "Unauthorized")
                .response(403, "Forbidden"),
            DocHandler,
        )
        .unwrap();
        app.public_query(
            OperationDef::<DocOp>::new("health").http(HttpMethod::Get, "/health"),
            DocHandler,
        )
        .unwrap();

        let spec = app.openapi(
            &DocsConfig::new("T", "1").bearer_auth(
                SecurityScheme::bearer("bearerAuth")
                    .bearer_format("JWT")
                    .description("token"),
            ),
        );

        let schemes = &spec["components"]["securitySchemes"]["bearerAuth"];
        assert_eq!(schemes["type"], "http");
        assert_eq!(schemes["scheme"], "bearer");
        assert_eq!(schemes["bearerFormat"], "JWT");

        let op = &spec["paths"]["/items"]["get"];
        assert_eq!(op["security"][0]["bearerAuth"], json!([]));
        assert!(op["responses"].get("200").is_some());
        assert!(op["responses"].get("401").is_some());
        assert!(op["responses"].get("403").is_some());
        assert!(op["responses"].get("500").is_none()); // not hardcoded

        let public = &spec["paths"]["/health"]["get"];
        assert_eq!(public["security"], json!([]));
        assert!(public["responses"].get("400").is_none());
    }

    #[derive(Serialize, JsonSchema)]
    struct CreatedBody {
        id: u64,
    }
    struct CreatedOp;
    impl Operation for CreatedOp {
        type Input = Body<Empty>;
        type Output = Created<CreatedBody>;
    }
    struct CreatedHandler;
    #[async_trait]
    impl Handler<CreatedOp> for CreatedHandler {
        async fn handle(
            &self,
            _ctx: &Context,
            _input: Body<Empty>,
        ) -> FrameworkResult<Created<CreatedBody>> {
            Ok(Created(CreatedBody { id: 1 }))
        }
    }

    #[test]
    fn openapi_uses_typed_response_status() {
        let mut app = Application::new();
        app.command(
            OperationDef::<CreatedOp>::new("items.create").http(HttpMethod::Post, "/items"),
            CreatedHandler,
        )
        .unwrap();
        let spec = app.openapi(&DocsConfig::new("T", "1"));
        let responses = &spec["paths"]["/items"]["post"]["responses"];
        assert!(responses.get("201").is_some());
        assert!(responses.get("200").is_none());
    }
}
