use std::{future::Future, pin::Pin, sync::Arc};

use crate::{
    context::Context, error::FrameworkResult, operation::OperationInfo,
    transports::http::response::OperationResponse,
};

mod auth;
pub mod http;

pub use auth::{require_authenticated, require_role, require_tenant};
pub use http::{
    CookieFallback, LimitOutcome, MissingKey, RateLimitConfig, RateLimitDecision, RateLimitKey,
    RateLimitKeyFn, RateLimitPolicy, RateLimiter, TokenBucketLimiter, bearer_auth, log_middleware,
    rate_limit, rate_limit_with, request_id_middleware,
};

pub(crate) type BoxFuture<'a> =
    Pin<Box<dyn Future<Output = FrameworkResult<OperationResponse>> + Send + 'a>>;

/// Continuation: run the rest of the chain (remaining middleware + handler).
pub type Next<'a> = Box<dyn FnOnce(Context) -> BoxFuture<'a> + Send + 'a>;

/// Around-middleware. Receives the operation info, context, and a `next` continuation.
/// May run code before/after `next`, inspect or replace the result, or short-circuit.
pub type Middleware =
    Arc<dyn for<'a> Fn(&'a OperationInfo, Context, Next<'a>) -> BoxFuture<'a> + Send + Sync>;

pub fn middleware<F>(f: F) -> Middleware
where
    F: for<'a> Fn(&'a OperationInfo, Context, Next<'a>) -> BoxFuture<'a> + Send + Sync + 'static,
{
    Arc::new(f)
}
