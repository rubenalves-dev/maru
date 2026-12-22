use std::{any::TypeId, sync::Arc};

use axum::http::{Extensions, HeaderMap, HeaderName, HeaderValue, Method};
use uuid::Uuid;

use super::{CancellationToken, Context, Principal, StateMap, Tenant};

pub struct ContextBuilder {
    request_id: Uuid,
    operation_id: String,
    method: Method,
    path: String,
    query: Option<String>,
    headers: HeaderMap,
    extensions: Extensions,
    state: StateMap,
    required_state: Vec<(TypeId, &'static str)>,
    deadline: Option<tokio::time::Instant>,
}

impl ContextBuilder {
    pub fn new(operation_id: impl Into<String>) -> Self {
        Self {
            request_id: Uuid::new_v4(),
            operation_id: operation_id.into(),
            method: Method::GET,
            path: String::new(),
            query: None,
            headers: HeaderMap::new(),
            extensions: Extensions::new(),
            state: StateMap::default(),
            required_state: Vec::new(),
            deadline: None,
        }
    }

    pub fn request_id(mut self, request_id: Uuid) -> Self {
        self.request_id = request_id;
        self
    }

    pub fn method(mut self, method: Method) -> Self {
        self.method = method;
        self
    }

    pub fn path(mut self, path: impl Into<String>) -> Self {
        self.path = path.into();
        self
    }

    pub fn query(mut self, query: impl Into<String>) -> Self {
        self.query = Some(query.into());
        self
    }

    pub fn header(mut self, name: impl AsRef<str>, value: impl AsRef<str>) -> Self {
        let name: HeaderName = name.as_ref().parse().expect("invalid header name");
        let value = HeaderValue::from_str(value.as_ref()).expect("invalid header value");
        self.headers.insert(name, value);
        self
    }

    pub fn extension<T: Clone + Send + Sync + 'static>(mut self, value: T) -> Self {
        self.extensions.insert(value);
        self
    }

    pub fn state<T: Send + Sync + 'static>(mut self, value: T) -> Self {
        self.state.insert(value);
        self.required_state
            .push((TypeId::of::<T>(), std::any::type_name::<T>()));
        self
    }

    /// Declares that state of type `T` must be present in the built context.
    ///
    /// Unlike [`ContextBuilder::state`], this does not insert a value; use it
    /// together with `state(...)` for the type (in any order) or `build()`
    /// panics naming the missing type.
    pub fn require_state<T: Send + Sync + 'static>(mut self) -> Self {
        self.required_state
            .push((TypeId::of::<T>(), std::any::type_name::<T>()));
        self
    }

    pub fn principal(self, principal: Principal) -> Self {
        self.extension(principal)
    }

    pub fn tenant(self, tenant: Tenant) -> Self {
        self.extension(tenant)
    }

    pub fn deadline(mut self, deadline: tokio::time::Instant) -> Self {
        self.deadline = Some(deadline);
        self
    }

    pub fn build(self) -> Context {
        for (tid, name) in &self.required_state {
            if !self.state.contains(*tid) {
                panic!("missing required state type: {name}");
            }
        }
        let token = CancellationToken::new();
        Context::with_request(
            self.request_id,
            self.operation_id,
            self.method,
            self.path,
            self.query,
            self.headers,
            self.extensions,
            Arc::new(self.state),
            token,
            self.deadline,
        )
    }
}
