use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::Value;

use crate::error::FrameworkError;

impl IntoResponse for FrameworkError {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let mut body = self.details;
        body.insert("code".into(), Value::String(self.code));
        body.insert("message".into(), Value::String(self.message));

        let mut response = (status, Json(Value::Object(body))).into_response();
        response.headers_mut().extend(self.headers);
        response
    }
}
