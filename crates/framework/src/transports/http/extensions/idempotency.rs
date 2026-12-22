use axum::http::{HeaderValue, StatusCode};
use schemars::JsonSchema;
use serde::Serialize;

use crate::{
    context::Context,
    error::{FrameworkError, FrameworkResult},
    transports::http::response::{IntoOperationResponse, OperationResponse, ResponseSpec},
};

pub const IDEMPOTENCY_KEY_HEADER: &str = "idempotency-key";
pub const IDEMPOTENT_REPLAY_HEADER: &str = "idempotent-replay";
pub const MAX_IDEMPOTENCY_KEY_LEN: usize = 255;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IdempotencyKey {
    pub raw: String,
    pub tenant: Option<String>,
    pub principal: Option<String>,
    pub operation: String,
}

impl IdempotencyKey {
    pub fn from_context(ctx: &Context) -> FrameworkResult<Option<Self>> {
        Self::from_header(ctx, IDEMPOTENCY_KEY_HEADER)
    }

    pub fn from_header(ctx: &Context, header: impl AsRef<str>) -> FrameworkResult<Option<Self>> {
        let header = header.as_ref();
        let Some(value) = ctx.header(header) else {
            return Ok(None);
        };
        let raw = value.trim();
        if raw.is_empty() {
            return Err(FrameworkError::bad_request(format!(
                "{header} header must not be empty"
            )));
        }
        if raw.len() > MAX_IDEMPOTENCY_KEY_LEN {
            return Err(FrameworkError::bad_request(format!(
                "{header} header must be at most {MAX_IDEMPOTENCY_KEY_LEN} bytes"
            )));
        }
        if raw.chars().any(|c| c.is_control()) {
            return Err(FrameworkError::bad_request(format!(
                "{header} header contains invalid characters"
            )));
        }
        Ok(Some(Self {
            raw: raw.to_owned(),
            tenant: ctx.tenant().map(|tenant| tenant.as_str().to_owned()),
            principal: ctx
                .principal()
                .map(|principal| principal.as_str().to_owned()),
            operation: ctx.operation_id.clone(),
        }))
    }

    /// A stable, unambiguous key suitable for a store map.
    ///
    /// Parts are length-prefixed so tenant/operation/key values cannot collide
    /// by containing separator characters.
    pub fn scoped(&self, include_principal: bool) -> String {
        let mut out = String::new();
        if let Some(tenant) = &self.tenant {
            push_part(&mut out, tenant);
        }
        if include_principal && let Some(principal) = &self.principal {
            push_part(&mut out, principal);
        }
        push_part(&mut out, &self.operation);
        push_part(&mut out, &self.raw);
        out
    }
}

fn push_part(out: &mut String, part: &str) {
    out.push_str(&part.len().to_string());
    out.push(':');
    out.push_str(part);
}

#[derive(Debug, Clone)]
pub struct Idempotent<T> {
    body: T,
    replay: bool,
}

impl<T> Idempotent<T> {
    pub fn created(body: T) -> Self {
        Self {
            body,
            replay: false,
        }
    }

    pub fn replay(body: T) -> Self {
        Self { body, replay: true }
    }

    pub fn is_replay(&self) -> bool {
        self.replay
    }

    pub fn body(&self) -> &T {
        &self.body
    }

    pub fn into_inner(self) -> T {
        self.body
    }
}

impl<T: Serialize + JsonSchema + 'static> IntoOperationResponse for Idempotent<T> {
    fn into_operation_response(self) -> FrameworkResult<OperationResponse> {
        let status = if self.replay {
            StatusCode::OK
        } else {
            StatusCode::CREATED
        };
        let mut response = OperationResponse::json(status, &self.body)?;
        if self.replay {
            response
                .headers
                .insert(IDEMPOTENT_REPLAY_HEADER, HeaderValue::from_static("true"));
        }
        Ok(response)
    }

    fn response_specs() -> Vec<ResponseSpec> {
        vec![
            ResponseSpec::json::<T>(201, "Created"),
            ResponseSpec::json::<T>(200, "Idempotent replay"),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::{Principal, Tenant};

    fn test_ctx(headers: &[(&str, &str)]) -> Context {
        let mut builder = Context::builder("issues.create")
            .tenant(Tenant::new("acme"))
            .principal(Principal::new("alice"));
        for (name, value) in headers {
            builder = builder.header(name, value);
        }
        builder.build()
    }

    #[test]
    fn key_is_trimmed_and_scoped() {
        let ctx = test_ctx(&[("Idempotency-Key", "  abc  ")]);
        let key = IdempotencyKey::from_context(&ctx).unwrap().unwrap();
        assert_eq!(key.raw, "abc");
        assert_eq!(key.tenant.as_deref(), Some("acme"));
        assert_eq!(key.principal.as_deref(), Some("alice"));
        assert_eq!(key.operation, "issues.create");
        let a = key.scoped(false);
        let b = key.scoped(true);
        assert_ne!(a, b);
        assert!(a.contains("4:acme"));
    }

    #[test]
    fn missing_key_is_none() {
        let ctx = test_ctx(&[]);
        assert!(IdempotencyKey::from_context(&ctx).unwrap().is_none());
    }

    #[test]
    fn empty_or_oversized_key_is_rejected() {
        let ctx = test_ctx(&[("Idempotency-Key", "   ")]);
        assert_eq!(IdempotencyKey::from_context(&ctx).unwrap_err().status, 400);
        let long = "x".repeat(MAX_IDEMPOTENCY_KEY_LEN + 1);
        let ctx = test_ctx(&[("Idempotency-Key", &long)]);
        assert_eq!(IdempotencyKey::from_context(&ctx).unwrap_err().status, 400);
    }

    #[derive(Serialize, JsonSchema)]
    struct Body {
        id: u64,
    }

    #[test]
    fn created_and_replay_map_to_expected_statuses_and_headers() {
        let created = Idempotent::created(Body { id: 1 })
            .into_operation_response()
            .unwrap();
        assert_eq!(created.status, StatusCode::CREATED);
        assert!(created.headers.get(IDEMPOTENT_REPLAY_HEADER).is_none());

        let replay = Idempotent::replay(Body { id: 1 })
            .into_operation_response()
            .unwrap();
        assert_eq!(replay.status, StatusCode::OK);
        assert_eq!(replay.headers[IDEMPOTENT_REPLAY_HEADER], "true");

        let specs = <Idempotent<Body> as IntoOperationResponse>::response_specs();
        let statuses: Vec<u16> = specs.iter().map(|s| s.status).collect();
        assert_eq!(statuses, vec![201, 200]);
    }
}
