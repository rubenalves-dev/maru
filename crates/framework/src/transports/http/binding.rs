use std::fmt;

use axum::http::Method;
use schemars::JsonSchema;

use crate::{
    operation::{Operation, OperationDef, OperationKind},
    transports::http::{request::schema_for_type, response::ResponseSpec},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HttpMethod {
    Get,
    Post,
    Put,
    Patch,
    Delete,
    Head,
    Options,
}

impl HttpMethod {
    pub fn matches(self, method: &Method) -> bool {
        match self {
            Self::Get => *method == Method::GET,
            Self::Post => *method == Method::POST,
            Self::Put => *method == Method::PUT,
            Self::Patch => *method == Method::PATCH,
            Self::Delete => *method == Method::DELETE,
            Self::Head => *method == Method::HEAD,
            Self::Options => *method == Method::OPTIONS,
        }
    }

    /// Single source of truth for which HTTP methods are valid for an [`OperationKind`]:
    /// - [`OperationKind::Command`]: `POST`, `PUT`, `PATCH`, `DELETE`
    /// - [`OperationKind::Query`]: `GET`, `HEAD`, `OPTIONS`
    pub fn allows_kind(self, kind: OperationKind) -> bool {
        match kind {
            OperationKind::Command => {
                matches!(self, Self::Post | Self::Put | Self::Patch | Self::Delete)
            }
            OperationKind::Query => matches!(self, Self::Get | Self::Head | Self::Options),
        }
    }
}

impl fmt::Display for HttpMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
            Self::Head => "HEAD",
            Self::Options => "OPTIONS",
        })
    }
}

#[derive(Debug, Clone)]
pub struct HttpConfig {
    pub method: HttpMethod,
    pub path: String,
}

#[derive(Default)]
pub(crate) struct HttpOperationBinding {
    pub(crate) http: Option<HttpConfig>,
    pub(crate) responses: Vec<ResponseSpec>,
    pub(crate) security: Vec<String>,
}

impl<O: Operation> OperationDef<O> {
    pub fn http(mut self, method: HttpMethod, path: impl Into<String>) -> Self {
        self.get_binding_mut::<HttpOperationBinding>().http = Some(HttpConfig {
            method,
            path: path.into(),
        });
        self
    }

    pub fn response(mut self, status: u16, description: impl Into<String>) -> Self {
        self.get_binding_mut::<HttpOperationBinding>()
            .responses
            .push(ResponseSpec::new(status, description, None));
        self
    }

    pub fn response_schema<T: JsonSchema + 'static>(
        mut self,
        status: u16,
        description: impl Into<String>,
    ) -> Self {
        self.get_binding_mut::<HttpOperationBinding>()
            .responses
            .push(ResponseSpec::new(
                status,
                description,
                schema_for_type::<T>(),
            ));
        self
    }

    pub fn secured_by(mut self, scheme: impl Into<String>) -> Self {
        let scheme = scheme.into();
        let binding = self.get_binding_mut::<HttpOperationBinding>();
        if !binding.security.iter().any(|s| s == &scheme) {
            binding.security.push(scheme);
        }
        self
    }

    pub(crate) fn http_config(&self) -> Option<&HttpConfig> {
        self.get_binding::<HttpOperationBinding>()
            .and_then(|binding| binding.http.as_ref())
    }

    pub(crate) fn http_responses(&self) -> &[ResponseSpec] {
        self.get_binding::<HttpOperationBinding>()
            .map(|binding| binding.responses.as_slice())
            .unwrap_or(&[])
    }

    pub(crate) fn http_security(&self) -> &[String] {
        self.get_binding::<HttpOperationBinding>()
            .map(|binding| binding.security.as_slice())
            .unwrap_or(&[])
    }
}
