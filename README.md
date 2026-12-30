# framework

An operation-oriented, transport-aware Rust web framework built on [`axum`](https://github.com/tokio-rs/axum) 0.8 and Rust 2024 edition (`unsafe_code = "forbid"`).

Instead of coupling handlers directly to HTTP extractors, you define typed **operations** (commands and queries) with a shared `Context`, composable middleware, flat validated inputs, and automatic OpenAPI generation.

## Features

- **Operation-first architecture** — Register `command`, `query`, `public_command`, and `public_query` operations with validated operation IDs, HTTP method rules, and route-collision checks at startup.
- **Flat, typed inputs (`#[operation_input]`)** — Combine path, query, and body fields in a single struct using `#[http(path)]`, `#[http(query)]`, or `#[http(body)]`. Respects `serde` attributes (`rename`, `rename_all`, `alias`, `flatten`), derives `Deserialize` and `JsonSchema`, and opts into `validator::Validate` when derived.
- **Classic & specialized request wrappers** — `Body`, `Query`, `Path`, `BodyPath`, `BodyQuery`, `QueryPath`, `Empty`, form (`Form*`), multipart (`Multipart*`, backed by `multer`), and raw byte (`Raw*`) extractors.
- **Structured error envelope** — `FrameworkError` carries HTTP status, error code, message, headers, structured JSON `details`, validation error arrays, and error sources.
- **Middleware & auth primitives** — Around-middleware pipeline with `bearer_auth` (with optional `CookieFallback`), `require_authenticated`, `require_role`, `require_tenant`, `request_id_middleware`, `log_middleware`, and a configurable token-bucket rate limiter (`rate_limit` / `rate_limit_with`).
- **Typed HTTP responses & extensions** — `Created`, `Accepted`, `NoContent`, `WithHeaders`, `Page` / `PageParams` (with `cursor_link_header` and `offset_link_header`), and `IdempotencyKey` / `Idempotent`.
- **OpenAPI & interactive docs** — Automatic OpenAPI JSON generation from registered operations and schemas via `DocsConfig` and `DocsServer`, supporting the built-in offline UI (`DocsUi::Builtin`), Scalar CDN (`DocsUi::scalar_cdn()`), or custom HTML/assets.
- **Developer TUI & graceful shutdown** — Optional `HttpServer::with_dev_tui` dashboard displaying endpoints, URLs, and port reachability, plus `HttpServer::serve_with_shutdown`.
- **Socket-free testing** — Call handlers directly in unit tests with a hand-built `Context`.

## Workspace Layout

| Path | Description |
| --- | --- |
| [`crates/framework`](crates/framework) | Core library: `application`, `context`, `operation`, `middleware`, `transports::http`, `dev`, `error`, and `prelude` |
| [`crates/framework-macros`](crates/framework-macros) | Procedural macro crate providing `#[operation_input]` |
| [`examples/helpdesk`](examples/helpdesk) | Complete multi-tenant ticketing API example with auth, roles, idempotency, state machine, OpenAPI/Scalar, Dev TUI, and unit tests |

## Requirements

- Rust toolchain supporting **Edition 2024** and Cargo **resolver 3**

## Quick Start

Add `framework` and its commonly used companion crates to your `Cargo.toml`:

```toml
[dependencies]
framework = { path = "crates/framework" }
async-trait = "0.1"
serde = { version = "1.0", features = ["derive"] }
schemars = "1"
validator = { version = "0.20", features = ["derive"] }
tokio = { version = "1", features = ["full"] }
```

Define an operation, its input/output, and a handler, then serve it over HTTP with OpenAPI docs:

```rust
use std::net::SocketAddr;

use async_trait::async_trait;
use framework::prelude::*;
use serde::{Deserialize, Serialize};
use validator::Validate;

#[operation_input]
#[derive(Debug, Validate)]
struct GetGreetingInput {
    #[http(path)]
    id: u64,
    #[validate(length(min = 1, max = 64))]
    name: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
struct GreetingOutput {
    id: u64,
    message: String,
}

struct GetGreeting;

impl Operation for GetGreeting {
    type Input = GetGreetingInput;
    type Output = GreetingOutput;
}

struct GetGreetingHandler;

#[async_trait]
impl Handler<GetGreeting> for GetGreetingHandler {
    async fn handle(&self, _ctx: &Context, input: GetGreetingInput) -> FrameworkResult<GreetingOutput> {
        let name = input.name.unwrap_or_else(|| "world".into());
        Ok(GreetingOutput {
            id: input.id,
            message: format!("Hello, {name}!"),
        })
    }
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let mut app = Application::new();
    app.public_query(
        OperationDef::new("greetings.get")
            .summary("Return a greeting")
            .tag("greetings")
            .http(HttpMethod::Get, "/greetings/{id}"),
        GetGreetingHandler,
    )
    .unwrap();

    let address: SocketAddr = "127.0.0.1:8080".parse().unwrap();

    HttpServer::new(app)
        .with_docs(DocsConfig::new("Greetings API", "0.1.0"))
        .serve_with_shutdown(address, async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
}
```

Once running:
- `GET http://127.0.0.1:8080/greetings/1?name=Rust` returns the JSON greeting.
- `GET http://127.0.0.1:8080/openapi.json` returns the generated OpenAPI specification.
- `GET http://127.0.0.1:8080/docs` serves the built-in interactive documentation UI.

### `#[operation_input]` Notes

- Supports named-field structs and unit structs (empty inputs). Tuple structs are rejected at compile time.
- Each field may declare at most one source attribute: `#[http(path)]`, `#[http(query)]`, or `#[http(body)]`.
- Unannotated fields are resolved automatically based on the HTTP method.
- Add `#[derive(Validate)]` when using `validator` rules on fields.
- If `serde` or `schemars` are re-exported under custom paths, pass them as `#[operation_input(serde = my_serde, schemars = my_schemars)]`.

### Declaring Shared State

Register shared application state with `app.state(value)` and access it inside handlers with `ctx.state::<T>()?`. Use `OperationDef::requires_state::<T>()` so `Application::validate_state()` (called automatically by `HttpServer`) fails fast at startup if a required state type was not registered.

## Running the Example

The [`helpdesk`](examples/helpdesk/README.md) example demonstrates multi-tenant bearer auth, role gates, idempotent creates, optimistic concurrency, bulk transitions, OpenAPI/Scalar docs, and the Dev TUI:

```bash
cargo run -p helpdesk                          # http://127.0.0.1:8080
BIND_ADDR=127.0.0.1:9000 cargo run -p helpdesk # custom bind address
```

See [`examples/helpdesk/README.md`](examples/helpdesk/README.md) for demo tokens, endpoint details, and `curl` examples.

## Development & Testing

```bash
cargo test --workspace
cargo test -p framework --test macro_ui
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --no-deps -- -D warnings
```

`crates/framework/tests/` includes integration tests for flat inputs, core framework behavior, and `trybuild` compile-fail UI tests for `#[operation_input]`.

## License

Licensed under the [MIT License](LICENSE).
