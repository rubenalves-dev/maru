use schemars::JsonSchema;
use validator::{Validate, ValidationErrors};

use crate::error::FrameworkResult;
use crate::operation::input::{OperationBody, OperationInput, validate_path_input};

use super::{
    Empty, FromRequest, RequestParts, RequestSchema, parse_path, parse_query, schema_for_type,
};

/// A raw request body, uninterpreted.
#[derive(Debug, Clone, Default, JsonSchema)]
pub struct RawBody(pub Vec<u8>);

impl Validate for RawBody {
    fn validate(&self) -> Result<(), ValidationErrors> {
        Ok(())
    }
}

/// Read an uninterpreted request body.
#[derive(Debug, Clone)]
pub struct RawRequest<Query = Empty, Path = Empty> {
    pub body: RawBody,
    pub query: Query,
    pub path: Path,
}

/// Read only a raw body.
pub type Raw = RawRequest<Empty, Empty>;
/// Read a raw body and query parameters.
pub type RawQuery<Q> = RawRequest<Q, Empty>;
/// Read a raw body and path parameters.
pub type RawPath<P> = RawRequest<Empty, P>;

impl<Q, P> FromRequest for RawRequest<Q, P>
where
    Q: OperationInput + 'static,
    P: OperationInput + 'static,
{
    fn from_request(parts: RequestParts) -> FrameworkResult<Self> {
        let body = RawBody(parts.body.clone());
        let query = parse_query::<Q>(&parts)?;
        let path = parse_path::<P>(&parts)?;
        query.validate_input("query")?;
        path.validate_input("path")?;
        Ok(RawRequest { body, query, path })
    }

    fn request_schema() -> RequestSchema {
        RequestSchema {
            body: schema_for_type::<RawBody>(),
            query: schema_for_type::<Q>(),
            path: schema_for_type::<P>(),
            body_media_type: Some("application/octet-stream"),
        }
    }
}

impl<Q, P> OperationBody for RawRequest<Q, P>
where
    Q: OperationInput + 'static,
    P: OperationInput + 'static,
{
    fn validate_http_binding(
        _method: crate::transports::http::binding::HttpMethod,
        route_path: &str,
    ) -> Result<(), String> {
        validate_path_input::<P>(route_path)
    }
}
