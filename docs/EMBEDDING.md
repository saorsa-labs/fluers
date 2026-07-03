# Embedding fluers-runtime in-process

Fluers is built **embedding-first**: a host application (fae, behind
mistral.rs / llama.cpp) links `fluers-core` + `fluers-runtime` directly and
drives an agent loop with no server, no HTTP, and no network provider. The
HTTP server, Postgres, OTel, and MCP adapters are *optional* layers a host
opting into the full platform adds later — they are never dependencies of the
embedding path.

> **Proof:** see
> [`crates/fluers-runtime/examples/embedding_local_provider.rs`](../crates/fluers-runtime/examples/embedding_local_provider.rs) —
> a working in-process `ModelProvider` over local state (zero network) that
> constructs an agent + sandbox + session store. Run it with
> `cargo run -p fluers-runtime --example embedding_local_provider`.

## What a host embeds

A minimal embedding constructs four things, all in-process:

1. **A `ModelProvider`.** The host owns the inference loop (native mistral.rs /
   llama.cpp) and implements `fluers_core::ModelProvider::invoke` —
   `ModelRequest` in, `ModelResponse` out. No `reqwest`, no HTTP types, no
   adapter crate. The example uses a scripted provider; fae swaps the body of
   `invoke` for native token generation.
2. **A `Sandbox`.** `fluers_runtime::local()` gives the local-filesystem
   backend: tools run against a real directory, with fd-anchored path
   containment (openat + `O_NOFOLLOW` + `fstat`) — a *containment* mechanism,
   not a process-level security boundary. A real `ProcessSandbox` backend
   (Seatbelt / bubblewrap via the future `saorsa-sandbox` crate) slots into the
   WP-2 trait when it ships; until then `local()` is the default.
3. **A session store.** `fluers_runtime::JsonFileAdapter` is a JSON-file
   persistence adapter under a host-chosen directory. Hosts wanting Postgres
   use `fluers-postgres` — an *adapter*, never a dependency of core/runtime.
4. **An `Agent`.** `fluers_runtime::define_agent(|b| { … })` freezes a profile
   (model id + instructions + tools + skills + sandbox + limits).

```rust
let provider: Arc<dyn ModelProvider> = Arc::new(MyLocalBackend::new());
let agent = define_agent(|b| {
    b.model("local/embedded").instructions("…");
    Ok(())
}).await?;
// `provider` is passed at turn time; nothing here touched the network.
```

## What is deliberately excluded from the core path

These are platform-layer adapters. A host embedding the agent core does **not**
pull them, and the [dependency guard](#the-dependency-guard) enforces that:

| Crate | Why it's excluded from core/runtime |
|---|---|
| `reqwest` / `hyper` | HTTP providers — the embedding path is network-free |
| `axum` | the optional `fluers-server` HTTP API |
| `sqlx` | `fluers-postgres` persistence adapter |
| `opentelemetry` family | `fluers-otel` observability adapter |
| `fluers-server`, `fluers-postgres`, `fluers-otel`, `fluers-mcp` | platform adapters; opt-in, never transitive deps of the embedding surface |

`fluers-providers` (the OpenAI-compatible HTTP provider) is **optional**: an
embedding that brings its own native backend does not need it. It is allowed to
depend on `reqwest`; `fluers-core` and `fluers-runtime` are not.

## The dependency guard

[`crates/fluers-runtime/tests/embedding_dep_guard.rs`](../crates/fluers-runtime/tests/embedding_dep_guard.rs)
parses `cargo metadata` at test time and walks the transitive dependency graph
of **only** `fluers-core` and `fluers-runtime`, asserting none of
`reqwest` / `hyper` / `axum` / `sqlx` / `opentelemetry*` is reachable — directly
*or* transitively. Adapter crates may use these; the embedding surface may not.

The guard is **falsifiable**: it was verified at WP-3 time by temporarily
adding `reqwest` to `fluers-runtime/Cargo.toml` — the test fails loud with the
offending edge — then reverting. If the guard ever fails in CI, a forbidden
dependency has crept onto the embedding path and must be moved behind an
adapter.

## Related

- [WP-2 sandbox slot](../SECURITY.md) — `ProcessSandbox` trait; real backends land via `saorsa-sandbox` (WP-5/4e).
- `docs/DEV_BRIEF.md` WP-3 — the work package this satisfies.
