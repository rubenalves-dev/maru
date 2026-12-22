use std::sync::Arc;

use serde_json::Value;

use crate::application::Application;

mod openapi;
mod server;
mod ui;

pub use openapi::{OperationDoc, render_openapi_json};
pub(crate) use openapi::{build_openapi, schema_properties};
pub use server::DocsServer;
pub use ui::{DocsPage, DocsUi};
pub(crate) use ui::{docs_asset_path_allowed, docs_asset_response, render_docs_page};

#[derive(Debug, Clone)]
pub struct SecurityScheme {
    pub name: String,
    pub scheme: String,
    pub bearer_format: Option<String>,
    pub description: Option<String>,
}

impl SecurityScheme {
    pub fn bearer(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            scheme: "bearer".into(),
            bearer_format: None,
            description: None,
        }
    }

    pub fn bearer_format(mut self, value: impl Into<String>) -> Self {
        self.bearer_format = Some(value.into());
        self
    }

    pub fn description(mut self, value: impl Into<String>) -> Self {
        self.description = Some(value.into());
        self
    }
}

/// A static file served alongside the docs page.
#[derive(Debug, Clone)]
pub struct DocsAsset {
    pub path: String,
    pub bytes: &'static [u8],
    pub content_type: &'static str,
}

#[derive(Debug, Clone)]
pub struct DocsConfig {
    pub title: String,
    pub version: String,
    pub openapi_path: String,
    pub docs_path: String,
    pub server_url: String,
    pub security_schemes: Vec<SecurityScheme>,
    pub default_security: Option<String>,
    pub ui: DocsUi,
    pub assets: Vec<DocsAsset>,
}

impl DocsConfig {
    pub fn new(title: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            version: version.into(),
            openapi_path: "/openapi.json".into(),
            docs_path: "/docs".into(),
            server_url: "/".into(),
            security_schemes: Vec::new(),
            default_security: None,
            ui: DocsUi::Builtin,
            assets: Vec::new(),
        }
    }

    pub fn ui(mut self, ui: DocsUi) -> Self {
        self.ui = ui;
        self
    }

    /// Replaces the whole docs page with the output of `render`.
    pub fn ui_html<F>(mut self, render: F) -> Self
    where
        F: for<'a> Fn(&DocsPage<'a>) -> String + Send + Sync + 'static,
    {
        self.ui = DocsUi::Custom(Arc::new(render));
        self
    }

    /// Serves a static asset from the router, e.g. `Ui::scalar("/docs/assets/scalar.js")`.
    /// `path` must be under `docs_path` to avoid shadowing application routes.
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

    pub fn openapi_path(mut self, path: impl Into<String>) -> Self {
        self.openapi_path = path.into();
        self
    }

    pub fn docs_path(mut self, path: impl Into<String>) -> Self {
        self.docs_path = path.into();
        self
    }

    pub fn server_url(mut self, url: impl Into<String>) -> Self {
        self.server_url = url.into();
        self
    }

    pub fn security_scheme(mut self, scheme: SecurityScheme) -> Self {
        if self.default_security.is_none() {
            self.default_security = Some(scheme.name.clone());
        }
        self.security_schemes.push(scheme);
        self
    }

    pub fn bearer_auth(mut self, scheme: SecurityScheme) -> Self {
        let name = scheme.name.clone();
        self.security_schemes.retain(|s| s.name != name);
        self.security_schemes.push(scheme);
        self.default_security = Some(name);
        self
    }
}

impl Application {
    pub fn operation_docs(&self) -> Vec<OperationDoc> {
        let mut docs: Vec<OperationDoc> = self
            .operations
            .iter()
            .map(|op| op.doc())
            .filter(|doc| !doc.hidden)
            .collect();
        docs.sort_by(|a, b| a.id.cmp(&b.id));
        docs
    }

    pub fn openapi(&self, config: &DocsConfig) -> Value {
        build_openapi(&self.operation_docs(), config)
    }
}
