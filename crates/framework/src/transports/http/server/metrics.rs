use axum::http::Method;
use uuid::Uuid;

/// One completed request, passed to [`RequestObserver::on_request`].
#[derive(Debug, Clone)]
pub struct RequestMetrics {
    pub request_id: Uuid,
    pub operation_id: Option<String>,
    pub method: Method,
    pub path: String,
    pub status: u16,
    pub elapsed_ms: u64,
    pub error_code: Option<String>,
}

/// Receives one [`RequestMetrics`] per completed request.
///
/// Implement it for a type, or pass a closure:
///
/// ```ignore
/// server.observer(|metrics: &RequestMetrics| {
///     my_metrics.record(metrics.operation_id.as_deref(), metrics.status, metrics.elapsed_ms);
/// });
/// ```
pub trait RequestObserver: Send + Sync + 'static {
    fn on_request(&self, metrics: &RequestMetrics);
}

impl<F> RequestObserver for F
where
    F: Fn(&RequestMetrics) + Send + Sync + 'static,
{
    fn on_request(&self, metrics: &RequestMetrics) {
        self(metrics);
    }
}
