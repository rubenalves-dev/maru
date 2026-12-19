# Framework gaps found while building `examples/helpdesk`

A current-state gap list, written while building the `helpdesk` example (12
operations: bearer auth, RBAC, tenant isolation, idempotent creation, optimistic
concurrency, an atomic bulk close, and generated docs).

`EXPERIENCE.md` describes an earlier ~590-line version of the crate. The current
`crates/framework/src/lib.rs` is ~1,800 lines and most of that list is now fixed,
so this document intentionally does not repeat it. Line references below are to
the current source.

## Already fixed — don't re-report these

Typed request sources with string coercion (`Body`, `Query`, `Path`,
`BodyQuery`, `BodyPath`, `QueryPath`), no silent body/query merge, async policies,
global + per-operation middleware, shared application state, `Principal`/`Tenant`
and extensions on `Context`, custom success statuses and headers, OpenAPI and a
docs UI, route-collision detection, request timeouts, graceful shutdown, CORS,
`204` responses, non-object JSON bodies.

## What is still missing, in order of how much it hurt

### 1. Errors cannot carry headers, details, or a cause

`FrameworkError` is `{ status, code, message }` (lib.rs:35-71) and `error_response`
(lib.rs:1566) emits only `{"code","message"}`. In `helpdesk` that meant:

- the `401` cannot send `WWW-Authenticate: Bearer`;
- the request id (generated for free on `Context`) cannot be returned on either
  success or failure, so support cannot correlate a reported error with logs;
- `409 version_conflict` cannot point the client at the current resource with a
  `Location` header, and rate limiting would have no `Retry-After`;
- validation failures have no field-level payload — no `errors: [{ field, message }]`
  for a `422`;
- there are no typed constructors for `409`, `422`, `429`, or `504`, so the
  example uses `FrameworkError::new(409, "code", ...)` repeatedly;
- no `source()` chain, so an internal error loses the underlying cause.

Small fix: add `headers`, `details`, and `source` to `FrameworkError`, implement
`IntoResponse` for it, and add the missing constructors.

### 2. The generated OpenAPI spec does not describe auth or the real responses

I checked the actual spec served by `helpdesk`: `POST /projects/{id}/issues`
advertises only `200`, `400`, `500`, and has no `security` field. Concretely:

- no `components.securitySchemes` and no way to mark an operation as protected,
  so generated clients cannot know a bearer token is required;
- `build_openapi` hardcodes generic `400` and `500` for every operation
  (lib.rs:1342-1343). The API really returns `401`, `403`, `404`, `409`, `422`,
  `202`, and `204`; none of these appear;
- `WithStatus::response_spec()` is hardcoded to `200` (lib.rs:267-270) with a
  source comment admitting the shortcut. The issue-create operation really
  returns `201` on first call and `200` on idempotent replay, so the docs are
  wrong for the most interesting operation;
- an operation cannot declare multiple success responses or error responses.

Fix: per-operation response specs (map of status → schema/description), an
`OperationDef::secured_by(...)`/scheme registry, and remove the `WithStatus`
shortcut by making the documented status explicit.

### 3. Policies are one-way pre-hooks only

`invoke` (lib.rs:718-743) runs global policies, then per-operation policies, then
the handler, then converts the output. Policies can only short-circuit with an
error. There is no `after`/`around` hook, so a policy cannot:

- audit a *successful* write (I had to put that logic inside handlers);
- add a response header or change a success status;
- wrap the handler in a tracing span or measure its duration;
- retry, compensate, or inspect the `OperationResponse`.

Fix: a middleware chain that can await both before and after invocation, with
access to the result.

### 4. Auth is entirely do-it-yourself, and the auth policy is not testable

`Context` exposes headers, `set_principal`, and extensions, which is enough to
build auth — but nothing more. I hand-rolled a token→credential map, a
`Bearer ` prefix check, and role comparison. The global policy also has to
skip the health check by comparing `info.id == "system.health"`: a raw string,
so a typo silently protects/unprotects a route. There is no
`OperationDef::public()` or auth extractor.

Worse, `Context::with_request` is private (lib.rs:414), so tests cannot build a
context with headers. I could unit-test the pure `authorize()` helper and the
handlers, but **not** the authentication middleware itself without opening a
socket. Fix: a public context builder for tests, or an `Auth`/`Authorization`
extractor plus a first-class "public operation" flag.

### 5. Shared state works, but its ergonomics are sharp

`Application::state` + `Context::state::<T>()` (lib.rs:784, 491) did the job, but:

- `state::<T>()` fails at runtime if the type was not registered — no compile-time
  guarantee that a handler's dependencies were installed;
- `Context::with_state` (lib.rs:500) calls `Arc::get_mut(...).expect(...)`, so it
  panics once the state map is shared. Test setup must insert all state before
  cloning anything, which is a non-obvious trap;
- there is no scoped/overridable state, so tests cannot swap the store for a
  fake without rebuilding the context.

Fix: a typed app-state handle passed at registration time, or a public
`Context::builder()` that validates state at startup.

### 6. Deadline and cancellation are advisory only

`Context` has `is_cancelled`, `remaining`, and a `watch` receiver, and
`HttpServer::timeout` returns `504` (lib.rs:946, 1052-1079). But nothing makes
the work inside a handler cooperative: a timeout drops the future while any
spawned work keeps running, and an in-flight handler must poll the context
itself. My store uses `std::sync::RwLock`, so there was no reasonable way to
plumb the deadline into it. Fix: pass a cancellation token into handlers/domain
or standardize a "checkpoint" helper.

### 7. No validation layer, and no structured `422`

`JsonSchema` is derived but schema constraints are not enforced by `serde`. I
hand-wrote title/key/comment length checks and silently clamped `limit` with
`.min(100)`. A request for `limit=100000` is accepted as 100; a bad title gets a
flat string error with no field path. Fix: validation attributes + structured
error details (ties into #1).

### 8. No building blocks for idempotency, rate limiting, or pagination

The most "complex" operation, idempotent issue creation, is implemented by hand:
read `Idempotency-Key` from the context, keep a `(tenant, key) -> issue_id` map in
the store, and return `200` with `Idempotent-Replay` on a hit. There is no
framework help for replay detection, no rate-limit policy or `Retry-After`, and
no `Page<T>` envelope or `Link` headers — `limit` is just a field on each query
struct. These are the first things every service reimplements.

### 9. Observability is hardcoded

`tracing` is declared as a dependency but unused. The server prints one
`eprintln!` line per request (lib.rs:1085-1091) with no level, no spans, no
metrics, and no way to disable or reformat it. Since errors cannot carry headers
(#1), the `request_id` cannot be returned to the caller, which makes that log
line much less useful. Fix: tracing spans with `request_id`/`operation_id`, a
`X-Request-Id` response header, and metrics hooks.

### 10. The input surface is still JSON + query/path

`serde_urlencoded` is now used for query and path parameters, but request bodies
are always parsed as JSON (lib.rs:1512-1520): there are no form or multipart
bodies, no file uploads. `HttpMethod` has five variants with no `HEAD`/`OPTIONS`
(lib.rs:129-136), and CORS is a single permissive toggle (lib.rs:957-960) with
no origin/method/header allowlist or credentials support.

### 11. The docs UI depends on a CDN

`docs_html` (lib.rs:1423-1437) loads `@scalar/api-reference` from
`cdn.jsdelivr.net`. It does not work offline or in air-gapped environments, and
there is no hook to serve local assets or swap in a different UI.

### 12. Small misleading affordances

`command()` and `query()` both call the same `register` (lib.rs:804-826), so the
distinction carries no semantics (no CSRF rules, caching hints, or docs tags).
Operation ids are arbitrary strings: uniqueness is checked, but typos in policy
logic like the health-check skip in #4 are runtime-only failures.

## Shortlist for the next framework change

1. Rich `FrameworkError` (headers, structured details, cause) and correct status
   mapping in `error_response`.
2. OpenAPI: security schemes, per-operation response sets, and an honest spec for
   `WithStatus`.
3. Around-middleware plus tracing spans/request-id headers.
4. A public test context builder and a first-class auth/public-operation story.
5. Validation with field-level `422` details.
