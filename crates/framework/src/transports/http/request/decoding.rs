use schemars::{JsonSchema, schema_for};
use serde::de::DeserializeOwned;
use serde_json::Value;
use validator::{Validate, ValidationError, ValidationErrors, ValidationErrorsKind};

use crate::error::{FrameworkError, FrameworkResult};

use super::{Empty, RequestParts};

pub(crate) fn schema_for_type<T: JsonSchema + 'static>() -> Option<Value> {
    if std::any::TypeId::of::<T>() == std::any::TypeId::of::<Empty>() {
        return None;
    }
    serde_json::to_value(schema_for!(T)).ok()
}

pub(crate) fn flatten_validation_errors(
    errors: ValidationErrors,
    prefix: &str,
    out: &mut Vec<(String, String)>,
) {
    for (field, kind) in errors.into_errors() {
        if field == "_tmp_validator"
            && let ValidationErrorsKind::List(items) = kind
        {
            for (index, nested) in items {
                flatten_validation_errors(*nested, &format!("{prefix}[{index}]"), out);
            }
            continue;
        }

        let path = if prefix.is_empty() {
            field.into_owned()
        } else {
            format!("{prefix}.{field}")
        };

        match kind {
            ValidationErrorsKind::Field(errors) => {
                for error in errors {
                    out.push((path.clone(), validation_message(&error)));
                }
            }
            ValidationErrorsKind::Struct(nested) => {
                flatten_validation_errors(*nested, &path, out);
            }
            ValidationErrorsKind::List(items) => {
                for (index, nested) in items {
                    flatten_validation_errors(*nested, &format!("{path}[{index}]"), out);
                }
            }
        }
    }
}

fn validation_message(error: &ValidationError) -> String {
    if let Some(message) = &error.message {
        return message.to_string();
    }

    let value = |key: &str| error.params.get(key);
    match error.code.as_ref() {
        "length" => {
            if let Some(equal) = value("equal") {
                format!("must have length {equal}")
            } else {
                match (value("min"), value("max")) {
                    (Some(min), Some(max)) => format!("must have length between {min} and {max}"),
                    (Some(min), None) => format!("must have length at least {min}"),
                    (None, Some(max)) => format!("must have length at most {max}"),
                    (None, None) => "has an invalid length".into(),
                }
            }
        }
        "range" => match (
            value("min"),
            value("max"),
            value("exclusive_min"),
            value("exclusive_max"),
        ) {
            (Some(min), Some(max), _, _) => format!("must be between {min} and {max}"),
            (Some(min), None, _, _) => format!("must be at least {min}"),
            (None, Some(max), _, _) => format!("must be at most {max}"),
            (None, None, Some(min), _) => format!("must be greater than {min}"),
            (None, None, None, Some(max)) => format!("must be less than {max}"),
            _ => "is out of range".into(),
        },
        "required" => "is required".into(),
        "email" => "must be a valid email address".into(),
        "url" => "must be a valid URL".into(),
        other => other.replace('_', " "),
    }
}

pub(crate) fn parse_query<Q>(parts: &RequestParts) -> FrameworkResult<Q>
where
    Q: DeserializeOwned,
{
    serde_urlencoded::from_str::<Q>(parts.query.as_deref().unwrap_or("")).map_err(|error| {
        FrameworkError::bad_request(format!("Invalid query parameters: {error}")).caused_by(error)
    })
}

pub(crate) fn parse_path<P>(parts: &RequestParts) -> FrameworkResult<P>
where
    P: DeserializeOwned,
{
    // Path captures arrive decoded as a map. Re-encode so the
    // urlencoded deserializer can apply the same string coercion
    // (numbers, booleans, enums) it uses for query parameters.
    let encoded_path = serde_urlencoded::to_string(&parts.path).map_err(|error| {
        FrameworkError::internal(format!("Failed to encode path parameters: {error}"))
            .caused_by(error)
    })?;
    serde_urlencoded::from_str::<P>(&encoded_path).map_err(|error| {
        FrameworkError::bad_request(format!("Invalid path parameters: {error}")).caused_by(error)
    })
}

pub(crate) fn validate_sources<B, Q, P>(body: &B, query: &Q, path: &P) -> FrameworkResult<()>
where
    B: Validate,
    Q: Validate,
    P: Validate,
{
    let mut errors = Vec::new();
    if let Err(error) = body.validate() {
        flatten_validation_errors(error, "body", &mut errors);
    }
    if let Err(error) = query.validate() {
        flatten_validation_errors(error, "query", &mut errors);
    }
    if let Err(error) = path.validate() {
        flatten_validation_errors(error, "path", &mut errors);
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(FrameworkError::validation_errors(errors))
    }
}

pub(crate) fn decode_json<B>(parts: &RequestParts) -> FrameworkResult<B>
where
    B: DeserializeOwned,
{
    // An absent body is treated as an empty JSON object so that
    // optional/default body fields keep working on read routes.
    let body = if parts.body.is_empty() {
        serde_json::from_slice::<B>(b"{}")
    } else {
        serde_json::from_slice::<B>(&parts.body)
    };
    body.map_err(|error| {
        FrameworkError::bad_request(format!("Invalid JSON body: {error}")).caused_by(error)
    })
}

pub(crate) fn ensure_media_type(
    parts: &RequestParts,
    expected: &str,
    required: bool,
) -> FrameworkResult<()> {
    match parts.content_type() {
        Some(actual) => {
            let actual = actual.split(';').next().unwrap_or(actual).trim();
            if actual.eq_ignore_ascii_case(expected) {
                Ok(())
            } else {
                Err(FrameworkError::unsupported_media_type(format!(
                    "Expected Content-Type '{expected}', got '{actual}'"
                )))
            }
        }
        None if required => Err(FrameworkError::unsupported_media_type(format!(
            "Missing Content-Type; expected '{expected}'"
        ))),
        None => Ok(()),
    }
}
