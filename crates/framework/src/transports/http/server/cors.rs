use std::time::Duration;

use axum::http::{HeaderName, HeaderValue, Method};
use tower_http::cors::{AllowOrigin, Any as CorsAny, CorsLayer};

/// Cross-origin resource sharing policy.
///
/// Any unset allowlist (`origins`, `methods`, `headers`) means "allow any",
/// which keeps [`CorsConfig::new`] permissive. Use the builder methods to
/// narrow it down.
#[derive(Debug, Clone)]
pub struct CorsConfig {
    origins: Option<Vec<HeaderValue>>,
    methods: Option<Vec<Method>>,
    headers: Option<Vec<HeaderName>>,
    expose_headers: Vec<HeaderName>,
    credentials: bool,
    max_age: Option<Duration>,
}

impl CorsConfig {
    /// Permissive defaults: any origin, method, and header, no credentials.
    pub fn new() -> Self {
        Self {
            origins: None,
            methods: None,
            headers: None,
            expose_headers: Vec::new(),
            credentials: false,
            max_age: None,
        }
    }

    /// Shorthand for the permissive default policy.
    pub fn permissive() -> Self {
        Self::new()
    }

    pub fn allow_origin(mut self, origin: HeaderValue) -> Self {
        self.origins.get_or_insert_with(Vec::new).push(origin);
        self
    }

    pub fn allow_origins<I>(mut self, origins: I) -> Self
    where
        I: IntoIterator<Item = HeaderValue>,
    {
        self.origins.get_or_insert_with(Vec::new).extend(origins);
        self
    }

    pub fn allow_methods<I>(mut self, methods: I) -> Self
    where
        I: IntoIterator<Item = Method>,
    {
        self.methods.get_or_insert_with(Vec::new).extend(methods);
        self
    }

    pub fn allow_headers<I>(mut self, headers: I) -> Self
    where
        I: IntoIterator<Item = HeaderName>,
    {
        self.headers.get_or_insert_with(Vec::new).extend(headers);
        self
    }

    pub fn expose_headers<I>(mut self, headers: I) -> Self
    where
        I: IntoIterator<Item = HeaderName>,
    {
        self.expose_headers.extend(headers);
        self
    }

    pub fn allow_credentials(mut self, allow: bool) -> Self {
        self.credentials = allow;
        self
    }

    pub fn max_age(mut self, duration: Duration) -> Self {
        self.max_age = Some(duration);
        self
    }
}

impl Default for CorsConfig {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) fn cors_layer(config: CorsConfig) -> CorsLayer {
    if config.credentials
        && config
            .origins
            .as_ref()
            .is_some_and(|origins| origins.iter().any(|origin| origin.as_bytes() == b"*"))
    {
        panic!("CORS: allow_credentials(true) cannot be combined with a wildcard origin");
    }

    let mut layer = CorsLayer::new();
    layer = match config.origins {
        Some(origins) => layer.allow_origin(origins),
        // Browsers reject `Access-Control-Allow-Origin: *` with credentials, so
        // reflect the request origin instead.
        None if config.credentials => layer.allow_origin(AllowOrigin::mirror_request()),
        None => layer.allow_origin(CorsAny),
    };
    layer = match config.methods {
        Some(methods) => layer.allow_methods(methods),
        None => layer.allow_methods(CorsAny),
    };
    layer = match config.headers {
        Some(headers) => layer.allow_headers(headers),
        None => layer.allow_headers(CorsAny),
    };
    if !config.expose_headers.is_empty() {
        layer = layer.expose_headers(config.expose_headers);
    }
    if config.credentials {
        layer = layer.allow_credentials(true);
    }
    if let Some(max_age) = config.max_age {
        layer = layer.max_age(max_age);
    }
    layer
}
