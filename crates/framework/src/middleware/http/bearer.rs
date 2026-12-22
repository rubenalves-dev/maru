use std::{future::Future, pin::Pin, sync::Arc};

use axum::http::{HeaderValue, header::WWW_AUTHENTICATE};

use crate::{
    context::{AuthClaims, Context},
    error::{FrameworkError, FrameworkResult},
    middleware::{Middleware, middleware},
};

pub fn bearer_auth<C, F>(authenticate: F) -> Middleware
where
    C: AuthClaims,
    F: for<'a> Fn(
            &'a Context,
            &'a str,
        ) -> Pin<Box<dyn Future<Output = FrameworkResult<C>> + Send + 'a>>
        + Send
        + Sync
        + 'static,
{
    let authenticate = Arc::new(authenticate);
    middleware(move |info, ctx, next| {
        let authenticate = authenticate.clone();
        Box::pin(async move {
            if info.is_public {
                return next(ctx).await;
            }

            let header = ctx
                .header("authorization")
                .ok_or_else(|| unauthorized_bearer("missing Authorization header"))?;
            let token = header
                .strip_prefix("Bearer ")
                .filter(|token| !token.is_empty())
                .ok_or_else(|| unauthorized_bearer("expected 'Bearer <token>'"))?;
            let claims = authenticate(&ctx, token)
                .await
                .map_err(with_bearer_challenge)?;

            ctx.set_principal(claims.principal());
            if let Some(tenant) = claims.tenant() {
                ctx.set_tenant(tenant);
            }
            ctx.insert_extension(claims);

            let mut result = next(ctx).await;
            if let Err(error) = &mut result {
                add_bearer_challenge(error);
            }
            result
        })
    })
}

fn unauthorized_bearer(message: impl Into<String>) -> FrameworkError {
    let mut error = FrameworkError::unauthorized(message);
    add_bearer_challenge(&mut error);
    error
}

fn with_bearer_challenge(mut error: FrameworkError) -> FrameworkError {
    add_bearer_challenge(&mut error);
    error
}

fn add_bearer_challenge(error: &mut FrameworkError) {
    if error.status == 401
        && !error
            .headers
            .iter()
            .any(|(name, _)| name == WWW_AUTHENTICATE)
    {
        error
            .headers
            .push((WWW_AUTHENTICATE, HeaderValue::from_static("Bearer")));
    }
}
