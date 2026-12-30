# Framework Review

A review of the `framework` crate and the `helpdesk` example. For every finding:

1. **Problem** — what is wrong or unclear.
2. **Current solution** — what the code does today.
3. **Problems with the current approach** — why it fails the goals (type safety, ease for the developer and for AI assistants).
4. **Direction** — the shape the solution should have, described in words only (no code).

The guiding principles are, in order: the developer and AI assistants should not have to guess; hard rules should be laid out in the API; type safety should come from the types, not from hand-written combination aliases; convenience (declaring things next to each other, e.g. static operation ids) should not cost safety elsewhere.

---

## 1. Request source combination explosion

### Problem
The same request (body + path params + query params + form/multipart sources) must be expressed as a combination of source types: `QueryPath`, `BodyPath`, `FormBodyQuery`, `FormBodyPath`, `MultipartBodyQuery`, `MultipartBodyPath`, etc. Every new combination (e.g. form + path + query) must be hand-written as another type alias, and there is no way for the compiler to tell which sources an operation consumes.

### Current solution
Each source has its own extractor type (`Request`, `FormRequest`, `MultipartRequest`, `RawRequest`), each implementing `FromRequest` on `RequestParts`. Type aliases then combine them:

- `Query<T> = Request<Empty, T, Empty>`
- `BodyPath<B, P> = Request<B, Empty, P>`
- `FormBodyPath<B, P> = FormRequest<B, Empty, P>`
- `MultipartBodyQuery<Q> = MultipartRequest<Q, Empty>`

The combination is chosen by hand at the `Operation::Input` / handler signature, e.g. `BodyPath<NewIssue, IssuePath>`, and the example has to build every needed combination manually (e.g. `BodyPath<Assignment, IssuePath>`, `PageQueryPath<IssueFilter, ProjectPath>`).

### Problems with the current approach
- It is combinatorial: with N sources (body, query, path, form, multipart, raw), there are 2^N - 1 meaningful combinations, and the framework multiplies the work by writing one alias per combination and one `FromRequest` impl per request type (`Request`, `FormRequest`, `MultipartRequest`, `RawRequest`, plus pagination's `PageQuery`/`PageQueryPath`). A handler needing body + path gets `BodyPath<...>`, one needing form + query + path gets `FormQueryPath<...>`, and so on; nothing enforces that a combination is the *declared* one for the operation.
- The example and tests construct these combinations ad hoc (`Request { body, query: Empty {}, path }` in tests), showing the struct fields are public and the "empty" marker types leak into user code.
- Nothing ties a combination to the operation: the compiler cannot check that a handler receives exactly the sources the operation's HTTP shape promises (e.g. a POST with a JSON body and path params must be `BodyPath`, not `QueryPath`).

### Direction
The direction is a single request abstraction where sources are slots, and the operation declares which slots it consumes — either implicitly through the input type or explicitly via a trait the input implements. All source extractors should be unified behind one trait (e.g. "the request exposes the sources I declared"); a combination should be derivable from the input type rather than hand-listed as aliases; the "empty" slots should be an implementation detail, not a user-visible type parameter.

---

## 2. Static operation ids: validation is duplicated and undocumented

### Problem
Operation ids are plain static strings, which is a deliberate, accepted convenience (no separate enum/file needed). But the rules around them are not laid out: the id grammar, the duplicate check, and the "kind vs HTTP method" compatibility check are scattered across `Application::register`, `validate_operation_id`, and `OperationKind` matching.

### Current solution
- `validate_operation_id` (crates/framework/src/application/registry.rs) checks: non-empty, no leading/trailing dot, no `..`, only `[a-z0-9._-]`.
- `OperationKind` (`Command`/`Query`) is set by `app.command`/`app.query`, and `Application::register` re-checks that a Command uses a write method (Post/Put/Patch/Delete) and a Query uses a read method (Get/Head/Options) — duplicating the method knowledge that lives in `HttpMethod`.
- The id is also used as the OpenAPI `operationId`, the dev TUI label, and the route/operation map key, with no single place documenting what an id means.

### Problems with the current approach
- The grammar rules are only in one function with an ad-hoc error message; an AI assistant cannot know the rules from the API surface, so it may invent ids that fail at runtime.
- Two sources of truth for "which methods are allowed for a command/query" (the `OperationKind` match in `Application::register` and the per-route method matching in the router). They can drift (e.g. the router's HEAD→GET fallback).
- The id's role is implicit: route collision detection, duplicate detection, docs `operationId`, and the dev TUI all use the raw string.

### Direction
The direction is: one single documented rule for ids (grammar, uniqueness, and the mapping id → http method/path), expressed in one place; the command/query distinction should be derivable from the http method choice instead of being a parallel enum that must be kept in sync; id validity and uniqueness should be enforced at the single registration point with the rules stated in the documentation of that point.

---

## 3. Legacy/back-compat layers

### Problem
Several API shapes coexist, each with a "back-compat" comment, which means there are two ways to do the same thing and the intended one is not clear.

### Current solution
- `policy` (before-only hook) and `Middleware` (around) both exist; `Policy` is an alias of `Middleware`; `Application::middleware` is the back-compat before-hook, `Application::around` is the around version.
- State requirement declaration exists in three places: `OperationDef::requires_state`, `ContextBuilder::require_state`, and `Context::with_state` shadowing. `ContextBuilder::state` both inserts a value and registers a requirement; `Context::with_state` shadows per-context.
- Tests construct `Request { body, query: Empty {}, path }` struct literals, i.e. the struct fields are public and the "empty" sentinel types are part of user code.
- `Context::with_request` has ~11 parameters (only `clippy::too_many_arguments` is suppressed).

### Problems with the current approach
- A developer/AI cannot tell which API is current; e.g. is a guard a `policy` or a `Middleware`? `require_role` exists both as a policy (`Policy`) and as `Context::require_role`, duplicating the check.
- The required-state mechanism is split: an operation declares `requires_state::<T>()`, the application validates at startup, the context builder can require state, and `with_state` can inject per-context. Three unrelated ways to guarantee "state of type T is available".
- Public struct fields + sentinel `Empty` types leak implementation choices into user code (tests do it), which breaks the "layout for the developer" goal.

### Direction
The direction is: one middleware model (the around model, with the policy idea absorbed as a special case); one state mechanism (declaration + startup validation, with injection by application state only); request structs should be constructed only through the framework's constructors, with the empty-slot types and public fields hidden.

---

## 4. Hand-rolled multipart parser

### Problem
`multipart.rs` (230 lines) implements multipart boundary parsing by hand: boundary extraction, part splitting, `Content-Disposition` parsing, CRLF handling, error cases.

### Current solution
A hand-written parser operating on raw bytes with helper functions (`extract_boundary`, `find_subslice`, `find_next_boundary`, `split_part_headers`, `disposition_param`, `parse_part`, `parse_multipart`).

### Problems with the current approach
- High volume of bespoke parsing code is exactly the kind of thing that goes stale and is hard for an AI to verify; every edge case (CRLF vs LF, closing boundary, missing boundary, missing field name) is re-implemented.
- Correctness details (boundary quoting, part header parsing) are easy to get subtly wrong without tests covering each.

### Direction
The direction is: use an established multipart parsing crate as the implementation, keeping the framework's typed surface (`Multipart` with `fields`/`files`, `UploadedFile`) as the stable abstraction. The hard rule to lay out is: multipart bodies are parsed by the framework from the raw parts; the developer never writes multipart wire code.

---

## 5. Pagination merged into the query

### Problem
Pagination is not a separate concern from query params: `PageParams` (`limit`, `offset`, `cursor`) is deserialized from the same query string via a second `serde_urlencoded` pass, and the OpenAPI query schema is produced by merging two JSON schemas by hand (`merge_page_schema`, `merge_object_schema`, `schema_properties`).

### Current solution
- `PageQuery<T>` / `PageQueryPath<T, P>` are FromRequest impls that parse the operation's query type and `PageParams` separately, then merge the schemas for docs.
- Link headers (`offset_link_header`, `cursor_link_header`) rebuild URLs from the raw query string.

### Problems with the current approach
- Two deserializations of the same query string, two validation passes, custom schema merging code — high complexity, easy to drift.
- `PageParams::from_context` (parsing from `ctx.query()`) duplicates parsing that already happens in `FromRequest`, another copy of the same logic.

### Direction
The direction is: pagination params become a normal part of the operation's query type (e.g. the query struct contains `limit`/`offset`/`cursor` fields or a single `PageParams` is the query), so there is exactly one parse, one validation, one schema. Link header generation should be a presentation concern on top of the parsed params, not a re-parse of the raw query.

---

## 6. OpenAPI generation is hand-rolled

### Problem
`build_openapi` (crates/framework/src/transports/http/docs/openapi.rs) manually assembles paths/parameters/responses/security, rewrites `$ref`s (`rewrite_refs`), hoists `$defs` into components (`hoist_schema`, `schema_component_ref`), and merges schemas for pagination by string surgery on JSON (`merge_object_schema`).

### Current solution
- Schemas are produced via `schemars` (`schema_for!`), then post-processed as `serde_json::Value` with manual traversal helpers.

### Problems with the current approach
- The JSON surgery is the most fragile code in the crate: ref rewriting, def hoisting, property merging all operate on serialized JSON instead of typed schemas.
- Adding a new source/summary field means touching this code again.

### Direction
The direction is: derive the OpenAPI document from the typed schemas (e.g. via schemars' OpenAPI support or a typed model), with schema hoisting/ref rewriting done by the schema generator, not by manual JSON rewriting.

---

## 7. Two overlapping middleware models

### Problem
`Middleware` (around, with `Next` continuation) and `Policy` (before-only, returning `FrameworkResult<()>`) coexist; `Policy` is just a middleware that short-circuits, and `policy()` wraps the closure into a middleware. Both `Application::middleware` (back-compat) and `Application::around` exist.

### Current solution
- `Middleware = Arc<dyn for<'a> Fn(&OperationInfo, Context, Next<'a>) -> BoxFuture<'a>>`.
- `policy(f)` converts a before-hook into a middleware that calls `next` only if the hook returns `Ok`.
- Built-in guards (`require_authenticated`, `require_role`, `require_tenant`) are policies; `bearer_auth` and `rate_limit` are around-middlewares.

### Problems with the current approach
- Two entry points for the same concept; an AI will pick the wrong one depending on what "feels" simpler, and the semantics differ subtly (policy cannot inspect/replace the result; middleware can).
- The `Next`/`BoxFuture` continuation model with lifetime plumbing (`for<'a>`) is hard to read and easy to misuse.

### Direction
The direction is: one middleware model (the around model). A before-only hook is expressed as a middleware that never calls `next`, or the framework provides a uniform `Next`-based extension point. The hard rule: every middleware is around-type; short-circuiting is expressed in the hook's returned `Result`.

---

## 8. Response wrapper explosion

### Problem
Responses are wrapped in several combinator types, each with its own `IntoOperationResponse` impl and its own `response_specs()` duplication: `WithHeaders<R>`, `Created<T>`, `Accepted<T>`, `Idempotent<T>`, `NoContent`, plus `OperationResponse` itself.

### Current solution
- Each wrapper implements `IntoOperationResponse`, and `response_specs()` is duplicated per wrapper (e.g. `Idempotent` returns 201 and 200 specs; `Created` returns one 201 spec).
- `WithHeaders` wraps another `IntoOperationResponse` and mutates headers after conversion.

### Problems with the current approach
- The pattern "wrap a response type, override status/headers/specs" is repeated N times; adding a new wrapper means copying the impl.
- Status choice is duplicated: `Idempotent::created` is 201, `Idempotent::replay` is 200, `Created` is always 201 — the same decision is spread over constructors and `response_specs`.

### Direction
The direction is: a single generic response construction path (one trait, one impl per response *kind* defined once), with the wrapper pattern expressed as generic parameters over an inner response type rather than per-type impls.

---

## 9. Header name constants are duplicated

### Problem
`x-request-id` is hardcoded in several places (`resolve_request_id` uses the constant, the `request_id_middleware` inserts the literal `"x-request-id"`, and `pipeline::REQUEST_ID_HEADER` defines the constant).

### Current solution
- `REQUEST_ID_HEADER` is defined in `server/pipeline.rs` and re-exported; the middleware writes the literal.

### Problems with the current approach
- Two sources of truth for the same header name; they can drift.

### Direction
The direction is: one constant, defined once at the crate root, used everywhere.

---

## 10. Route and method dispatch is implicit and first-match

### Problem
Routes are grouped by path string (`HashMap<String, Vec<...>>`), and the handler picks the operation by scanning for the first operation whose method matches the request method. A HEAD request without a HEAD operation silently falls back to the GET operation. No 405/Allow handling beyond a hand-rolled "method not allowed" response.

### Current solution
- Path grouping in the router; `operations.iter().find(...)` matching; HEAD→GET fallback; ad-hoc method-not-allowed JSON.

### Problems with the current approach
- "First match wins" is order-dependent (registration order leaks into behavior); nothing documents or enforces the routing rules.
- The HEAD fallback is undiscoverable behavior that can surprise both developers and tests.

### Direction
The direction is: an explicit route table (path → method → operation) with well-defined, documented rules for method resolution and fallbacks; the fallback behavior should be a deliberate, named rule (or removed) so that it does not depend on iteration order.

---

## 11. Request data is duplicated between `Context` and `RequestParts`

### Problem
The same data exists in two places: `Context` holds `query: Option<String>`, `headers: HeaderMap`, and the request also passes `RequestParts { body, query, path, headers }`. Handlers receive a `Context` (from the router) and the input extraction consumes `RequestParts`. The query string and headers are copied into both.

### Current solution
- The router builds `RequestParts` from the axum request parts and separately builds the `Context` from the same data.
- `Context::query()`/`headers()` and `RequestParts::query`/`headers` are separate accessors for the same values.

### Problems with the current approach
- Two copies to keep in sync; a change in one place can diverge (e.g. `ctx.query` is only set from `parts.query` in `ErasedOperation::invoke` when `ctx.query.is_none()`).
- Constructors are large and leak (see finding 3).

### Direction
The direction is: one source of truth for request data per request, shared by the context and the input extraction; the context should be built from the request parts, not parallel to them.

---

## 12. Dev TUI wiring is duplicated; docs server duplicates router logic

### Problem
`HttpServer::serve` and `HttpServer::serve_with_shutdown` duplicate the dev TUI setup (`self.dev_tui.clone().map(...)` and `self.endpoints(local)`). Docs route registration (paths conflict checks, asset path allow-list, route conflicts) is duplicated between `HttpServer::build_router` (router.rs) and `DocsServer::router` (docs/server.rs).

### Current solution
- Two copies of nearly identical code in the two serve paths.
- Two copies of the docs route/asset conflict logic.

### Problems with the current approach
- Drift risk: a fix in one copy is not in the other.
- The "skip route on conflict" behavior is re-implemented with slightly different warnings.

### Direction
The direction is: one shared implementation for "serve with optional dev TUI" and one shared route-registration helper for docs endpoints/assets; the dev TUI and docs wiring should be a single abstraction parameterized over the router.

---

## 13. Error handling plumbing is inconsistent

### Problem
`FrameworkError` has a `details: JsonMap`, and `IntoResponse for FrameworkError` merges `details` into the top-level JSON body along with `code` and `message`. The router also does `error.details.insert("request_id", ...)` before converting. Validation errors use a structured `details` shape while other errors use flat `code`/`message`.

### Current solution
- `FrameworkError::validation_errors` stores a `details.errors` array; the response body flattens `details` keys plus `code`/`message`.
- The router injects `request_id` into details.

### Problems with the current approach
- Two response shapes for errors (structured validation vs flat), with the flattening in `IntoResponse` being implicit and hard to document.
- The `request_id` injection in the router is a hidden side effect not tied to a rule.

### Direction
The direction is: one documented error response schema; the request id should be part of the framework's error contract (e.g. a documented field), not injected ad hoc in the router.
