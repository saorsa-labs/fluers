//! # fluers-providers
//!
//! Model providers for Fluers. MVP ships a single [`OpenAiCompatibleProvider`]
//! that speaks the OpenAI Chat Completions wire format — which both
//! [OpenRouter] and [MiniMax] expose — so one implementation covers both
//! backends (and any other OpenAI-compatible endpoint).
//!
//! [OpenRouter]: https://openrouter.ai/docs/api-reference/overview
//! [MiniMax]: https://platform.minimaxi.com/

#![forbid(unsafe_code)]
#![warn(missing_docs)]
// Test code may use unwrap/expect/panic for clarity (project policy).
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

// `mock` is a deterministic, network-free provider for tests and embedding
// smoke runs. It is compiled in unconditionally as a library type, but is NOT
// reachable via the CLI in release builds — `build_provider` gates its
// `--provider mock` arm behind `cfg(debug_assertions)` so a production
// (release) binary fails loud instead of serving fake responses.
pub mod mock;
pub mod openai_compatible;

pub use mock::MockProvider;
pub use openai_compatible::{OpenAiCompatibleProvider, ProviderError, ProviderResult};
