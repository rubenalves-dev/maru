use std::collections::HashMap;

use framework::prelude::*;
use validator::Validate;

#[operation_input]
#[derive(Debug, Validate)]
struct CreateInput {
    #[http(path)]
    id: u64,
    #[validate(length(min = 3, max = 200))]
    title: String,
    description: Option<String>,
}

#[test]
fn derive_records_field_names_and_sources() {
    let fields = <CreateInput as OperationInput>::input_fields();
    let names: Vec<&str> = fields.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["id", "title", "description"]);
    assert_eq!(fields[0].source, Some(InputSource::Path));
    assert_eq!(fields[1].source, None);
    assert_eq!(fields[2].source, None);
}

#[test]
fn resolve_input_applies_method_default() {
    // POST: unannotated fields go to the body.
    let table =
        resolve_input::<CreateInput>(HttpMethod::Post, Some("/projects/{id}/issues")).unwrap();
    assert_eq!(table.fields[0].source, InputSource::Path);
    assert_eq!(table.fields[1].source, InputSource::Body);
    assert_eq!(table.fields[2].source, InputSource::Body);

    // GET: unannotated fields go to the query.
    let table =
        resolve_input::<CreateInput>(HttpMethod::Get, Some("/projects/{id}/issues")).unwrap();
    assert_eq!(table.fields[0].source, InputSource::Path);
    assert_eq!(table.fields[1].source, InputSource::Query);
    assert_eq!(table.fields[2].source, InputSource::Query);

    // Route placeholder without a matching path field.
    assert!(resolve_input::<CreateInput>(HttpMethod::Get, Some("/items/{other}")).is_err());
    // Path field without a matching route placeholder.
    assert!(resolve_input::<CreateInput>(HttpMethod::Get, Some("/items")).is_err());
}

#[test]
fn extract_builds_input_from_path_and_body() {
    let parts = RequestParts::new(
        br#"{"title":"hello"}"#.to_vec(),
        None,
        HashMap::from([("id".to_string(), "7".to_string())]),
    );
    let input = <CreateInput as FromRequest>::from_request(parts).unwrap();
    assert_eq!(input.id, 7);
    assert_eq!(input.title, "hello");
    assert_eq!(input.description, None);
}

#[test]
fn extract_reads_query_fields_for_get() {
    // A GET operation: unannotated fields default to the query string.
    let table =
        resolve_input::<CreateInput>(HttpMethod::Get, Some("/projects/{id}/issues")).unwrap();
    let parts = RequestParts::new(
        br#"{}"#.to_vec(),
        Some("title=hello&description=world".to_string()),
        HashMap::from([("id".to_string(), "7".to_string())]),
    );
    let input: CreateInput = table.extract(&parts).unwrap();
    assert_eq!(input.id, 7);
    assert_eq!(input.title, "hello");
    assert_eq!(input.description.as_deref(), Some("world"));
}

#[test]
fn extract_rejects_field_supplied_outside_its_source() {
    let parts = RequestParts::new(
        br#"{"id": 3, "title":"hello"}"#.to_vec(),
        None,
        HashMap::new(),
    );
    let error = <CreateInput as FromRequest>::from_request(parts)
        .err()
        .unwrap();
    assert_eq!(error.status, 400);
}

#[test]
fn extract_reports_validation_errors() {
    let parts = RequestParts::new(
        br#"{"title":"no"}"#.to_vec(),
        None,
        HashMap::from([("id".to_string(), "1".to_string())]),
    );
    let error = <CreateInput as FromRequest>::from_request(parts)
        .err()
        .unwrap();
    assert_eq!(error.status, 422);
}

#[operation_input]
#[derive(Debug, PartialEq)]
struct UnitInput;

#[test]
fn unit_struct_input_is_supported() {
    assert!(<UnitInput as OperationInput>::input_fields().is_empty());
    let parts = RequestParts::new(Vec::new(), None, HashMap::new());
    let input =
        <UnitInput as FromRequest>::from_operation_request(parts, HttpMethod::Get, Some("/ping"))
            .unwrap();
    assert_eq!(input, UnitInput);
    let schema =
        <UnitInput as FromRequest>::request_schema_for_operation(HttpMethod::Get, Some("/ping"));
    assert!(schema.body.is_none());
    assert!(schema.query.is_none());
    assert!(schema.path.is_none());
}

#[operation_input]
#[derive(Debug)]
#[serde(rename_all = "camelCase")]
struct RenamedInput {
    #[http(path)]
    project_id: u64,
    #[serde(alias = "issueTitle")]
    title: String,
    #[serde(rename = "desc")]
    description: Option<String>,
}

#[test]
fn serde_renames_and_aliases_are_recorded_and_extracted() {
    let fields = <RenamedInput as OperationInput>::input_fields();
    assert_eq!(fields[0].name, "project_id");
    assert_eq!(fields[0].wire_name, "projectId");
    assert!(fields[0].aliases.is_empty());
    assert_eq!(fields[1].name, "title");
    assert_eq!(fields[1].wire_name, "title");
    assert_eq!(fields[1].aliases, ["issueTitle"]);
    assert_eq!(fields[2].name, "description");
    assert_eq!(fields[2].wire_name, "desc");

    let table =
        resolve_input::<RenamedInput>(HttpMethod::Post, Some("/projects/{projectId}/issues"))
            .unwrap();
    let parts = RequestParts::new(
        br#"{"issueTitle":"Renamed","desc":"works"}"#.to_vec(),
        None,
        HashMap::from([("projectId".to_string(), "42".to_string())]),
    );
    let input: RenamedInput = table.extract(&parts).unwrap();
    assert_eq!(input.project_id, 42);
    assert_eq!(input.title, "Renamed");
    assert_eq!(input.description.as_deref(), Some("works"));

    // Alias supplied in the wrong source must still be rejected.
    let bad_parts = RequestParts::new(
        br#"{"desc":"works"}"#.to_vec(),
        Some("issueTitle=wrong".to_string()),
        HashMap::from([("projectId".to_string(), "42".to_string())]),
    );
    let err = table.extract::<RenamedInput>(&bad_parts).err().unwrap();
    assert_eq!(err.status, 400);
}

#[test]
fn request_schema_for_operation_splits_sources() {
    let post_schema = <RenamedInput as FromRequest>::request_schema_for_operation(
        HttpMethod::Post,
        Some("/projects/{projectId}/issues"),
    );
    assert_eq!(post_schema.body_media_type, Some("application/json"));
    assert!(post_schema.query.is_none());
    let path_props = post_schema.path.unwrap()["properties"].clone();
    assert!(path_props.get("projectId").is_some());
    assert!(path_props.get("title").is_none());
    let body_props = post_schema.body.unwrap()["properties"].clone();
    assert!(body_props.get("title").is_some());
    assert!(body_props.get("desc").is_some());
    assert!(body_props.get("projectId").is_none());

    let get_schema = <RenamedInput as FromRequest>::request_schema_for_operation(
        HttpMethod::Get,
        Some("/projects/{projectId}/issues"),
    );
    assert!(get_schema.body.is_none());
    assert!(get_schema.body_media_type.is_none());
    let query_props = get_schema.query.unwrap()["properties"].clone();
    assert!(query_props.get("title").is_some());
    assert!(query_props.get("desc").is_some());
    assert!(query_props.get("projectId").is_none());
}

#[operation_input(serde = ::serde, schemars = ::schemars)]
#[derive(Debug)]
struct CustomPathsInput {
    #[allow(dead_code)]
    name: String,
}

#[test]
fn custom_serde_and_schemars_paths_compile() {
    let fields = <CustomPathsInput as OperationInput>::input_fields();
    assert_eq!(fields.len(), 1);
    assert_eq!(fields[0].wire_name, "name");
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
struct MalformedValidationInput {}

impl OperationInput for MalformedValidationInput {
    fn input_fields() -> Vec<InputField> {
        Vec::new()
    }

    fn validate_input(&self, _prefix: &str) -> FrameworkResult<()> {
        Err(FrameworkError::new(
            422,
            "validation_failed",
            "custom validation failure without details array",
        ))
    }
}

#[test]
fn malformed_validation_error_is_preserved_in_request_aggregation() {
    let parts = RequestParts::new(br#"{}"#.to_vec(), None, HashMap::new());
    let err = <Body<MalformedValidationInput> as FromRequest>::from_request(parts)
        .err()
        .unwrap();
    assert_eq!(err.status, 422);
    assert_eq!(err.code, "validation_failed");
}
