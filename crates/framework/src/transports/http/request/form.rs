use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use validator::Validate;

use crate::error::{FrameworkError, FrameworkResult};

use super::{
    Empty, FromRequest, RequestParts, RequestSchema, ensure_media_type, parse_path, parse_query,
    schema_for_type, validate_sources,
};

/// Read a URL-encoded (`application/x-www-form-urlencoded`) body.
#[derive(Debug, Clone)]
pub struct FormRequest<Body = Empty, Query = Empty, Path = Empty> {
    pub body: Body,
    pub query: Query,
    pub path: Path,
}

/// Read only a URL-encoded form body.
pub type FormBody<T> = FormRequest<T, Empty, Empty>;
/// Read a URL-encoded form body and query parameters.
pub type FormBodyQuery<B, Q> = FormRequest<B, Q, Empty>;
/// Read a URL-encoded form body and path parameters.
pub type FormBodyPath<B, P> = FormRequest<B, Empty, P>;
/// Read URL-encoded form query and path parameters.
pub type FormQueryPath<Q, P> = FormRequest<Empty, Q, P>;

impl<B, Q, P> FromRequest for FormRequest<B, Q, P>
where
    B: DeserializeOwned + JsonSchema + Validate + 'static,
    Q: DeserializeOwned + JsonSchema + Validate + 'static,
    P: DeserializeOwned + JsonSchema + Validate + 'static,
{
    fn from_request(parts: RequestParts) -> FrameworkResult<Self> {
        ensure_media_type(&parts, "application/x-www-form-urlencoded", false)?;
        let body = serde_urlencoded::from_bytes::<B>(&parts.body).map_err(|error| {
            FrameworkError::bad_request(format!("Invalid form body: {error}")).caused_by(error)
        })?;
        let query = parse_query::<Q>(&parts)?;
        let path = parse_path::<P>(&parts)?;
        validate_sources(&body, &query, &path)?;
        Ok(FormRequest { body, query, path })
    }

    fn request_schema() -> RequestSchema {
        RequestSchema {
            body: schema_for_type::<B>(),
            query: schema_for_type::<Q>(),
            path: schema_for_type::<P>(),
            body_media_type: Some("application/x-www-form-urlencoded"),
        }
    }
}
