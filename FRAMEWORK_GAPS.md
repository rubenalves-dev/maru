# Framework gaps found while building `examples/helpdesk`

A current-state gap list, written while building the `helpdesk` example (12
operations: bearer auth, RBAC, tenant isolation, idempotent creation, optimistic
concurrency, an atomic bulk close, and generated docs).

`EXPERIENCE.md` describes an earlier ~590-line version of the crate. The current
`crates/framework/src/lib.rs` is ~4,270 lines and most of that list is now fixed,
so this document intentionally does not repeat it. Line references below are to
the current source.

## Already fixed — don't re-report these

Typed request sources with string coercion (`Body`, `Query`, `Path`,
`BodyQuery`, `BodyPath`, `QueryPath`), no silent body/query merge, async policies,
global + per-operation middleware, shared application state, `Principal`/`Tenant`
and extensions on `Context`, custom success statuses and headers, OpenAPI and a
docs UI, route-collision detection, request timeouts, graceful shutdown, CORS,
`204` responses, non-object JSON bodies, a public test context builder,
`bearer_auth` middleware, first-class public operations, `tracing` request spans
with `request_id`/`operation_id`, `X-Request-Id` response headers, and a
`RequestObserver` metrics hook.

Closed in the most recent pass (formerly #1, #2, #3, #4, #5, #6, #7, #8, #9, #11 — do
not re-report):

- **#1 Rich errors:** `FrameworkError` carries `headers`, structured `details`,
  and a `source` chain, implements `IntoResponse`, and has typed constructors
  for 401/403/404/409/422/429/504 (lib.rs:43-156).
- **#2 OpenAPI security and responses:** `OperationDef::secured_by(...)` and
  per-operation `.response(...)` / `.response_schema(...)` (lib.rs:1161-1186),
  a `DocsConfig` security-scheme registry (lib.rs:1534-1586), and
  `build_openapi` emitting `components.securitySchemes` plus the declared
  per-operation responses instead of hardcoded 400/500
  (lib.rs:2198-2214, 2327-2348, 2377-2391). `Created`/`Accepted` report honest
  201/202 specs (lib.rs:354-375); `WithStatus` no longer exists.
- **#3 Around-middleware:** `Middleware` receives the context and a `Next`
  continuation, so it can run after the handler and inspect or replace the
  `OperationResponse` (lib.rs:858-897, 1303-1315). `policy()` remains as a
  before-only helper.
- **#6 Cancellation:** a cloneable `CancellationToken` with
  `check()`/`wait()`/`run_until_cancelled()` (lib.rs:490-548), exposed as
  `Context::token()` / `Context::check_cancelled()` (lib.rs:722-733); the
  server cancels it on timeout and on shutdown (lib.rs:1984). Still
  cooperative by design: spawned/domain work must clone the token and poll
  it itself.
- **#7 Validation:** `validator` constraints are enforced for body, query,
  and path sources (lib.rs:2781-2800) and surface as a structured `422` with
  `errors: [{ field, message }]` (lib.rs:105-117).
- **#9 Input surface:** form bodies and multipart/file uploads
  (`FormBody`, `Multipart`, `UploadedFile`; lib.rs:2551-2620),
  `HttpMethod::Head`/`Options` (lib.rs:235-243), and a configurable
  `CorsConfig` with origin/method/header allowlists, credentials, exposed
  headers, and max-age (lib.rs:1629-1702).
- **#11 Command/query HTTP semantics:** `query()` accepts only
  `GET`/`HEAD`/`OPTIONS`; `command()` accepts only
  `POST`/`PUT`/`PATCH`/`DELETE`; operations without an HTTP route are allowed
  for both. Mismatches fail at registration with `400
  invalid_operation_http` (lib.rs:1467-1489). CSRF/caching policies remain
  middleware concerns. Operation ids stay strings by design; format and
  uniqueness are still validated at registration.
- **#8 Idempotency, rate limiting, and pagination building blocks:**
  `IdempotencyKey` + `Idempotent<T>` (key parsing/scoping and 201/200 replay
  responses; persistence stays in the handler's store), `rate_limit(...)`
  middleware with `RateLimitKey` (IP, IP+User-Agent, cookie, custom), an
  in-memory token bucket, pluggable `RateLimiter`/`RateLimitPolicy`, and
  `Retry-After`/`X-RateLimit-*` headers, plus `Page<T>`, `PageParams`,
  `PageQuery`/`PageQueryPath`, and `Link` header helpers. `Context` now
  exposes `query()` and `client_ip()` (peer address via `ConnectInfo` or
  `ClientIp`), and `serve`/`serve_with_shutdown` install connect-info.
- **#5 Shared-state ergonomics:** `Context::with_state` is copy-on-write
  (`Arc::make_mut` over a `StateMap` of `Arc<dyn Any>`; lib.rs:466, 773), so it
  no longer panics on shared/cloned contexts and an override shadows app state
  for that context only. `ContextBuilder::require_state::<T>()` declares a
  requirement without inserting a value and `build()` now actually fails
  naming the missing type (lib.rs:883, 902).
  `OperationDef::requires_state::<T>()` (lib.rs:1280) plus
  `Application::validate_state()` (lib.rs:1481), run by `HttpServer` before
  building the router, fail fast at startup on missing `Application::state`
  registrations. Still runtime-checked by design: there is no compile-time
  guarantee without making handlers generic over their state type.
- **#4 Typed claims/roles:** `Context::claims::<C>()`,
  `Context::require_principal()` / `require_tenant()` (401s), an opt-in
  `HasRole` trait separate from `AuthClaims`, `Context::require_role::<C>(minimum)`
  (hierarchical; missing claims 401, lower role 403), and a
  `require_role::<C>(minimum)` policy built on it (lib.rs:762-802, 1103-1146).
  The `require_authenticated()` / `require_tenant()` policies now delegate to
  the `Context` methods, so `require_tenant()` is 401 (was 400). Exact/any-of
  and permission-based checks remain `policy()` + `claims()` by design.

## What is still missing, in priority order

Issue numbers are kept stable from the original list; sections are ordered by
priority, not number.

### 10. The docs UI depends on a CDN

`docs_html` (lib.rs:2462-2474) loads `@scalar/api-reference` from
`cdn.jsdelivr.net`. It does not work offline or in air-gapped environments, and
there is no hook to serve local assets or swap in a different UI — `DocsConfig`
(lib.rs:1534-1587) covers only titles, paths, and security schemes.

## Shortlist for the next framework change

1. #10 A docs mode that works offline (local assets or a swappable UI).
