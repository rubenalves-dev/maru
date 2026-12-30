use std::{collections::HashMap, future::Future, pin::Pin, sync::Arc};

use crate::{
    context::{Context, StateMap},
    error::{FrameworkError, FrameworkResult},
    middleware::{BoxFuture, Middleware, Next, middleware, policy},
    operation::input::OperationBody,
    operation::{Handler, Operation, OperationDef, OperationInfo, OperationKind},
    transports::http::{binding::HttpMethod, response::IntoOperationResponse},
};

pub(crate) mod registry;

use registry::{ErasedOperation, RegisteredOperation, validate_operation_id};

pub struct Application {
    pub(crate) operations: Vec<Arc<dyn ErasedOperation>>,
    pub(crate) operation_ids: HashMap<String, ()>,
    pub(crate) http_routes: HashMap<(HttpMethod, String), String>,
    pub(crate) middlewares: Vec<Middleware>,
    pub(crate) state: StateMap,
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

    pub fn state<T: Send + Sync + 'static>(&mut self, value: T) -> &mut Self {
        self.state.insert(value);
        self
    }

    /// Checks every `OperationDef::requires_state::<T>()` declaration against
    /// the state registered via [`Application::state`].
    ///
    /// Registration order does not matter: state may be installed before or
    /// after the operations that require it. All missing requirements are
    /// reported together. `HttpServer::router`/`serve` call this before
    /// building the router and panic on error, since a missing registration
    /// is a programmer error that would otherwise surface as a per-request
    /// `500` from `Context::state`.
    pub fn validate_state(&self) -> FrameworkResult<()> {
        let mut missing: Vec<String> = Vec::new();
        for operation in &self.operations {
            for (type_id, name) in operation.required_state() {
                if !self.state.contains(*type_id) {
                    missing.push(format!(
                        "operation '{}' requires {name}",
                        operation.info().id
                    ));
                }
            }
        }
        if missing.is_empty() {
            Ok(())
        } else {
            Err(FrameworkError::new(
                500,
                "missing_application_state",
                format!("missing application state: {}", missing.join("; ")),
            ))
        }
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

    pub fn use_middleware(&mut self, mw: Middleware) -> &mut Self {
        self.middlewares.push(mw);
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
        O::Input: OperationBody,
        O::Output: IntoOperationResponse,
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
        O::Input: OperationBody,
        O::Output: IntoOperationResponse,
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
        O::Input: OperationBody,
        O::Output: IntoOperationResponse,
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
        O::Input: OperationBody,
        O::Output: IntoOperationResponse,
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
        O::Input: OperationBody,
        O::Output: IntoOperationResponse,
    {
        let id = definition.info.id.clone();
        validate_operation_id(&id)?;

        definition.info.kind = kind;
        definition.info.is_public |= is_public;

        if self.operation_ids.contains_key(&id) {
            return Err(FrameworkError::conflict(
                "duplicate_operation",
                format!("Operation '{id}' is already registered"),
            ));
        }

        let http = definition.http_config().cloned();
        if let Some(http) = &http {
            O::Input::validate_http_binding(http.method, &http.path).map_err(|error| {
                FrameworkError::new(
                    400,
                    "invalid_operation_input",
                    format!("Operation '{id}' has invalid HTTP input: {error}"),
                )
            })?;

            let compatible = match kind {
                OperationKind::Command => matches!(
                    http.method,
                    HttpMethod::Post | HttpMethod::Put | HttpMethod::Patch | HttpMethod::Delete
                ),
                OperationKind::Query => matches!(
                    http.method,
                    HttpMethod::Get | HttpMethod::Head | HttpMethod::Options
                ),
            };
            if !compatible {
                return Err(FrameworkError::new(
                    400,
                    "invalid_operation_http",
                    format!(
                        "Operation '{id}' is a {} and cannot use HTTP method {}",
                        kind, http.method
                    ),
                ));
            }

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

        self.operations
            .push(Arc::new(RegisteredOperation::new(definition, handler)));

        Ok(self)
    }
}

impl Default for Application {
    fn default() -> Self {
        Self::new()
    }
}
