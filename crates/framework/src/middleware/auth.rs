use crate::{
    context::HasRole,
    middleware::{Policy, policy},
};

/// Rejects requests without an authenticated principal (`401`).
pub fn require_authenticated() -> Policy {
    policy(|_info, ctx| Box::pin(async move { ctx.require_principal().map(|_| ()) }))
}

/// Rejects requests without a tenant (`401`).
pub fn require_tenant() -> Policy {
    policy(|_info, ctx| Box::pin(async move { ctx.require_tenant().map(|_| ()) }))
}

/// Rejects requests whose claims are missing (`401`) or whose role is
/// below `minimum` (`403`).
///
/// Policy counterpart of [`Context::require_role`]; attach with
/// `OperationDef::middleware(require_role::<MyClaims>(MyRole::Admin))`.
/// Only hierarchical roles are covered: exact-role, any-of, and
/// permission-based checks can keep using `policy()` with
/// [`Context::claims`].
pub fn require_role<C: HasRole>(minimum: C::Role) -> Policy {
    policy(move |_info, ctx| {
        let minimum = minimum.clone();
        Box::pin(async move { ctx.require_role::<C>(minimum) })
    })
}
