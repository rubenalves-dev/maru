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
