use std::{future::Future, net::SocketAddr, sync::Arc, time::Duration};

use axum::Router;
use tokio::sync::watch;

use crate::{
    application::Application,
    dev::{DevTui, Endpoint},
    transports::http::docs::DocsConfig,
};

mod cors;
mod metrics;
mod pipeline;
mod router;

pub use cors::CorsConfig;
pub use metrics::{RequestMetrics, RequestObserver};
pub use pipeline::REQUEST_ID_HEADER;

pub struct HttpServer {
    app: Application,
    body_limit: usize,
    docs: Option<DocsConfig>,
    timeout: Option<Duration>,
    cors: Option<CorsConfig>,
    observer: Option<Arc<dyn RequestObserver>>,
    dev_tui: Option<String>,
    extra_endpoints: Vec<Endpoint>,
}

impl HttpServer {
    pub fn new(app: Application) -> Self {
        Self {
            app,
            body_limit: 1024 * 1024,
            docs: None,
            timeout: None,
            cors: None,
            observer: None,
            dev_tui: None,
            extra_endpoints: Vec::new(),
        }
    }

    /// Installs a metrics/observability hook called once per completed request.
    pub fn observer<O: RequestObserver>(mut self, observer: O) -> Self {
        self.observer = Some(Arc::new(observer));
        self
    }

    pub fn body_limit(mut self, bytes: usize) -> Self {
        self.body_limit = bytes;
        self
    }

    /// Per-request deadline. Exceeding it returns `504 request_timeout`.
    pub fn timeout(mut self, duration: Duration) -> Self {
        self.timeout = Some(duration);
        self
    }

    pub fn with_docs(mut self, docs: DocsConfig) -> Self {
        self.docs = Some(docs);
        self
    }

    /// Shows a terminal dashboard of the server's open URLs and ports while serving.
    /// Falls back to printing the URLs once when stdout is not a terminal.
    pub fn with_dev_tui(mut self, title: impl Into<String>) -> Self {
        self.dev_tui = Some(title.into());
        self
    }

    /// Adds an extra URL to the dev TUI, e.g. a docs server bound to another port.
    pub fn dev_endpoint(
        mut self,
        label: impl Into<String>,
        address: SocketAddr,
        path: &str,
    ) -> Self {
        self.extra_endpoints
            .push(Endpoint::new(label, address, path));
        self
    }

    /// URLs exposed by this server, including docs when configured.
    pub fn endpoints(&self, address: SocketAddr) -> Vec<Endpoint> {
        let mut endpoints = vec![Endpoint::new("API", address, "/")];
        if let Some(docs) = &self.docs {
            endpoints.push(Endpoint::new("Docs", address, &docs.docs_path));
            endpoints.push(Endpoint::new("OpenAPI", address, &docs.openapi_path));
        }
        endpoints.extend(self.extra_endpoints.iter().cloned());
        endpoints
    }

    /// Installs a CORS policy. See [`CorsConfig`] for the available allowlists.
    pub fn cors(mut self, config: CorsConfig) -> Self {
        self.cors = Some(config);
        self
    }

    /// Permissive CORS (any origin/method/header). Needed when the docs UI runs on another origin.
    pub fn cors_permissive(mut self) -> Self {
        self.cors = Some(CorsConfig::permissive());
        self
    }

    pub fn router(self) -> Router {
        let (_tx, cancelled) = watch::channel(false);
        self.build_router(cancelled)
    }

    /// Builds the router, then applies `layers` (e.g. CORS, compression).
    /// For TLS or custom accept, use `router()`/`router_with()` with `axum::serve`.
    pub fn router_with<F>(self, layers: F) -> Router
    where
        F: FnOnce(Router) -> Router,
    {
        layers(self.router())
    }

    /// Serves the app. For custom layers/TLS use `router()`/`router_with()` with `axum::serve`.
    pub async fn serve(self, address: SocketAddr) -> std::io::Result<()> {
        let listener = tokio::net::TcpListener::bind(address).await?;
        let local = listener.local_addr()?;
        let tui = self
            .dev_tui
            .clone()
            .map(|title| DevTui::new(title).add_endpoints(self.endpoints(local)));
        let server = axum::serve(
            listener,
            self.router()
                .into_make_service_with_connect_info::<SocketAddr>(),
        );
        match tui {
            Some(tui) => tui.drive(async move { server.await }).await,
            None => server.await,
        }
    }

    /// Serves until `signal` resolves, then stops accepting connections,
    /// waits for in-flight requests, and marks [`Context::is_cancelled`].
    pub async fn serve_with_shutdown<F>(self, address: SocketAddr, signal: F) -> std::io::Result<()>
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let listener = tokio::net::TcpListener::bind(address).await?;
        let local = listener.local_addr()?;
        let tui = self
            .dev_tui
            .clone()
            .map(|title| DevTui::new(title).add_endpoints(self.endpoints(local)));
        let (tx, cancelled) = watch::channel(false);
        let router = self.build_router(cancelled);
        let quit = Arc::new(tokio::sync::Notify::new());
        let server_quit = Arc::clone(&quit);

        let server = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            tokio::select! {
                _ = signal => {},
                _ = server_quit.notified() => {},
            }
            let _ = tx.send(true);
        });
        match tui {
            Some(tui) => tui.drive_with_quit(async move { server.await }, quit).await,
            None => server.await,
        }
    }
}
