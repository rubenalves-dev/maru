use std::{net::SocketAddr, sync::Arc};

use axum::{
    extract::ConnectInfo,
    http::{Extensions, HeaderMap, Method},
};
use uuid::Uuid;

use crate::context::{CancellationToken, ClientIp, Context, StateMap};

impl Context {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn with_request(
        request_id: Uuid,
        operation_id: impl Into<String>,
        method: Method,
        path: String,
        query: Option<String>,
        headers: HeaderMap,
        extensions: Extensions,
        state: Arc<StateMap>,
        token: CancellationToken,
        deadline: Option<tokio::time::Instant>,
    ) -> Self {
        Self {
            request_id,
            operation_id: operation_id.into(),
            method,
            path,
            query,
            headers,
            extensions: Arc::new(std::sync::RwLock::new(extensions)),
            state,
            token,
            deadline,
        }
    }

    /// The peer IP address when the server (or custom router) provided one.
    pub fn client_ip(&self) -> Option<std::net::IpAddr> {
        let extensions = self
            .extensions
            .read()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(ip) = extensions.get::<ClientIp>() {
            return Some(ip.0);
        }
        extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|info| info.0.ip())
    }
}
