mod builder;
mod cancellation;
mod identity;
mod state;

pub use builder::ContextBuilder;
pub use cancellation::CancellationToken;
pub(crate) use cancellation::wait_cancelled;
pub use identity::{AuthClaims, ClientIp, HasRole, Principal, Tenant};
pub(crate) use state::StateMap;

use std::{
    fmt,
    sync::{Arc, RwLock},
    time::Duration,
};

use axum::http::{Extensions, HeaderMap, Method};
use uuid::Uuid;

use crate::error::{FrameworkError, FrameworkResult};

#[derive(Clone)]
pub struct Context {
    pub request_id: Uuid,
    pub operation_id: String,
    pub method: Method,
    pub path: String,
    pub(crate) query: Option<String>,
    pub(crate) headers: HeaderMap,
    pub(crate) extensions: Arc<RwLock<Extensions>>,
    pub(crate) state: Arc<StateMap>,
    pub(crate) token: CancellationToken,
    pub(crate) deadline: Option<tokio::time::Instant>,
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

    pub fn builder(operation_id: impl Into<String>) -> ContextBuilder {
        ContextBuilder::new(operation_id)
    }

    fn with_state_map(operation_id: impl Into<String>, state: Arc<StateMap>) -> Self {
        Self {
            request_id: Uuid::new_v4(),
            operation_id: operation_id.into(),
            method: Method::GET,
            path: String::new(),
            query: None,
            headers: HeaderMap::new(),
            extensions: Arc::new(RwLock::new(Extensions::new())),
            state,
            token: CancellationToken::new(),
            deadline: None,
        }
    }

    pub fn method(&self) -> &Method {
        &self.method
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn query(&self) -> Option<&str> {
        self.query.as_deref()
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

    /// The authenticated principal, or `401` if none is present.
    ///
    /// Result-returning counterpart of [`Context::principal`], for handlers
    /// that cannot proceed without an identity.
    pub fn require_principal(&self) -> FrameworkResult<Principal> {
        self.principal()
            .ok_or_else(|| FrameworkError::unauthorized("authentication required"))
    }

    /// The tenant, or `401` if none is present.
    ///
    /// Result-returning counterpart of [`Context::tenant`], for handlers
    /// that cannot proceed without a tenant. Uses the same `401` as
    /// [`Context::require_principal`]: a missing tenant normally means the
    /// authenticated claims carried none, which the client cannot fix by
    /// changing the request payload.
    pub fn require_tenant(&self) -> FrameworkResult<Tenant> {
        self.tenant()
            .ok_or_else(|| FrameworkError::unauthorized("tenant is missing"))
    }

    /// The typed claims inserted by `bearer_auth` (or manually in tests),
    /// or `401` if no claims of type `C` are present.
    ///
    /// This is the `FrameworkResult`-returning counterpart of
    /// [`Context::extension`], so handlers do not repeat the
    /// missing-claims error mapping.
    pub fn claims<C: Clone + Send + Sync + 'static>(&self) -> FrameworkResult<C> {
        self.extension::<C>()
            .ok_or_else(|| FrameworkError::unauthorized("authentication required"))
    }

    /// Checks that the caller's claims ([`Context::claims`]) carry a role
    /// of at least `minimum`: missing claims yield `401`, a lower role
    /// yields `403`.
    pub fn require_role<C: HasRole>(&self, minimum: C::Role) -> FrameworkResult<()> {
        let claims = self.claims::<C>()?;
        if claims.role() < minimum {
            return Err(FrameworkError::forbidden(format!(
                "requires {minimum:?} role or higher"
            )));
        }
        Ok(())
    }

    pub fn state<T: Send + Sync + 'static>(&self) -> FrameworkResult<&T> {
        self.state.get::<T>().ok_or_else(|| {
            FrameworkError::internal(format!(
                "application state is missing: {}",
                std::any::type_name::<T>()
            ))
        })
    }

    /// Returns a context with `value` installed as `T` state, shadowing any
    /// application-level `T` for this context only.
    ///
    /// Copy-on-write: if the state map is shared (e.g. the context came from
    /// the router or was cloned), only the map of `Arc`s is cloned before
    /// inserting, so other clones and the application state are unaffected.
    pub fn with_state<T: Send + Sync + 'static>(mut self, value: T) -> Self {
        Arc::make_mut(&mut self.state).insert(value);
        self
    }

    /// Becomes `true` when the request is cancelled (deadline or shutdown).
    pub fn cancelled(&self) -> tokio::sync::watch::Receiver<bool> {
        self.token.cancelled()
    }

    pub fn is_cancelled(&self) -> bool {
        self.token.is_cancelled()
    }

    /// The request's cancellation token.
    ///
    /// Clone it into spawned tasks and domain/repository calls so they stop
    /// when the request is cancelled (deadline or graceful shutdown).
    pub fn token(&self) -> CancellationToken {
        self.token.clone()
    }

    /// Returns `504 request_cancelled` if the request has been cancelled.
    pub fn check_cancelled(&self) -> FrameworkResult<()> {
        self.token.check()
    }

    pub fn deadline(&self) -> Option<tokio::time::Instant> {
        self.deadline
    }

    pub fn remaining(&self) -> Option<Duration> {
        self.deadline
            .map(|deadline| deadline.saturating_duration_since(tokio::time::Instant::now()))
    }
}
