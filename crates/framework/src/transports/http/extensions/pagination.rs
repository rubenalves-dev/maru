use std::ops::Range;

use schemars::JsonSchema;
use serde::Serialize;
use validator::Validate;

use crate::{
    context::Context,
    error::{FrameworkError, FrameworkResult},
    transports::http::{request::flatten_validation_errors, response::WithHeaders},
};

pub const DEFAULT_PAGE_LIMIT: usize = 20;
pub const MAX_PAGE_LIMIT: usize = 200;

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub total: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

impl<T> Page<T> {
    pub fn new(items: Vec<T>, total: usize) -> Self {
        Self {
            items,
            total,
            next_cursor: None,
        }
    }

    pub fn with_next_cursor(mut self, cursor: impl Into<String>) -> Self {
        self.next_cursor = Some(cursor.into());
        self
    }

    pub fn from_all(
        items: impl IntoIterator<Item = T>,
        params: &PageParams,
        default_limit: usize,
    ) -> Self {
        let all: Vec<T> = items.into_iter().collect();
        let total = all.len();
        let range = params.range_with_total(total, default_limit);
        let items = all
            .into_iter()
            .skip(range.start)
            .take(range.len())
            .collect();
        Self::new(items, total)
    }

    pub fn with_offset_links(
        self,
        ctx: &Context,
        params: &PageParams,
        default_limit: usize,
    ) -> WithHeaders<Self> {
        let total = self.total;
        let out = WithHeaders::new(self);
        match offset_link_header(ctx, params, total, default_limit) {
            Some(link) => out.header("Link", link),
            None => out,
        }
    }

    pub fn with_cursor_links(
        self,
        ctx: &Context,
        params: &PageParams,
        prev_cursor: Option<&str>,
    ) -> WithHeaders<Self> {
        let link = cursor_link_header(ctx, params, self.next_cursor.as_deref(), prev_cursor);
        let out = WithHeaders::new(self);
        match link {
            Some(link) => out.header("Link", link),
            None => out,
        }
    }
}

/// Reusable pagination fields that can be embedded directly into any flat
/// `#[operation_input]` query struct via `#[serde(flatten)]` (and
/// `#[validate(nested)]` when validating).
#[crate::operation_input]
#[derive(Debug, Clone, Default, Validate)]
pub struct PageParams {
    #[validate(range(min = 1, max = 200))]
    pub limit: Option<usize>,
    #[validate(range(min = 0))]
    pub offset: Option<usize>,
    pub cursor: Option<String>,
}

impl PageParams {
    pub fn from_context(ctx: &Context) -> FrameworkResult<Self> {
        let query = ctx.query().unwrap_or("");
        let params: PageParams = serde_urlencoded::from_str(query).map_err(|error| {
            FrameworkError::bad_request(format!("Invalid query parameters: {error}"))
                .caused_by(error)
        })?;
        let mut errors = Vec::new();
        if let Err(error) = params.validate() {
            flatten_validation_errors(error, "query", &mut errors);
        }
        if errors.is_empty() {
            Ok(params)
        } else {
            Err(FrameworkError::validation_errors(errors))
        }
    }

    pub fn limit_or(&self, default: usize) -> usize {
        self.limit.unwrap_or(default).clamp(1, MAX_PAGE_LIMIT)
    }

    pub fn offset_or_zero(&self) -> usize {
        self.offset.unwrap_or(0)
    }

    pub fn range(&self, total: usize) -> Range<usize> {
        self.range_with_total(total, DEFAULT_PAGE_LIMIT)
    }

    pub fn range_with_total(&self, total: usize, default_limit: usize) -> Range<usize> {
        let limit = self.limit_or(default_limit);
        let start = self.offset_or_zero().min(total);
        let end = start.saturating_add(limit).min(total);
        start..end
    }
}

pub fn offset_link_header(
    ctx: &Context,
    params: &PageParams,
    total: usize,
    default_limit: usize,
) -> Option<String> {
    let limit = params.limit_or(default_limit);
    let start = params.offset_or_zero().min(total);
    let end = start.saturating_add(limit).min(total);
    let pairs = query_pairs(ctx);
    let mut links = Vec::new();
    if end < total {
        let url = page_url(
            ctx,
            &pairs,
            &[("limit", limit.to_string()), ("offset", end.to_string())],
        );
        links.push(format!("<{url}>; rel=\"next\""));
    }
    if start > 0 {
        let prev = start.saturating_sub(limit);
        let url = page_url(
            ctx,
            &pairs,
            &[("limit", limit.to_string()), ("offset", prev.to_string())],
        );
        links.push(format!("<{url}>; rel=\"prev\""));
    }
    if links.is_empty() {
        None
    } else {
        Some(links.join(", "))
    }
}

pub fn cursor_link_header(
    ctx: &Context,
    params: &PageParams,
    next_cursor: Option<&str>,
    prev_cursor: Option<&str>,
) -> Option<String> {
    let pairs = query_pairs(ctx);
    let mut links = Vec::new();
    let limit = params.limit.map(|limit| limit.to_string());
    let make = |cursor: &str| {
        let mut overrides = vec![("cursor", cursor.to_owned())];
        if let Some(limit) = &limit {
            overrides.push(("limit", limit.clone()));
        }
        page_url(ctx, &pairs, &overrides)
    };
    if let Some(next) = next_cursor {
        let url = make(next);
        links.push(format!("<{url}>; rel=\"next\""));
    }
    if let Some(prev) = prev_cursor {
        let url = make(prev);
        links.push(format!("<{url}>; rel=\"prev\""));
    }
    if links.is_empty() {
        None
    } else {
        Some(links.join(", "))
    }
}

fn query_pairs(ctx: &Context) -> Vec<(String, String)> {
    ctx.query()
        .and_then(|query| serde_urlencoded::from_str::<Vec<(String, String)>>(query).ok())
        .unwrap_or_default()
}

fn page_url(ctx: &Context, pairs: &[(String, String)], overrides: &[(&str, String)]) -> String {
    let mut params: Vec<(String, String)> = pairs
        .iter()
        .filter(|(key, _)| !overrides.iter().any(|(name, _)| name == key))
        .cloned()
        .collect();
    for (name, value) in overrides {
        params.push(((*name).to_owned(), value.clone()));
    }
    let query = serde_urlencoded::to_string(&params).unwrap_or_default();
    if query.is_empty() {
        ctx.path().to_owned()
    } else {
        format!("{}?{query}", ctx.path())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn page_params_bounds_clamp_to_total() {
        let params = PageParams {
            limit: Some(10),
            offset: Some(5),
            cursor: None,
        };
        assert_eq!(params.range(8), 5..8);
        let params = PageParams {
            limit: Some(10),
            offset: Some(50),
            cursor: None,
        };
        assert_eq!(params.range(8), 8..8);
    }

    #[test]
    fn page_serializes_without_next_cursor_when_none() {
        let page = Page::new(vec![1, 2], 5);
        let value = serde_json::to_value(page).unwrap();
        assert_eq!(value["items"], json!([1, 2]));
        assert_eq!(value["total"], 5);
        assert!(value.get("next_cursor").is_none());
        let page = Page::new(vec![1], 2).with_next_cursor("abc");
        let value = serde_json::to_value(page).unwrap();
        assert_eq!(value["next_cursor"], "abc");
    }

    #[test]
    fn offset_links_preserve_filters() {
        let ctx = Context::builder("projects.list")
            .path("/projects")
            .query("status=open&limit=2&offset=2")
            .build();
        let params = PageParams {
            limit: Some(2),
            offset: Some(2),
            cursor: None,
        };
        let link = offset_link_header(&ctx, &params, 5, 20).unwrap();
        assert!(link.contains("/projects?status=open"));
        assert!(link.contains("offset=4"));
        assert!(link.contains("rel=\"next\""));
        assert!(link.contains("offset=0"));
        assert!(link.contains("rel=\"prev\""));
    }

    #[test]
    fn cursor_links_replace_cursor_and_keep_filters() {
        let ctx = Context::builder("items.list")
            .path("/items")
            .query("status=open&cursor=old")
            .build();
        let params = PageParams::default();
        let link = cursor_link_header(&ctx, &params, Some("next"), Some("prev")).unwrap();
        assert!(link.contains("status=open"));
        assert!(link.contains("cursor=next"));
        assert!(link.contains("cursor=prev"));
        assert!(!link.contains("old"));
    }

    #[crate::operation_input]
    #[derive(Debug, Validate)]
    struct Filter {
        status: Option<String>,
        #[validate(nested)]
        #[serde(flatten)]
        page: PageParams,
    }

    #[test]
    fn flattened_page_params_parse_in_single_pass() {
        use crate::transports::http::binding::HttpMethod;
        use crate::transports::http::request::{FromRequest, RequestParts};

        let parts = RequestParts::new(
            Vec::new(),
            Some("status=open&limit=5&offset=1".into()),
            std::collections::HashMap::new(),
        );
        let input = Filter::from_operation_request(parts, HttpMethod::Get, Some("/items")).unwrap();
        assert_eq!(input.status.as_deref(), Some("open"));
        assert_eq!(input.page.limit, Some(5));
        assert_eq!(input.page.offset, Some(1));
    }

    #[test]
    fn flattened_page_params_reject_invalid_limit() {
        use crate::transports::http::binding::HttpMethod;
        use crate::transports::http::request::{FromRequest, RequestParts};

        let parts = RequestParts::new(
            Vec::new(),
            Some("limit=0".into()),
            std::collections::HashMap::new(),
        );
        let error = Filter::from_operation_request(parts, HttpMethod::Get, Some("/items"))
            .err()
            .unwrap();
        assert_eq!(error.status, 422);
        assert_eq!(error.code, "validation_failed");
    }

    #[test]
    fn flattened_page_params_schema_includes_filter_and_pagination() {
        use crate::transports::http::binding::HttpMethod;
        use crate::transports::http::request::FromRequest;

        let schema = Filter::request_schema_for_operation(HttpMethod::Get, Some("/items"))
            .query
            .unwrap();
        let props = schema["properties"].as_object().unwrap();
        assert!(props.contains_key("status"));
        assert!(props.contains_key("limit"));
        assert!(props.contains_key("offset"));
    }
}
