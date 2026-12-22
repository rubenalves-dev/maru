use std::{fmt, net::IpAddr};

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

/// Client peer address extension for custom routers that do not use
/// `into_make_service_with_connect_info`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ClientIp(pub IpAddr);

pub trait AuthClaims: Clone + Send + Sync + 'static {
    fn principal(&self) -> Principal;

    fn tenant(&self) -> Option<Tenant> {
        None
    }
}

/// A single hierarchical role carried by a claims type.
///
/// Implement once per claims type to opt into [`Context::require_role`]
/// and the [`require_role`] policy. This is separate from [`AuthClaims`]
/// so claims without one ordered role (for example permission lists) are
/// not forced to provide one.
pub trait HasRole: Clone + Send + Sync + 'static {
    type Role: Clone + PartialOrd + fmt::Debug + Send + Sync;

    fn role(&self) -> Self::Role;
}
