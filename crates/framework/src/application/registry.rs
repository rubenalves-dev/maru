use std::any::TypeId;

use crate::{
    context::Context,
    error::{FrameworkError, FrameworkResult},
    middleware::{BoxFuture, Middleware, Next},
    operation::{Handler, Operation, OperationDef, OperationInfo, input::OperationBody},
    transports::http::{
        binding::HttpConfig,
        docs::OperationDoc,
        request::{FromRequest, RequestParts},
        response::{IntoOperationResponse, ResponseSpec},
    },
};

pub(crate) trait ErasedOperation: Send + Sync {
    fn info(&self) -> &OperationInfo;

    fn http(&self) -> Option<&HttpConfig>;

    fn required_state(&self) -> &[(TypeId, &'static str)];

    fn doc(&self) -> OperationDoc;

    fn invoke<'a>(
        &'a self,
        ctx: Context,
        parts: RequestParts,
        global_middleware: &'a [Middleware],
    ) -> BoxFuture<'a>;
}

pub(crate) struct RegisteredOperation<O, H>
where
    O: Operation,
    H: Handler<O>,
{
    definition: OperationDef<O>,
    handler: H,
}

impl<O, H> RegisteredOperation<O, H>
where
    O: Operation,
    H: Handler<O>,
{
    pub(crate) fn new(definition: OperationDef<O>, handler: H) -> Self {
        Self {
            definition,
            handler,
        }
    }
}

impl<O, H> ErasedOperation for RegisteredOperation<O, H>
where
    O: Operation,
    H: Handler<O>,
    O::Input: OperationBody,
    O::Output: IntoOperationResponse,
{
    fn info(&self) -> &OperationInfo {
        &self.definition.info
    }

    fn http(&self) -> Option<&HttpConfig> {
        self.definition.http_config()
    }

    fn required_state(&self) -> &[(TypeId, &'static str)] {
        &self.definition.required_state
    }

    fn doc(&self) -> OperationDoc {
        let http = self.definition.http_config();
        let schema = match http {
            Some(http) => O::Input::request_schema_for_operation(http.method, Some(&http.path)),
            None => O::Input::request_schema(),
        };
        let mut responses = O::Output::response_specs();
        responses.extend(self.definition.http_responses().iter().cloned());
        if responses.is_empty() {
            responses.push(ResponseSpec::new(200, "Success", None));
        }
        let mut security = self.definition.http_security().to_vec();
        if !self.definition.info.is_public && security.is_empty() {
            // Back-compat: protected ops without explicit scheme fall back to global security.
            security.push("__global__".into());
        }
        OperationDoc {
            id: self.definition.info.id.clone(),
            summary: self.definition.info.summary.clone(),
            description: self.definition.info.description.clone(),
            tags: self.definition.info.tags.clone(),
            deprecated: self.definition.info.deprecated,
            hidden: self.definition.info.hidden,
            kind: self.definition.info.kind,
            is_public: self.definition.info.is_public,
            method: http.map(|h| h.method.to_string()),
            path: http.map(|h| h.path.clone()),
            request_body_schema: schema.body,
            request_body_media_type: schema.body_media_type.map(str::to_owned),
            query_schema: schema.query,
            path_schema: schema.path,
            responses,
            security,
            input_type: std::any::type_name::<O::Input>(),
            output_type: std::any::type_name::<O::Output>(),
        }
    }

    fn invoke<'a>(
        &'a self,
        ctx: Context,
        parts: RequestParts,
        global_middleware: &'a [Middleware],
    ) -> BoxFuture<'a> {
        let info = &self.definition.info;
        let mut ctx = ctx;
        if ctx.query.is_none() {
            ctx.query = parts.query.clone();
        }

        // Core handler: parse request, run handler, convert to response.
        let handler: Next<'a> = Box::new(move |ctx: Context| {
            Box::pin(async move {
                let input = match self.definition.http_config() {
                    Some(http) => {
                        O::Input::from_operation_request(parts, http.method, Some(&http.path))?
                    }
                    None => O::Input::from_request(parts)?,
                };
                let output = self.handler.handle(&ctx, input).await?;
                output.into_operation_response()
            })
        });

        // Fold middleware around the handler: global outermost, operation innermost.
        let mut next = handler;
        for mw in self.definition.middlewares.iter().rev() {
            let mw = mw.clone();
            let inner = next;
            next = Box::new(move |ctx: Context| mw(info, ctx, inner));
        }
        for mw in global_middleware.iter().rev() {
            let mw = mw.clone();
            let inner = next;
            next = Box::new(move |ctx: Context| mw(info, ctx, inner));
        }
        next(ctx)
    }
}

/// Validates an operation ID used as the registry key, OpenAPI `operationId`,
/// and dev TUI label.
///
/// Grammar: non-empty, ASCII lowercase letters, digits, `.`, `_`, or `-`;
/// no leading/trailing `.` and no consecutive `..`.
pub(crate) fn validate_operation_id(id: &str) -> FrameworkResult<()> {
    let valid = !id.is_empty()
        && !id.starts_with('.')
        && !id.ends_with('.')
        && !id.contains("..")
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'));

    if !valid {
        return Err(FrameworkError::new(
            400,
            "invalid_operation_id",
            format!(
                "Operation id '{id}' is invalid; use lowercase dot-separated segments with [a-z0-9._-]"
            ),
        ));
    }

    Ok(())
}
