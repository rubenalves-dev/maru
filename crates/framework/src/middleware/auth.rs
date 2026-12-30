use crate::{
    context::HasRole,
    middleware::{Middleware, middleware},
};

/// Rejects requests without an authenticated principal (`401`).
pub fn require_authenticated() -> Middleware {
    middleware(|_info, ctx, next| {
        Box::pin(async move {
            ctx.require_principal()?;
            next(ctx).await
        })
    })
}

/// Rejects requests without a tenant (`401`).
pub fn require_tenant() -> Middleware {
    middleware(|_info, ctx, next| {
        Box::pin(async move {
            ctx.require_tenant()?;
            next(ctx).await
        })
    })
}

/// Rejects requests whose claims are missing (`401`) or whose role is
/// below `minimum` (`403`).
///
/// Middleware counterpart of [`Context::require_role`]; attach with
/// `OperationDef::middleware(require_role::<MyClaims>(MyRole::Admin))`.
/// Only hierarchical roles are covered: exact-role, any-of, and
/// permission-based checks can use [`middleware()`] with [`Context::claims`].
pub fn require_role<C: HasRole>(minimum: C::Role) -> Middleware {
    middleware(move |_info, ctx, next| {
        let minimum = minimum.clone();
        Box::pin(async move {
            ctx.require_role::<C>(minimum)?;
            next(ctx).await
        })
    })
}
