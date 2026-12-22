use std::{net::SocketAddr, sync::Arc};

use axum::{
    Json, Router,
    http::StatusCode,
    routing::{any, get},
};
use serde_json::Value;

use crate::dev::{DevTui, Endpoint};

use super::DocsAsset;
use super::ui::{docs_asset_path_allowed, docs_asset_response, render_docs_page};
use super::{DocsPage, DocsUi};

pub struct DocsServer {
    spec: Value,
    docs_path: String,
    openapi_path: String,
    ui: DocsUi,
    assets: Vec<DocsAsset>,
    dev_tui: Option<String>,
    extra_endpoints: Vec<Endpoint>,
}

impl DocsServer {
    pub fn new(spec: Value) -> Self {
        Self {
            spec,
            docs_path: "/docs".into(),
            openapi_path: "/openapi.json".into(),
            ui: DocsUi::Builtin,
            assets: Vec::new(),
            dev_tui: None,
            extra_endpoints: Vec::new(),
        }
    }

    /// Shows a terminal dashboard of the docs URLs and ports while serving.
    pub fn with_dev_tui(mut self, title: impl Into<String>) -> Self {
        self.dev_tui = Some(title.into());
        self
    }

    /// Adds an extra URL to the dev TUI, e.g. an API server bound to another port.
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

    pub fn endpoints(&self, address: SocketAddr) -> Vec<Endpoint> {
        let mut endpoints = vec![
            Endpoint::new("Docs", address, &self.docs_path),
            Endpoint::new("OpenAPI", address, &self.openapi_path),
        ];
        endpoints.extend(self.extra_endpoints.iter().cloned());
        endpoints
    }

    pub fn docs_path(mut self, path: impl Into<String>) -> Self {
        self.docs_path = path.into();
        self
    }

    pub fn openapi_path(mut self, path: impl Into<String>) -> Self {
        self.openapi_path = path.into();
        self
    }

    pub fn ui(mut self, ui: DocsUi) -> Self {
        self.ui = ui;
        self
    }

    pub fn ui_html<F>(mut self, render: F) -> Self
    where
        F: for<'a> Fn(&DocsPage<'a>) -> String + Send + Sync + 'static,
    {
        self.ui = DocsUi::Custom(Arc::new(render));
        self
    }

    pub fn asset(
        mut self,
        path: impl Into<String>,
        bytes: &'static [u8],
        content_type: &'static str,
    ) -> Self {
        self.assets.push(DocsAsset {
            path: path.into(),
            bytes,
            content_type,
        });
        self
    }

    pub fn router(self) -> Router {
        let docs_path = self.docs_path;
        let openapi_path = self.openapi_path;
        let title = self
            .spec
            .pointer("/info/title")
            .and_then(Value::as_str)
            .unwrap_or("API Docs")
            .to_owned();
        let html = render_docs_page(&self.ui, &title, &openapi_path);
        let spec_for_route = self.spec.clone();
        let mut router = Router::new()
            .route(
                &openapi_path,
                any(move || {
                    let spec = spec_for_route.clone();
                    async move { (StatusCode::OK, Json(spec)) }
                }),
            )
            .route(
                &docs_path,
                any(move || {
                    let html = html.clone();
                    async move {
                        (
                            StatusCode::OK,
                            [("content-type", "text/html; charset=utf-8")],
                            html,
                        )
                    }
                }),
            );
        let mut asset_paths = std::collections::HashSet::new();
        for asset in &self.assets {
            if !docs_asset_path_allowed(&asset.path, &docs_path) {
                tracing::warn!(
                    path = %asset.path,
                    docs_path = %docs_path,
                    "docs: skipping asset (path must be under docs_path)"
                );
                continue;
            }
            if asset.path == openapi_path
                || asset.path == docs_path
                || !asset_paths.insert(asset.path.clone())
            {
                tracing::warn!(
                    path = %asset.path,
                    "docs: skipping asset (conflicts with an existing route)"
                );
                continue;
            }
            let bytes = asset.bytes;
            let content_type = asset.content_type;
            router = router.route(
                &asset.path,
                get(move || async move { docs_asset_response(bytes, content_type) }),
            );
        }
        router
    }

    /// Serves the app. For custom layers/TLS use `router()`/`router_with()` with `axum::serve`.
    pub async fn serve(self, address: SocketAddr) -> std::io::Result<()> {
        let listener = tokio::net::TcpListener::bind(address).await?;
        let local = listener.local_addr()?;
        let tui = self
            .dev_tui
            .clone()
            .map(|title| DevTui::new(title).add_endpoints(self.endpoints(local)));
        let server = axum::serve(listener, self.router());
        match tui {
            Some(tui) => tui.drive(async move { server.await }).await,
            None => server.await,
        }
    }
}
