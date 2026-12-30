use std::collections::HashMap;

use schemars::JsonSchema;
use validator::{Validate, ValidationErrors};

use crate::error::{FrameworkError, FrameworkResult};
use crate::operation::input::{OperationBody, OperationInput, validate_path_input};

use super::{
    Empty, FromRequest, RequestParts, RequestSchema, ensure_media_type, parse_path, parse_query,
    schema_for_type,
};

/// A parsed `multipart/form-data` request body.
#[derive(Debug, Clone, Default, JsonSchema)]
pub struct Multipart {
    pub fields: HashMap<String, String>,
    pub files: Vec<UploadedFile>,
}

/// A single uploaded file inside a [`Multipart`] body.
#[derive(Debug, Clone, JsonSchema)]
pub struct UploadedFile {
    pub field: String,
    pub file_name: Option<String>,
    pub content_type: Option<String>,
    pub bytes: Vec<u8>,
}

impl Validate for Multipart {
    fn validate(&self) -> Result<(), ValidationErrors> {
        Ok(())
    }
}

/// Read a `multipart/form-data` body.
#[derive(Debug, Clone)]
pub struct MultipartRequest<Query = Empty, Path = Empty> {
    pub body: Multipart,
    pub query: Query,
    pub path: Path,
}

/// Read only a multipart body.
pub type MultipartBody = MultipartRequest<Empty, Empty>;
/// Read a multipart body and query parameters.
pub type MultipartBodyQuery<Q> = MultipartRequest<Q, Empty>;
/// Read a multipart body and path parameters.
pub type MultipartBodyPath<P> = MultipartRequest<Empty, P>;

impl<Q, P> FromRequest for MultipartRequest<Q, P>
where
    Q: OperationInput + 'static,
    P: OperationInput + 'static,
{
    fn from_request(parts: RequestParts) -> FrameworkResult<Self> {
        let body = decode_multipart(&parts)?;
        let query = parse_query::<Q>(&parts)?;
        let path = parse_path::<P>(&parts)?;
        query.validate_input("query")?;
        path.validate_input("path")?;
        Ok(MultipartRequest { body, query, path })
    }

    fn request_schema() -> RequestSchema {
        RequestSchema {
            body: schema_for_type::<Multipart>(),
            query: schema_for_type::<Q>(),
            path: schema_for_type::<P>(),
            body_media_type: Some("multipart/form-data"),
        }
    }
}

impl<Q, P> OperationBody for MultipartRequest<Q, P>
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

fn decode_multipart(parts: &RequestParts) -> FrameworkResult<Multipart> {
    ensure_media_type(parts, "multipart/form-data", true)?;
    let content_type = parts.content_type().unwrap_or_default();
    let boundary = extract_boundary(content_type)
        .ok_or_else(|| FrameworkError::bad_request("Multipart request is missing a boundary"))?;
    parse_multipart(&boundary, &parts.body)
}

fn extract_boundary(content_type: &str) -> Option<String> {
    for segment in content_type.split(';').skip(1) {
        let segment = segment.trim();
        let Some((key, value)) = segment.split_once('=') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("boundary") {
            let value = value.trim();
            let value = value
                .strip_prefix('"')
                .and_then(|value| value.strip_suffix('"'))
                .unwrap_or(value);
            return Some(value.to_string());
        }
    }
    None
}

fn find_subslice(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from > haystack.len() {
        return None;
    }
    haystack[from..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|position| position + from)
}

fn find_next_boundary(body: &[u8], delim: &[u8], start: usize) -> Option<(usize, usize)> {
    let mut search = start;
    while let Some(index) = find_subslice(body, delim, search) {
        if index >= start + 2 && &body[index - 2..index] == b"\r\n" {
            return Some((index - 2, index));
        }
        if index > start && body[index - 1] == b'\n' {
            return Some((index - 1, index));
        }
        search = index + 1;
    }
    None
}

fn split_part_headers(part: &[u8]) -> Option<(&[u8], &[u8])> {
    if let Some(index) = find_subslice(part, b"\r\n\r\n", 0) {
        Some((&part[..index], &part[index + 4..]))
    } else {
        find_subslice(part, b"\n\n", 0).map(|index| (&part[..index], &part[index + 2..]))
    }
}

fn disposition_param(header: &str, key: &str) -> Option<String> {
    for segment in header.split(';').skip(1) {
        let segment = segment.trim();
        let Some((name, value)) = segment.split_once('=') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case(key) {
            let value = value.trim();
            let value = value
                .strip_prefix('"')
                .and_then(|value| value.strip_suffix('"'))
                .unwrap_or(value);
            return Some(value.to_string());
        }
    }
    None
}

fn parse_part(part: &[u8], out: &mut Multipart) -> FrameworkResult<()> {
    let (headers, content) = split_part_headers(part).ok_or_else(|| {
        FrameworkError::bad_request("Malformed multipart part: missing header separator")
    })?;
    let mut name = None;
    let mut file_name = None;
    let mut content_type = None;
    for line in headers.split(|&byte| byte == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let Some(colon) = line.iter().position(|&byte| byte == b':') else {
            continue;
        };
        let key = String::from_utf8_lossy(&line[..colon])
            .trim()
            .to_ascii_lowercase();
        let value = String::from_utf8_lossy(&line[colon + 1..])
            .trim()
            .to_string();
        match key.as_str() {
            "content-disposition" => {
                name = disposition_param(&value, "name");
                file_name = disposition_param(&value, "filename");
            }
            "content-type" => content_type = Some(value),
            _ => {}
        }
    }
    let Some(name) = name else {
        return Err(FrameworkError::bad_request(
            "Malformed multipart part: missing field name",
        ));
    };
    if let Some(file_name) = file_name {
        out.files.push(UploadedFile {
            field: name,
            file_name: Some(file_name),
            content_type,
            bytes: content.to_vec(),
        });
    } else {
        out.fields
            .insert(name, String::from_utf8_lossy(content).into_owned());
    }
    Ok(())
}

fn parse_multipart(boundary: &str, body: &[u8]) -> FrameworkResult<Multipart> {
    let delimiter = format!("--{boundary}");
    let delim = delimiter.as_bytes();
    let mut result = Multipart::default();
    let mut cursor = find_subslice(body, delim, 0).ok_or_else(|| {
        FrameworkError::bad_request("Malformed multipart body: boundary not found")
    })?;

    loop {
        cursor += delim.len();
        let rest = body.get(cursor..).unwrap_or(&[]);
        if rest.starts_with(b"--") {
            break;
        }
        if rest.starts_with(b"\r\n") {
            cursor += 2;
        } else if rest.starts_with(b"\n") {
            cursor += 1;
        } else {
            return Err(FrameworkError::bad_request(
                "Malformed multipart body: expected CRLF after boundary",
            ));
        }

        let part_start = cursor;
        let (part_end, next_cursor) =
            find_next_boundary(body, delim, part_start).ok_or_else(|| {
                FrameworkError::bad_request("Malformed multipart body: missing closing boundary")
            })?;
        parse_part(&body[part_start..part_end], &mut result)?;
        cursor = next_cursor;
    }

    Ok(result)
}
