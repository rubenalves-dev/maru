# Framework Experience Report

A hands-on review after building three example applications of increasing size on
top of `crates/framework`. The goal is not a sales pitch: it separates what the
framework actually gives you from what you will have to build yourself, and frames
the trade-offs for two very different consumers — **Developers** and **AI**.

---

## 1. What the framework is

`framework` is a ~590-line crate (`crates/framework/src/lib.rs`) that wraps `axum`
in a CQRS-flavoured "operation / handler" model.

The moving parts:

| Piece | Role |
| --- | --- |
| `Operation` | Declares the `Input` (deserializable) and `Output` (serializable) types. |
| `Handler<O>` | Async trait with one method: `handle(&self, &Context, O::Input) -> FrameworkResult<O::Output>`. |
| `OperationDef<O>` | Collects metadata (id, summary, tags, deprecated, hidden), an optional HTTP binding, and per-operation policies. |
| `Application` | Registry. `command()` and `query()` both register; global middleware is added here. |
| `HttpServer` | Turns the registry into an `axum::Router` and serves it. |
| `Context` | Per-call identity: `request_id: Uuid` + `operation_id`. |
| `FrameworkError` | Structured `{ status, code, message }` mapped to a JSON error body. |
| `Policy` | Sync predicate `Fn(&OperationInfo, &Context) -> FrameworkResult<()>` used as middleware. |

The whole public API is re-exported through `framework::prelude`.

---

## 2. The three examples

Complexity was intentionally increased at each step. All three compile in one
workspace (`cargo build --workspace`) and run on distinct ports.

| Example | Domain | Ops | What it exercises |
| --- | --- | --- | --- |
| `first` | Users | 2 | Baseline: one command, one query, one global log middleware. |
| `second` | Task board | 7 | Path + query + body merging, enum status, conflict/404/400 errors, global middleware plus operation-level policies that share state (write freeze), string-encoded `limit`. |
| `third` | Warehouse/orders | 11 | Two aggregates, atomic stock reservation under one write lock, order state machine, integer-cent money, read-only guard policies, audit policy, simulated latency, and 4 tests that drive the domain and a `Handler` without HTTP. |

Run them:

```bash
cargo run -p first     # 127.0.0.1:8000
cargo run -p second    # 127.0.0.1:8001  (BIND_ADDR overrides)
cargo run -p third     # 127.0.0.1:8002  (BIND_ADDR overrides)
```

`third` also has a meaningful test suite: `cargo test -p third`
(concurrency never oversells, state machine transitions, duplicate-line merging,
handler-without-HTTP).

---

## 3. What is there

- **Type-checked contracts.** `Handler<O>` is bound to `O`, so an input/output type
  mismatch is a compile error, not a runtime surprise.
- **Type-erased registry.** `RegisteredOperation<O, H>` implements a private
  `ErasedOperation` trait, letting heterogeneous handlers live in one `Vec` while
  keeping the public API generic and macro-free.
- **Colocated description + routing.** Metadata and the HTTP binding sit on the same
  `OperationDef`, which is the right shape for future OpenAPI generation.
- **Two middleware layers.** Global (`Application::middleware`) and per-operation
  (`OperationDef::policy`), with global running first (see `invoke`, lib.rs:308).
- **Registration-time duplicate-id check** (lib.rs:397) — a small but real safety net.
- **Uniform error envelope** `{ "code", "message" }` with HTTP status from
  `FrameworkError` (lib.rs:565).
- **Request identity** via `Context::request_id` (UUID v4) per call.
- **Request body limit** (`HttpServer::body_limit`, default 1 MiB).
- **Handlers are plain structs** that own their dependencies, which makes them
  testable without a socket — demonstrated in `third`.
- **No macros, no proc-macro dependency** beyond `async-trait`. Easy to read top to
  bottom.

---

## 4. What is missing

These are gaps I hit or observed while building the examples, roughly ordered by
how much they hurt.

### 4.1 No shared application state / dependency injection
Every handler owns its dependencies (`CreateTaskHandler { tasks: ... }`). There is no
router `State`, no `Extension`, no container. A store or config must be cloned into
each handler *and* each policy closure. It scales linearly and is easy to get wrong.

### 4.2 `Context` carries no request data
`Context` only has `request_id` and `operation_id` (lib.rs:158). There is **no**
access to headers, method, path, extensions, a principal, or tenant. As a result:

- Auth cannot be expressed as a policy — policies only see `OperationInfo` and
  `Context`.
- The only way to authenticate is to add a field to the operation input, which
  couples every operation to the auth scheme.
- "Who is calling?" is unanswerable inside a handler.

### 4.3 Policies are synchronous
`Policy = Arc<dyn Fn(&OperationInfo, &Context) -> FrameworkResult<()>>` (lib.rs:189).
Middlewares cannot `.await`. Real auth (cache/DB lookup), rate limiting, or tracing
export are therefore impossible without leaving the framework. This is the single
biggest architectural limitation.

### 4.4 Success is always `200 OK`
The dispatch arm is hardcoded to `StatusCode::OK` (lib.rs:542). You cannot return
`201 Created`, `204 No Content`, `202 Accepted`, or custom headers from a handler.
`DeleteTask` returning `{ "deleted": true }` with a 200 is the workaround, not the
right REST answer.

### 4.5 Query and path values are strings
The merge step inserts query and path parameters as `Value::String` (lib.rs:527-533).
`serde` will not coerce `"5"` into an `i64`/`usize`/`bool`, so numeric or boolean
query params fail with a generic `Invalid operation input`. Both new examples had to
take `Option<String>` and parse manually (`limit`, `in_stock`). Body JSON numbers
work fine, which makes the inconsistency more confusing.

### 4.6 Merge precedence is a security footgun
Precedence is documented in a comment as body < query < path. Because query can
override a body field, a client can do `POST /orders?user_id=<someone-else>` and
mass-assign over the JSON body. Any field that exists in both body and query is
attacker-controlled. Nothing in the framework prevents this; every handler must
scrub its own input.

### 4.7 JSON object bodies only
Non-empty bodies that aren't JSON objects are rejected (lib.rs:515-523). Top-level
arrays and scalars are impossible; you must wrap them.

### 4.8 JSON only
`serde_urlencoded` is a declared dependency but is **unused** in the crate. There is
no form/urlencoded, multipart, or file-upload support. `HEAD`/`OPTIONS` are not
modelled either (`HttpMethod` has five variants), which also hurts CORS preflight.

### 4.9 Metadata is decorative
`summary`, `description`, `tags`, `deprecated`, `hidden` are stored but never
consumed. There is no route listing, no `/openapi.json`, no schema generation
(`schemars` is not used), and `hidden`/`deprecated` currently do nothing. The design
is ready for OpenAPI; the implementation is not there.

### 4.10 No route-collision detection
Duplicate operation **ids** are rejected, but two operations with the same path and
method are not. Resolution is `find` on the first matching method (lib.rs:474-479),
so the later registration is silently unreachable. That is a debugging trap.

### 4.11 No operational surface
No async middleware, no timeouts, no cancellation token in `Context`, no tracing
spans, no metrics, no graceful shutdown, no TLS, no CORS/compression. `router()` is
public so you can bolt axum layers on yourself, but `serve()` doesn't expose a hook,
so you rewrite the small serve path.

### 4.12 Errors are shallow
`FrameworkError` is `{ status, code, message }` with no cause chain and no
field-level/validation payload. There is no `422` concept and clients cannot render
per-field errors.

### 4.13 Stringly-typed operation ids
`OperationDef::<T>::new("users.create")` is an arbitrary string checked only for
uniqueness. Typos are runtime concerns, and `command`/`query` are cosmetic (both call
the same `register`).

### 4.14 No documentation
No README, no rustdoc examples, no doc comments on the public items. The only
reference is the source and the examples.

---

## 5. The good — and what it means for Developers vs AI

| Strength | Why it matters | For Developers | For AI |
| --- | --- | --- | --- |
| Typed `Operation` contract | Input/output are tied to the handler at compile time | Mismatches caught before running | Compiler corrects generated code; clear edit boundaries |
| Tiny surface (~590 lines, one file) | Whole API fits in context | Quick to audit and learn | Fully in-context; low hallucination risk |
| No macros / DSL | Plain Rust, plain stack traces | Normal debugging | No macro syntax to guess; generate by example |
| Erased registry | Heterogeneous handlers, no glue code | Flexible registration | Easy pattern to replicate |
| Colocated metadata + HTTP | One place to describe a route | Self-documenting registration | Easy to extend to OpenAPI |
| Duplicate-id check | Fails fast on a real mistake | Safer refactors | Good guardrail |
| Uniform JSON error envelope | Predictable client contract | Consistent clients | Predictable error-handling code |
| Handlers are plain structs | No HTTP needed to test | Unit-test the logic | Can generate tests automatically (as in `third`) |
| Global + per-op policies | Two useful hook points | Compose cross-cutting concerns | Clear extension seam |
| `FrameworkResult` everywhere | One error type through the stack | Simple mental model | Uniform return-shape to emit |

---

## 6. The bad — and what it means for Developers vs AI

| Weakness | Why it hurts | For Developers | For AI |
| --- | --- | --- | --- |
| No shared state / DI | Deps threaded by hand everywhere | Boilerplate grows with each op; easy to forget a clone | Repeats the wiring correctly but verbosely; may drop state |
| `Context` has no headers/principal | Auth can't live in middleware | Smuggle auth into inputs; security risk | Invents a non-existent headers API and fails to compile |
| Sync policies | Middleware cannot `.await` | Reimplement auth/rate-limiting/telemetry | Writes `async` closures that don't satisfy `Policy` |
| Always `200 OK` | Wrong REST semantics | Can't express 201/204 or headers | Emits clients/tests expecting statuses the server can't send |
| Query/path are strings | Numbers/bools fail to deserialize | Manual parsing on every numeric filter | Assumes axum-style typed `Query<T>` and hits generic 400s |
| body < query < path merge | Query can override body fields | Must scrub every input for mass assignment | Writes subtly vulnerable handlers while "following the pattern" |
| JSON object bodies only | Arrays must be wrapped | Extra envelope types | Sends `[...]` and gets a 400 it doesn't expect |
| JSON only (unused `serde_urlencoded`) | No forms/uploads | Can't serve browser form posts | Assumes form support that isn't wired |
| Decorative metadata | No generated docs | Docs drift from code | Can't discover routes/schemas; must read source |
| No route-collision check | Silent shadowing | Hard-to-debug dead routes | Registers duplicates and never learns they're dead |
| No timeouts/tracing/cancellation | Ops can hang; weak observability | Builds it per project | Omit reliability features by default |
| Shallow errors | No validation detail / cause | Custom error plumbing | Returns flat messages; can't localise fields |
| Stringly operation ids | Typos are runtime-only | Weak refactor safety | Inconsistent ids across generated ops |
| `command` == `query` | False affordance | Misleading mental model | May assume different semantics |
| No docs/rustdoc | Source-diving required | Slower onboarding | No canonical reference beyond examples |

---

## 7. Developer vs AI — head-to-head

**Where this framework favours Developers**
- Reading the entire contract takes minutes; there is no hidden magic to model.
- Compile-time coupling of `Operation` and `Handler` gives confidence during
  refactors.
- The plain-struct handler means the domain is testable without a server, which is
  exactly how a developer wants to isolate business rules.

**Where this framework favours AI**
- The repetitive shape (struct + input + output + handler + registration) is ideal
  for pattern completion; a model can add a correct operation from one example.
- Because the whole framework is one file, an AI can hold the real API in context
  and avoid inventing methods.
- `FrameworkResult` and the uniform error envelope make generated handlers uniform.

**Where both lose**
- Auth, multi-tenancy, and observability are the first things a real service needs,
  and the framework offers no seam for them (no request context, no async
  middleware, no shared state). A developer pays in boilerplate; an AI pays by
  confidently generating code that *looks* right but can't satisfy the requirement.
- The merge-precedence rule is the most dangerous shared failure mode: it is easy to
  write, invisible in the handler, and a security issue in production for both.

**Net verdict**
- As a **learning / vertical-slice skeleton**, it is genuinely pleasant and highly
  AI-generatable: small, typed, macro-free, testable.
- As a **production HTTP framework**, it is incomplete in exactly the areas that both
  humans and models get wrong under pressure — auth, status codes, typed query
  parameters, shared state, and observability.

---

## 8. If I were to improve it (shortlist)

1. **Request context**: add headers, method/path, extensions, and an optional
   principal to `Context` (or pass a request handle).
2. **Async policies**: make `Policy` async so auth/rate-limit/tracing can await.
3. **Shared state**: a first-class app state available to handlers and policies.
4. **Per-operation success status + headers** on `OperationDef` (201/204/custom).
5. **Typed sources**: deserialize query/path with `serde` string coercion, or give
   handlers separate typed `Path`, `Query`, and `Body` inputs.
6. **Kill the silent merge footgun**: opt-in merging, explicit precedence, and
   reject overlapping body/query keys by default.
7. **OpenAPI**: consume the existing metadata, add `schemars`, serve the spec, honour
   `hidden`/`deprecated`.
8. **Route collision detection** at registration time.
9. **Observability**: tracing spans, metrics, request-id response header, timeouts,
   cancellation token.
10. **Errors**: structured `details` and a `source` chain; keep the flat envelope as
    a fallback.
11. **Housekeeping**: remove the unused `serde_urlencoded`, or implement form
    support; add a README and rustdoc examples.

---

## 9. Bottom line

The framework has a clear, honest core: typed operations, an erased registry, two
middleware layers, and a consistent error envelope — all in under 600 lines. That is
a strong foundation and a very good target for AI-assisted code generation.

But the moment an example stops being a toy, the missing pieces show up: there is no
way to know who is calling, no way to short-circuit with a real status code, no way
to await inside middleware, and no typed query parameters. Developers pay for that in
boilerplate and security scrubbing; AI pays for it by confidently generating code
that violates the framework's implicit rules. Closing the request-context, async
policy, shared-state, and status-code gaps would move it from "great teaching
skeleton" to "credible small-service framework" for both audiences.
