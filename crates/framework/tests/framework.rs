use std::{
    collections::HashMap,
    error::Error as StdError,
    net::SocketAddr,
    sync::{Arc, RwLock},
    time::Duration,
};

use async_trait::async_trait;
use axum::{
    body::{Body as AxumBody, to_bytes},
    http::{
        HeaderMap, HeaderValue, Method, Request as HttpRequest, StatusCode,
        header::{CONTENT_TYPE, WWW_AUTHENTICATE},
    },
    response::IntoResponse,
};
use framework::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use validator::{Validate, ValidationErrors};

struct Echo;

#[operation_input]
#[derive(Validate)]
struct EchoInput {}

#[derive(Serialize, JsonSchema)]
struct EchoOutput {}

impl Operation for Echo {
    type Input = Body<EchoInput>;
    type Output = EchoOutput;
}

struct EchoHandler;

#[async_trait]
impl Handler<Echo> for EchoHandler {
    async fn handle(&self, _ctx: &Context, _input: Body<EchoInput>) -> FrameworkResult<EchoOutput> {
        Ok(EchoOutput {})
    }
}

struct FailHandler;

#[async_trait]
impl Handler<Echo> for FailHandler {
    async fn handle(&self, _ctx: &Context, _input: Body<EchoInput>) -> FrameworkResult<EchoOutput> {
        Err(FrameworkError::not_found("missing"))
    }
}

fn echo(id: &str, method: HttpMethod, path: &str) -> OperationDef<Echo> {
    OperationDef::new(id).http(method, path)
}

#[test]
fn duplicate_path_and_method_is_rejected() {
    let mut app = Application::new();

    app.query(echo("items.get", HttpMethod::Get, "/items"), EchoHandler)
        .unwrap();

    let error = app
        .query(echo("items.other", HttpMethod::Get, "/items"), EchoHandler)
        .err()
        .unwrap();

    assert_eq!(error.status, 409);
    assert_eq!(error.code, "route_collision");

    // The same path with another method is a different route.
    app.command(
        echo("items.create", HttpMethod::Post, "/items"),
        EchoHandler,
    )
    .unwrap();
}

#[test]
fn command_and_query_require_matching_http_methods() {
    let mut app = Application::new();

    let error = app
        .command(echo("items.get", HttpMethod::Get, "/items"), EchoHandler)
        .err()
        .unwrap();
    assert_eq!(error.status, 400);
    assert_eq!(error.code, "invalid_operation_http");

    let error = app
        .query(
            echo("items.delete", HttpMethod::Delete, "/items"),
            EchoHandler,
        )
        .err()
        .unwrap();
    assert_eq!(error.status, 400);
    assert_eq!(error.code, "invalid_operation_http");

    app.query(echo("items.get", HttpMethod::Get, "/items"), EchoHandler)
        .unwrap();
    app.command(
        echo("items.delete", HttpMethod::Delete, "/items"),
        EchoHandler,
    )
    .unwrap();

    app.command(
        OperationDef::<Echo>::new("items.internal_command"),
        EchoHandler,
    )
    .unwrap();
    app.query(
        OperationDef::<Echo>::new("items.internal_query"),
        EchoHandler,
    )
    .unwrap();
}

#[test]
fn context_exposes_request_data_and_identity() {
    let ctx = Context::builder("items.get")
        .method(Method::POST)
        .path("/items")
        .header("authorization", "Bearer token")
        .build();

    assert_eq!(ctx.method(), &Method::POST);
    assert_eq!(ctx.path(), "/items");
    assert_eq!(ctx.header("authorization"), Some("Bearer token"));

    ctx.set_principal(Principal::new("user-1"));
    ctx.set_tenant(Tenant::new("acme"));
    ctx.insert_extension(42u64);

    assert_eq!(ctx.principal().unwrap().as_str(), "user-1");
    assert_eq!(ctx.tenant().unwrap().as_str(), "acme");
    assert_eq!(ctx.extension::<u64>(), Some(42));
    assert!(!ctx.is_cancelled());
}

#[test]
fn with_state_after_clone_shadows_only_that_context() {
    #[derive(PartialEq, Debug)]
    struct Counter(u32);

    let base = Context::builder("items.get").state(Counter(1)).build();

    // The clone shares the state map, so this used to panic via
    // `Arc::get_mut(...).expect(..)`.
    let overridden = base.clone().with_state(Counter(2));
    assert_eq!(overridden.state::<Counter>().unwrap(), &Counter(2));
    assert_eq!(base.state::<Counter>().unwrap(), &Counter(1));

    // Installing a new type on a shared context works too, and does not
    // leak back into the original context.
    let with_extra = base.clone().with_state("extra".to_string());
    assert_eq!(with_extra.state::<String>().unwrap(), "extra");
    assert!(base.state::<String>().is_err());
}

#[test]
#[should_panic(expected = "missing required state type:")]
fn context_builder_require_state_without_value_panics() {
    struct Needed;

    let _ctx = Context::builder("items.get")
        .require_state::<Needed>()
        .build();
}

#[test]
fn context_builder_require_state_satisfied_by_state_in_any_order() {
    #[derive(PartialEq, Debug)]
    struct Counter(u32);

    let ctx = Context::builder("items.get")
        .require_state::<Counter>()
        .state(Counter(3))
        .build();
    assert_eq!(ctx.state::<Counter>().unwrap(), &Counter(3));

    let ctx = Context::builder("items.get")
        .state(Counter(4))
        .require_state::<Counter>()
        .build();
    assert_eq!(ctx.state::<Counter>().unwrap(), &Counter(4));
}

#[test]
fn validate_state_reports_missing_required_state() {
    struct RequiredStore;

    let mut app = Application::new();
    app.query(
        echo("items.get", HttpMethod::Get, "/items").requires_state::<RequiredStore>(),
        EchoHandler,
    )
    .unwrap();

    let error = app.validate_state().err().unwrap();
    assert_eq!(error.status, 500);
    assert_eq!(error.code, "missing_application_state");
    assert!(error.message.contains("items.get"), "{error:?}");
    assert!(error.message.contains("RequiredStore"), "{error:?}");

    // Order-independent: state may be registered after the operation.
    app.state(RequiredStore);
    app.validate_state().unwrap();
}

#[test]
#[should_panic(expected = "missing application state")]
fn router_panics_when_required_state_is_missing() {
    struct RequiredStore;

    let mut app = Application::new();
    app.query(
        echo("items.get", HttpMethod::Get, "/items").requires_state::<RequiredStore>(),
        EchoHandler,
    )
    .unwrap();

    let _router = HttpServer::new(app).router();
}

#[test]
fn context_cancellation_and_deadline() {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    let ctx = Context::builder("items.get").deadline(deadline).build();

    assert!(!ctx.is_cancelled());
    assert_eq!(ctx.deadline(), Some(deadline));
    assert!(ctx.remaining().unwrap() <= Duration::from_secs(60));

    ctx.token().cancel();
    assert!(ctx.is_cancelled());
    assert!(ctx.check_cancelled().is_err());
}

#[tokio::test]
async fn cancellation_token_stops_pending_work() {
    let token = CancellationToken::new();
    let child = token.clone();

    let worker = tokio::spawn(async move {
        child
            .run_until_cancelled(async {
                tokio::time::sleep(Duration::from_secs(60)).await;
                1u8
            })
            .await
    });

    token.cancel();
    assert_eq!(worker.await.unwrap(), None);
}

#[derive(Debug, Clone)]
struct TestClaims {
    principal: Principal,
    tenant: Tenant,
    role: TestRole,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum TestRole {
    Viewer,
    Member,
    Admin,
}

impl AuthClaims for TestClaims {
    fn principal(&self) -> Principal {
        self.principal.clone()
    }

    fn tenant(&self) -> Option<Tenant> {
        Some(self.tenant.clone())
    }
}

impl HasRole for TestClaims {
    type Role = TestRole;

    fn role(&self) -> TestRole {
        self.role
    }
}

fn test_claims(role: TestRole) -> TestClaims {
    TestClaims {
        principal: Principal::new("user-1"),
        tenant: Tenant::new("acme"),
        role,
    }
}

#[derive(Clone, Default)]
struct TestAuthState {
    tokens: HashMap<String, TestClaims>,
}

fn test_auth_middleware() -> Middleware {
    bearer_auth(|ctx, token| {
        Box::pin(async move {
            ctx.state::<TestAuthState>()?
                .tokens
                .get(token)
                .cloned()
                .ok_or_else(|| FrameworkError::unauthorized("invalid API token"))
        })
    })
}

#[tokio::test]
async fn bearer_auth_sets_identity_from_valid_token() {
    let mut state = TestAuthState::default();
    state
        .tokens
        .insert("ok".into(), test_claims(TestRole::Admin));
    let ctx = Context::builder("protected")
        .state(state)
        .header("authorization", "Bearer ok")
        .build();
    let info = OperationInfo::new("protected");
    let next: Next<'_> = Box::new(|ctx| {
        Box::pin(async move {
            assert_eq!(ctx.principal().unwrap().as_str(), "user-1");
            assert_eq!(ctx.tenant().unwrap().as_str(), "acme");
            assert_eq!(
                ctx.extension::<TestClaims>().unwrap().principal.as_str(),
                "user-1"
            );
            Ok(OperationResponse::new(StatusCode::OK, None))
        })
    });

    let result = test_auth_middleware()(&info, ctx, next).await;
    assert_eq!(result.unwrap().status, StatusCode::OK);
}

#[tokio::test]
async fn bearer_auth_rejects_missing_header_with_challenge() {
    let ctx = Context::builder("protected").build();
    let info = OperationInfo::new("protected");
    let next: Next<'_> = Box::new(|_| Box::pin(async { unreachable!() }));

    let error = test_auth_middleware()(&info, ctx, next).await.unwrap_err();

    assert_eq!(error.status, 401);
    assert!(
        error
            .headers
            .iter()
            .any(|(name, value)| { name == WWW_AUTHENTICATE && value.as_bytes() == b"Bearer" })
    );
}

#[tokio::test]
async fn bearer_auth_skips_public_operations() {
    let mut info = OperationInfo::new("system.health");
    info.is_public = true;
    let ctx = Context::builder("system.health").build();
    let next: Next<'_> = Box::new(|ctx| {
        Box::pin(async move {
            assert!(ctx.principal().is_none());
            Ok(OperationResponse::new(StatusCode::OK, None))
        })
    });

    let result = test_auth_middleware()(&info, ctx, next).await;
    assert_eq!(result.unwrap().status, StatusCode::OK);
}

#[test]
fn claims_returns_inserted_claims_or_401() {
    let ctx = Context::builder("protected")
        .extension(test_claims(TestRole::Member))
        .build();
    assert_eq!(
        ctx.claims::<TestClaims>().unwrap().principal.as_str(),
        "user-1"
    );

    let ctx = Context::builder("protected").build();
    let error = ctx.claims::<TestClaims>().unwrap_err();
    assert_eq!(error.status, 401);
    assert_eq!(error.code, "unauthorized");
}

#[test]
fn require_principal_and_tenant_return_values_or_401() {
    let ctx = Context::builder("protected")
        .principal(Principal::new("user-1"))
        .tenant(Tenant::new("acme"))
        .build();
    assert_eq!(ctx.require_principal().unwrap().as_str(), "user-1");
    assert_eq!(ctx.require_tenant().unwrap().as_str(), "acme");

    let ctx = Context::builder("protected").build();
    assert_eq!(ctx.require_principal().unwrap_err().status, 401);
    assert_eq!(ctx.require_tenant().unwrap_err().status, 401);
}

#[test]
fn require_role_gates_by_minimum_role() {
    let ctx = |role| {
        Context::builder("protected")
            .extension(test_claims(role))
            .build()
    };

    ctx(TestRole::Admin)
        .require_role::<TestClaims>(TestRole::Admin)
        .unwrap();
    ctx(TestRole::Member)
        .require_role::<TestClaims>(TestRole::Viewer)
        .unwrap();

    let error = ctx(TestRole::Viewer)
        .require_role::<TestClaims>(TestRole::Admin)
        .unwrap_err();
    assert_eq!(error.status, 403);
    assert_eq!(error.message, "requires Admin role or higher");

    // Missing claims are unauthenticated (401), not forbidden (403).
    let ctx = Context::builder("protected").build();
    let error = ctx
        .require_role::<TestClaims>(TestRole::Viewer)
        .unwrap_err();
    assert_eq!(error.status, 401);
}

#[tokio::test]
async fn require_role_policy_rejects_lower_role_and_allows_higher() {
    let info = OperationInfo::new("protected");
    let next: Next<'_> =
        Box::new(|_| Box::pin(async { Ok(OperationResponse::new(StatusCode::OK, None)) }));

    let viewer = Context::builder("protected")
        .extension(test_claims(TestRole::Viewer))
        .build();
    let error = require_role::<TestClaims>(TestRole::Admin)(&info, viewer, next)
        .await
        .unwrap_err();
    assert_eq!(error.status, 403);

    let next: Next<'_> =
        Box::new(|_| Box::pin(async { Ok(OperationResponse::new(StatusCode::OK, None)) }));
    let admin = Context::builder("protected")
        .extension(test_claims(TestRole::Admin))
        .build();
    let result = require_role::<TestClaims>(TestRole::Admin)(&info, admin, next).await;
    assert_eq!(result.unwrap().status, StatusCode::OK);
}

#[tokio::test]
async fn require_tenant_policy_rejects_missing_tenant_with_401() {
    let info = OperationInfo::new("protected");
    let next: Next<'_> = Box::new(|_| Box::pin(async { unreachable!() }));
    let ctx = Context::builder("protected").build();

    let error = require_tenant()(&info, ctx, next).await.unwrap_err();
    assert_eq!(error.status, 401);
}

#[test]
fn operation_definition_public_flag_is_preserved() {
    let mut app = Application::new();
    app.query(
        echo("system.health", HttpMethod::Get, "/health").public(),
        EchoHandler,
    )
    .unwrap();

    assert!(app.operation_docs()[0].is_public);
}

#[operation_input]
#[derive(Debug, Validate)]
struct SearchQuery {
    limit: Option<usize>,
    in_stock: Option<bool>,
}

#[operation_input]
#[derive(Debug, Validate)]
struct NumericBody {
    limit: usize,
}

#[operation_input]
#[derive(Debug, Validate)]
struct SkuQuery {
    sku: Option<String>,
}

#[operation_input]
#[derive(Debug, Validate)]
struct BodyA {
    a: i32,
}

#[operation_input]
#[derive(Debug, Validate)]
struct QueryA {
    a: Option<i32>,
}

#[operation_input]
#[derive(Debug, Validate)]
struct IdPath {
    id: usize,
}

fn parts(body: &[u8], query: Option<&str>) -> RequestParts {
    RequestParts {
        body: body.to_vec(),
        query: query.map(str::to_owned),
        path: HashMap::new(),
        headers: HeaderMap::new(),
    }
}

fn parts_with_content_type(content_type: &str, body: &[u8]) -> RequestParts {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_str(content_type).unwrap());
    RequestParts {
        body: body.to_vec(),
        query: None,
        path: HashMap::new(),
        headers,
    }
}

#[test]
fn query_values_are_coerced_to_numbers_and_booleans() {
    let request =
        Request::<Empty, SearchQuery>::from_request(parts(b"", Some("limit=5&in_stock=true")))
            .unwrap();

    assert_eq!(request.query.limit, Some(5));
    assert_eq!(request.query.in_stock, Some(true));
}

#[test]
fn numeric_looking_strings_stay_strings() {
    let request = Request::<Empty, SkuQuery>::from_request(parts(b"", Some("sku=12345"))).unwrap();

    assert_eq!(request.query.sku.as_deref(), Some("12345"));
}

#[test]
fn body_numbers_still_work() {
    let request = Request::<NumericBody>::from_request(parts(br#"{"limit":5}"#, None)).unwrap();

    assert_eq!(request.body.limit, 5);
}

#[test]
fn query_cannot_override_a_body_field() {
    let request =
        Request::<BodyA, QueryA>::from_request(parts(br#"{"a":1}"#, Some("a=9"))).unwrap();

    assert_eq!(request.body.a, 1);
    assert_eq!(request.query.a, Some(9));
}

#[test]
fn path_values_are_typed() {
    let mut path = HashMap::new();
    path.insert("id".to_string(), "7".to_string());

    let request = Request::<Empty, Empty, IdPath>::from_request(RequestParts {
        body: Vec::new(),
        query: None,
        path,
        headers: HeaderMap::new(),
    })
    .unwrap();

    assert_eq!(request.path.id, 7);
}

#[derive(Debug, Deserialize, JsonSchema)]
struct IntList(Vec<i32>);

impl OperationInput for IntList {
    fn input_fields() -> Vec<InputField> {
        Vec::new()
    }
}

impl Validate for IntList {
    fn validate(&self) -> Result<(), ValidationErrors> {
        Ok(())
    }
}

#[test]
fn non_object_bodies_are_accepted() {
    let request = Request::<IntList>::from_request(parts(b"[1,2,3]", None)).unwrap();
    assert_eq!(request.body.0, vec![1, 2, 3]);
}

#[test]
fn empty_body_satisfies_an_empty_body_type() {
    let request = Request::<Empty, Empty, Empty>::from_request(parts(b"", None)).unwrap();
    let _ = request;
}

#[test]
fn invalid_query_is_a_bad_request() {
    let error =
        Request::<Empty, SearchQuery>::from_request(parts(b"", Some("limit=abc"))).unwrap_err();

    assert_eq!(error.status, 400);
    assert!(StdError::source(&error).is_some());
}

#[operation_input]
#[derive(Debug, Validate)]
struct FormInput {
    #[validate(length(min = 2))]
    name: String,
    count: Option<u32>,
}

#[test]
fn form_bodies_are_decoded() {
    let request = FormBody::<FormInput>::from_request(parts_with_content_type(
        "application/x-www-form-urlencoded",
        b"name=alice&count=3",
    ))
    .unwrap();
    assert_eq!(request.body.name, "alice");
    assert_eq!(request.body.count, Some(3));
}

#[test]
fn form_body_validation_and_media_type_are_enforced() {
    let error = FormBody::<FormInput>::from_request(parts_with_content_type(
        "application/x-www-form-urlencoded",
        b"name=a",
    ))
    .unwrap_err();
    assert_eq!(error.status, 422);
    assert_eq!(error.details["errors"][0]["field"], "body.name");

    let error = FormBody::<FormInput>::from_request(parts_with_content_type(
        "application/json",
        b"name=alice",
    ))
    .unwrap_err();
    assert_eq!(error.status, 415);
    assert_eq!(error.code, "unsupported_media_type");
}

#[test]
fn multipart_bodies_expose_fields_and_files() {
    let boundary = "----testboundary";
    let body = format!(
        "--{b}\r\nContent-Disposition: form-data; name=\"title\"\r\n\r\nhello\r\n--{b}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.txt\"\r\nContent-Type: text/plain\r\n\r\nfile-contents\r\n--{b}--\r\n",
        b = boundary
    );
    let request = MultipartBody::from_request(parts_with_content_type(
        &format!("multipart/form-data; boundary={boundary}"),
        body.as_bytes(),
    ))
    .unwrap();
    assert_eq!(
        request.body.fields.get("title").map(String::as_str),
        Some("hello")
    );
    assert_eq!(request.body.files.len(), 1);
    assert_eq!(request.body.files[0].file_name.as_deref(), Some("a.txt"));
    assert_eq!(
        request.body.files[0].content_type.as_deref(),
        Some("text/plain")
    );
    assert_eq!(request.body.files[0].bytes, b"file-contents");
}

#[test]
fn multipart_requires_a_boundary() {
    let error =
        MultipartBody::from_request(parts_with_content_type("multipart/form-data", b"ignored"))
            .unwrap_err();
    assert_eq!(error.status, 400);
}

#[test]
fn raw_bodies_are_passed_through() {
    let request = Raw::from_request(parts_with_content_type(
        "application/octet-stream",
        b"\x00\x01\x02",
    ))
    .unwrap();
    assert_eq!(request.body.0, vec![0, 1, 2]);
}

struct FormOp;
impl Operation for FormOp {
    type Input = FormBody<FormInput>;
    type Output = DocOut;
}
struct FormHandler;
#[async_trait]
impl Handler<FormOp> for FormHandler {
    async fn handle(&self, _ctx: &Context, _input: FormBody<FormInput>) -> FrameworkResult<DocOut> {
        Ok(DocOut { ok: true })
    }
}

#[test]
fn openapi_uses_the_body_media_type() {
    let mut app = Application::new();
    app.command(
        OperationDef::<FormOp>::new("form.submit").http(HttpMethod::Post, "/form"),
        FormHandler,
    )
    .unwrap();
    let spec = app.openapi(&DocsConfig::new("T", "1"));
    let content = &spec["paths"]["/form"]["post"]["requestBody"]["content"];
    assert!(content["application/x-www-form-urlencoded"]["schema"].is_object());
    assert!(content.get("application/json").is_none());
}

#[tokio::test]
async fn head_falls_back_to_get_and_strips_the_body() {
    use tower::ServiceExt;

    let mut app = Application::new();
    app.query(echo("items.get", HttpMethod::Get, "/items"), EchoHandler)
        .unwrap();
    let router = HttpServer::new(app).router();

    let request = HttpRequest::builder()
        .method(Method::HEAD)
        .uri("/items")
        .body(AxumBody::empty())
        .unwrap();
    let response = router.oneshot(request).await.unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert!(bytes.is_empty());
}

#[test]
fn head_and_options_can_be_registered_explicitly() {
    assert!(HttpMethod::Head.matches(&Method::HEAD));
    assert!(HttpMethod::Options.matches(&Method::OPTIONS));
    assert_eq!(HttpMethod::Head.to_string(), "HEAD");
    assert_eq!(HttpMethod::Options.to_string(), "OPTIONS");

    let mut app = Application::new();
    app.query(echo("items.head", HttpMethod::Head, "/items"), EchoHandler)
        .unwrap();
    app.query(
        echo("items.options", HttpMethod::Options, "/items"),
        EchoHandler,
    )
    .unwrap();
}

#[tokio::test]
async fn cors_config_restricts_origin_and_allows_credentials() {
    use tower::ServiceExt;

    let mut app = Application::new();
    app.query(echo("items.get", HttpMethod::Get, "/items"), EchoHandler)
        .unwrap();
    let router = HttpServer::new(app)
        .cors(
            CorsConfig::new()
                .allow_origin(HeaderValue::from_static("https://app.example.com"))
                .allow_methods([Method::GET])
                .allow_headers([CONTENT_TYPE])
                .allow_credentials(true),
        )
        .router();

    let request = HttpRequest::builder()
        .method(Method::GET)
        .uri("/items")
        .header("origin", "https://app.example.com")
        .body(AxumBody::empty())
        .unwrap();
    let response = router.oneshot(request).await.unwrap();

    assert_eq!(
        response.headers()["access-control-allow-origin"],
        "https://app.example.com"
    );
    assert_eq!(
        response.headers()["access-control-allow-credentials"],
        "true"
    );
}

#[test]
#[should_panic(expected = "wildcard origin")]
fn cors_rejects_wildcard_origin_with_credentials() {
    let _ = HttpServer::new(Application::new())
        .cors(
            CorsConfig::new()
                .allow_origin(HeaderValue::from_static("*"))
                .allow_credentials(true),
        )
        .router();
}

#[tokio::test]
async fn error_response_carries_headers_details_and_source() {
    let error = FrameworkError::unauthorized("invalid token")
        .header("www-authenticate", "Bearer")
        .unwrap()
        .detail("hint", json!("use a tenant token"))
        .caused_by(std::io::Error::other("token store unavailable"));

    assert_eq!(
        StdError::source(&error).unwrap().to_string(),
        "token store unavailable"
    );

    let response = error.into_response();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(response.headers()["www-authenticate"], "Bearer");

    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["code"], "unauthorized");
    assert_eq!(body["message"], "invalid token");
    assert_eq!(body["hint"], "use a tenant token");
}

#[test]
fn validation_errors_build_a_structured_422() {
    let error = FrameworkError::validation_errors([("title", "is required")]);

    assert_eq!(error.status, 422);
    assert_eq!(error.code, "validation_failed");
    assert_eq!(error.details["errors"][0]["field"], "title");
    assert_eq!(error.details["errors"][0]["message"], "is required");
}

#[tokio::test]
async fn error_details_cannot_override_code_and_message() {
    let error = FrameworkError::not_found("missing")
        .detail("code", json!("spoofed"))
        .detail("message", json!("spoofed"));
    let response = error.into_response();

    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["code"], "not_found");
    assert_eq!(body["message"], "missing");
}

#[tokio::test]
async fn request_id_is_added_to_success_and_failure_responses() {
    use tower::ServiceExt;

    let request_id = Uuid::new_v4();
    let expected = request_id.to_string();
    let mut app = Application::new();
    app.query(echo("items.get", HttpMethod::Get, "/items"), EchoHandler)
        .unwrap();
    app.command(
        echo("items.fail", HttpMethod::Post, "/items/fail"),
        FailHandler,
    )
    .unwrap();
    let router = HttpServer::new(app).router();

    let success = router
        .clone()
        .oneshot(
            HttpRequest::builder()
                .method(Method::GET)
                .uri("/items")
                .header(REQUEST_ID_HEADER, &expected)
                .body(AxumBody::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let failure = router
        .oneshot(
            HttpRequest::builder()
                .method(Method::POST)
                .uri("/items/fail")
                .header(REQUEST_ID_HEADER, &expected)
                .header("content-type", "application/json")
                .body(AxumBody::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(success.headers()["x-request-id"], expected);
    assert_eq!(failure.headers()["x-request-id"], expected);
}

#[tokio::test]
async fn request_observer_and_headers_cover_success() {
    use tower::ServiceExt;

    let seen = Arc::new(RwLock::new(Vec::new()));
    let seen_for_observer = seen.clone();

    let mut app = Application::new();
    app.command(echo("items.echo", HttpMethod::Post, "/items"), EchoHandler)
        .unwrap();
    let router = HttpServer::new(app)
        .observer(move |metrics: &RequestMetrics| {
            seen_for_observer.write().unwrap().push(metrics.clone());
        })
        .router();

    let inbound = Uuid::new_v4();
    let request = HttpRequest::builder()
        .method(Method::POST)
        .uri("/items")
        .header(REQUEST_ID_HEADER, inbound.to_string())
        .header("content-type", "application/json")
        .body(AxumBody::from("{}"))
        .unwrap();
    let response = router.oneshot(request).await.unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[REQUEST_ID_HEADER], inbound.to_string());

    let metrics = seen.read().unwrap().clone();
    assert_eq!(metrics.len(), 1);
    assert_eq!(metrics[0].request_id, inbound);
    assert_eq!(metrics[0].operation_id.as_deref(), Some("items.echo"));
    assert_eq!(metrics[0].method, Method::POST);
    assert_eq!(metrics[0].path, "/items");
    assert_eq!(metrics[0].status, 200);
    assert!(metrics[0].error_code.is_none());
}

#[tokio::test]
async fn request_observer_sees_error_code_and_request_id() {
    use tower::ServiceExt;

    let seen = Arc::new(RwLock::new(Vec::new()));
    let seen_for_observer = seen.clone();

    let mut app = Application::new();
    app.command(echo("items.fail", HttpMethod::Post, "/items"), FailHandler)
        .unwrap();
    let router = HttpServer::new(app)
        .observer(move |metrics: &RequestMetrics| {
            seen_for_observer.write().unwrap().push(metrics.clone());
        })
        .router();

    let request = HttpRequest::builder()
        .method(Method::POST)
        .uri("/items")
        .header("content-type", "application/json")
        .body(AxumBody::from("{}"))
        .unwrap();
    let response = router.oneshot(request).await.unwrap();

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let header = response.headers()[REQUEST_ID_HEADER]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(Uuid::parse_str(&header).is_ok());

    let metrics = seen.read().unwrap().clone();
    assert_eq!(metrics.len(), 1);
    assert_eq!(metrics[0].status, 404);
    assert_eq!(metrics[0].error_code.as_deref(), Some("not_found"));
    assert_eq!(metrics[0].request_id.to_string(), header);
}

#[tokio::test]
async fn early_method_not_allowed_carries_request_id_and_metrics() {
    use tower::ServiceExt;

    let seen = Arc::new(RwLock::new(Vec::new()));
    let seen_for_observer = seen.clone();

    let mut app = Application::new();
    app.query(echo("items.get", HttpMethod::Get, "/items"), EchoHandler)
        .unwrap();
    let router = HttpServer::new(app)
        .observer(move |metrics: &RequestMetrics| {
            seen_for_observer.write().unwrap().push(metrics.clone());
        })
        .router();

    let request = HttpRequest::builder()
        .method(Method::POST)
        .uri("/items")
        .body(AxumBody::empty())
        .unwrap();
    let response = router.oneshot(request).await.unwrap();

    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert!(response.headers().contains_key(REQUEST_ID_HEADER));

    let metrics = seen.read().unwrap().clone();
    assert_eq!(metrics.len(), 1);
    assert_eq!(metrics[0].status, 405);
    assert_eq!(metrics[0].operation_id, None);
    assert_eq!(metrics[0].error_code.as_deref(), Some("method_not_allowed"));
}

#[derive(Serialize, JsonSchema)]
struct DocOut {
    ok: bool,
}

struct DocOp;
impl Operation for DocOp {
    type Input = Body<Empty>;
    type Output = DocOut;
}
struct DocHandler;
#[async_trait]
impl Handler<DocOp> for DocHandler {
    async fn handle(&self, _ctx: &Context, _input: Body<Empty>) -> FrameworkResult<DocOut> {
        Ok(DocOut { ok: true })
    }
}

#[tokio::test]
async fn middleware_runs_around_the_handler_and_sees_the_result() {
    let calls = Arc::new(RwLock::new(Vec::new()));

    let calls_outer = calls.clone();
    let outer = middleware(move |_info, ctx, next| {
        let calls = calls_outer.clone();
        Box::pin(async move {
            calls.write().unwrap().push("global.before");
            let mut result = next(ctx).await;
            if let Ok(response) = &mut result {
                response.status = StatusCode::ACCEPTED;
                response
                    .headers
                    .insert("x-after", "global".parse().unwrap());
            }
            calls.write().unwrap().push("global.after");
            result
        })
    });

    let calls_inner = calls.clone();
    let inner = middleware(move |_info, ctx, next| {
        let calls = calls_inner.clone();
        Box::pin(async move {
            calls.write().unwrap().push("op.before");
            let result = next(ctx).await;
            calls.write().unwrap().push("op.after");
            result
        })
    });

    let mut app = Application::new();
    app.around(move |info, ctx, next| {
        let outer = outer.clone();
        Box::pin(async move { outer(info, ctx, next).await })
    });
    app.command(
        echo("items.echo", HttpMethod::Post, "/items").middleware(inner),
        EchoHandler,
    )
    .unwrap();

    use tower::ServiceExt;

    let router = HttpServer::new(app).router();
    let response = router
        .oneshot(
            HttpRequest::builder()
                .method(Method::POST)
                .uri("/items")
                .header("content-type", "application/json")
                .body(AxumBody::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::ACCEPTED);
    assert_eq!(response.headers()["x-after"], "global");
    assert_eq!(
        *calls.read().unwrap(),
        ["global.before", "op.before", "op.after", "global.after"]
    );
}

#[test]
fn openapi_includes_security_and_explicit_responses() {
    let mut app = Application::new();
    app.query(
        OperationDef::<DocOp>::new("items.list")
            .http(HttpMethod::Get, "/items")
            .secured_by("bearerAuth")
            .response(401, "Unauthorized")
            .response(403, "Forbidden"),
        DocHandler,
    )
    .unwrap();
    app.public_query(
        OperationDef::<DocOp>::new("health").http(HttpMethod::Get, "/health"),
        DocHandler,
    )
    .unwrap();

    let spec = app.openapi(
        &DocsConfig::new("T", "1").bearer_auth(
            SecurityScheme::bearer("bearerAuth")
                .bearer_format("JWT")
                .description("token"),
        ),
    );

    let schemes = &spec["components"]["securitySchemes"]["bearerAuth"];
    assert_eq!(schemes["type"], "http");
    assert_eq!(schemes["scheme"], "bearer");
    assert_eq!(schemes["bearerFormat"], "JWT");

    let op = &spec["paths"]["/items"]["get"];
    assert_eq!(op["security"][0]["bearerAuth"], json!([]));
    assert!(op["responses"].get("200").is_some());
    assert!(op["responses"].get("401").is_some());
    assert!(op["responses"].get("403").is_some());
    assert!(op["responses"].get("500").is_none()); // not hardcoded

    let public = &spec["paths"]["/health"]["get"];
    assert_eq!(public["security"], json!([]));
    assert!(public["responses"].get("400").is_none());
}

#[derive(Serialize, JsonSchema)]
struct CreatedBody {
    id: u64,
}
struct CreatedOp;
impl Operation for CreatedOp {
    type Input = Body<Empty>;
    type Output = Created<CreatedBody>;
}
struct CreatedHandler;
#[async_trait]
impl Handler<CreatedOp> for CreatedHandler {
    async fn handle(
        &self,
        _ctx: &Context,
        _input: Body<Empty>,
    ) -> FrameworkResult<Created<CreatedBody>> {
        Ok(Created(CreatedBody { id: 1 }))
    }
}

#[test]
fn openapi_uses_typed_response_status() {
    let mut app = Application::new();
    app.command(
        OperationDef::<CreatedOp>::new("items.create").http(HttpMethod::Post, "/items"),
        CreatedHandler,
    )
    .unwrap();
    let spec = app.openapi(&DocsConfig::new("T", "1"));
    let responses = &spec["paths"]["/items"]["post"]["responses"];
    assert!(responses.get("201").is_some());
    assert!(responses.get("200").is_none());
}

#[operation_input]
#[derive(Debug, Validate)]
struct ValidatedBody {
    #[validate(length(min = 3, max = 5))]
    title: String,
    #[validate(range(min = 1, max = 10))]
    priority: u8,
}

#[operation_input]
#[derive(Debug, Validate)]
struct ValidatedQuery {
    #[validate(range(min = 1, max = 100))]
    limit: Option<usize>,
}

#[operation_input]
#[derive(Debug, Validate)]
struct ValidatedPath {
    #[validate(range(min = 1, max = 9))]
    id: u64,
}

#[test]
fn validation_errors_are_structured_422s_with_field_paths() {
    let error =
        Request::<ValidatedBody>::from_request(parts(br#"{"title":"x","priority":50}"#, None))
            .unwrap_err();

    assert_eq!(error.status, 422);
    assert_eq!(error.code, "validation_failed");
    let errors = error.details["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 2);
    assert!(errors.iter().any(|e| {
        e["field"] == "body.title" && e["message"] == "must have length between 3 and 5"
    }));
    assert!(
        errors.iter().any(|e| {
            e["field"] == "body.priority" && e["message"] == "must be between 1 and 10"
        })
    );
}

#[test]
fn validation_collects_errors_across_body_and_query() {
    let error = Request::<ValidatedBody, ValidatedQuery>::from_request(parts(
        br#"{"title":"x","priority":1}"#,
        Some("limit=100000"),
    ))
    .unwrap_err();

    assert_eq!(error.status, 422);
    let errors = error.details["errors"].as_array().unwrap();
    assert!(errors.iter().any(|e| e["field"] == "body.title"));
    assert!(errors.iter().any(|e| e["field"] == "query.limit"));
}

#[test]
fn optional_fields_skip_validation_when_absent() {
    let request = Request::<Empty, ValidatedQuery>::from_request(parts(b"", None)).unwrap();
    assert_eq!(request.query.limit, None);
}

#[test]
fn out_of_range_query_is_rejected_not_clamped() {
    let error = Request::<Empty, ValidatedQuery>::from_request(parts(b"", Some("limit=100000")))
        .unwrap_err();

    assert_eq!(error.status, 422);
    assert_eq!(error.details["errors"][0]["field"], "query.limit");
    assert_eq!(
        error.details["errors"][0]["message"],
        "must be between 1 and 100"
    );
}

#[test]
fn path_validation_uses_path_field_prefix() {
    let mut path = HashMap::new();
    path.insert("id".to_string(), "42".to_string());

    let error = Request::<Empty, Empty, ValidatedPath>::from_request(RequestParts {
        body: Vec::new(),
        query: None,
        path,
        headers: HeaderMap::new(),
    })
    .unwrap_err();

    assert_eq!(error.status, 422);
    assert_eq!(error.details["errors"][0]["field"], "path.id");
}

struct ValidationDocOp;
impl Operation for ValidationDocOp {
    type Input = BodyQuery<ValidatedBody, ValidatedQuery>;
    type Output = DocOut;
}
struct ValidationDocHandler;
#[async_trait]
impl Handler<ValidationDocOp> for ValidationDocHandler {
    async fn handle(
        &self,
        _ctx: &Context,
        _input: BodyQuery<ValidatedBody, ValidatedQuery>,
    ) -> FrameworkResult<DocOut> {
        Ok(DocOut { ok: true })
    }
}

#[test]
fn openapi_emits_validation_constraints() {
    let mut app = Application::new();
    app.command(
        OperationDef::<ValidationDocOp>::new("items.validate").http(HttpMethod::Post, "/items"),
        ValidationDocHandler,
    )
    .unwrap();
    let spec = app.openapi(&DocsConfig::new("T", "1"));

    let body_schema = &spec["components"]["schemas"]["ValidatedBody"]["properties"];
    assert_eq!(body_schema["title"]["minLength"], 3);
    assert_eq!(body_schema["title"]["maxLength"], 5);
    assert_eq!(body_schema["priority"]["minimum"], 1);
    assert_eq!(body_schema["priority"]["maximum"], 10);

    let parameters = spec["paths"]["/items"]["post"]["parameters"]
        .as_array()
        .unwrap();
    let limit_schema = &parameters.iter().find(|p| p["name"] == "limit").unwrap()["schema"];
    let limit_schema = if limit_schema.get("minimum").is_some() {
        limit_schema.clone()
    } else {
        limit_schema["anyOf"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s.get("minimum").is_some())
            .cloned()
            .unwrap()
    };
    assert_eq!(limit_schema["minimum"], 1);
    assert_eq!(limit_schema["maximum"], 100);
}

#[tokio::test]
async fn default_docs_page_is_offline() {
    use tower::ServiceExt;

    let router = HttpServer::new(Application::new())
        .with_docs(DocsConfig::new("Offline API", "1.0"))
        .router();
    let request = HttpRequest::builder()
        .method(Method::GET)
        .uri("/docs")
        .body(AxumBody::empty())
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let html = String::from_utf8(bytes.to_vec()).unwrap();
    assert!(!html.contains("http://") && !html.contains("https://"));
    assert!(html.contains("Offline API"));
    assert!(html.contains("/openapi.json"));
}

#[tokio::test]
async fn scalar_ui_uses_configured_script_url() {
    use tower::ServiceExt;

    static ASSET: &[u8] = b"console.log('scalar');";
    let router = HttpServer::new(Application::new())
        .with_docs(
            DocsConfig::new("Local Scalar", "1.0")
                .ui(DocsUi::scalar("/docs/assets/scalar.js"))
                .asset("/docs/assets/scalar.js", ASSET, "text/javascript"),
        )
        .router();

    let docs = router
        .clone()
        .oneshot(
            HttpRequest::builder()
                .method(Method::GET)
                .uri("/docs")
                .body(AxumBody::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(docs.status(), StatusCode::OK);
    let html = String::from_utf8(
        to_bytes(docs.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(html.contains("src=\"/docs/assets/scalar.js\""));
    assert!(!html.contains("jsdelivr"));
    assert!(html.contains("scalar_auth_bearerAuth"));

    let asset = router
        .oneshot(
            HttpRequest::builder()
                .method(Method::GET)
                .uri("/docs/assets/scalar.js")
                .body(AxumBody::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(asset.status(), StatusCode::OK);
    assert_eq!(asset.headers()[CONTENT_TYPE], "text/javascript");
    let body = to_bytes(asset.into_body(), usize::MAX).await.unwrap();
    assert_eq!(&body[..], ASSET);
}

#[tokio::test]
async fn custom_docs_ui_receives_page_data() {
    use tower::ServiceExt;

    let router = DocsServer::new(json!({
        "openapi": "3.1.0",
        "info": {"title": "Custom API", "version": "1"},
        "paths": {}
    }))
    .ui_html(|page| format!("<p>{}|{}</p>", page.title, page.openapi_path))
    .router();
    let response = router
        .oneshot(
            HttpRequest::builder()
                .method(Method::GET)
                .uri("/docs")
                .body(AxumBody::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let html = String::from_utf8(
        to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert_eq!(html, "<p>Custom API|/openapi.json</p>");
}

#[tokio::test]
async fn docs_assets_outside_docs_prefix_are_not_served() {
    use tower::ServiceExt;

    static ASSET: &[u8] = b"nope";
    let router = DocsServer::new(json!({"paths": {}}))
        .asset("/assets/escape.js", ASSET, "text/javascript")
        .router();
    let response = router
        .oneshot(
            HttpRequest::builder()
                .method(Method::GET)
                .uri("/assets/escape.js")
                .body(AxumBody::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[test]
fn dev_tui_endpoints_include_docs_and_extra_servers() {
    let api: SocketAddr = "127.0.0.1:8080".parse().unwrap();
    let docs: SocketAddr = "0.0.0.0:8081".parse().unwrap();
    let server = HttpServer::new(Application::new())
        .with_docs(DocsConfig::new("API", "1.0").docs_path("/reference"))
        .dev_endpoint("Docs (separate)", docs, "/docs");
    let urls: Vec<(String, String)> = server
        .endpoints(api)
        .into_iter()
        .map(|endpoint| (endpoint.label, endpoint.url))
        .collect();
    assert_eq!(
        urls,
        vec![
            ("API".into(), "http://127.0.0.1:8080/".into()),
            ("Docs".into(), "http://127.0.0.1:8080/reference".into()),
            (
                "OpenAPI".into(),
                "http://127.0.0.1:8080/openapi.json".into()
            ),
            (
                "Docs (separate)".into(),
                "http://127.0.0.1:8081/docs".into()
            ),
        ]
    );

    let docs_server = DocsServer::new(json!({})).docs_path("/ui");
    let docs_urls: Vec<String> = docs_server
        .endpoints(docs)
        .into_iter()
        .map(|endpoint| endpoint.url)
        .collect();
    assert_eq!(
        docs_urls,
        vec![
            "http://127.0.0.1:8081/ui",
            "http://127.0.0.1:8081/openapi.json"
        ]
    );
}
