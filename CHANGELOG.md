# Changelog

All notable changes to **fluers** are documented here. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.5.2] — 2026-07-01

*This section is documented retroactively: the changelog was first maintained at
0.6.0, but this behavior change shipped in 0.5.2 and is the one runtime-affecting
change invisible to `cargo check`. Recorded here so consumers crossing the
boundary have an accurate reference.*

### Security

- **`LocalSessionEnv` exec/bash now clears the parent environment** and re-applies
  a minimal allowlist (`PATH HOME USER LOGNAME SHELL TMPDIR TZ LANG LANGUAGE LC_*`);
  non-allowlisted env vars are no longer inherited by model-run commands. Secret-leak
  hardening: a prompt-injected model can no longer exfiltrate provider keys/tokens
  via `env | grep KEY` or `echo $OPENAI_API_KEY` from a model-run command. Consumers
  needing secrets/config in model-run commands must provide explicit bindings
  (planned, WP-5 — see [`docs/MIGRATION.md`](docs/MIGRATION.md)). **Grep env
  behavior unchanged.**

## [0.6.0] — 2026-07-03

**Production-readiness milestone.** Two real consumers — **fae** (embeds the
library in-process) and **x0x-symphony** (runs the binary headless) — needed a
production-ready core before further platform slices. This release completes
the four-work-package hardening milestone (WP-1..4) and adds the platform CI
those consumers depend on.

### Added

- **Headless runner contract (WP-1).** `fluers run --headless` speaks the
  x0x-symphony ShellRunner contract: stdin→EOF prompt (1 MiB cap), tty guard,
  exit codes (`0` success, `2` config/usage, `124` turn timeout). `MockProvider`
  is gated to debug builds (release refuses mock with exit 2). See
  [`docs/HEADLESS_CONTRACT.md`](docs/HEADLESS_CONTRACT.md).
- **Process-sandbox trait slot (WP-2).** `ProcessSandbox` trait +
  `SandboxProfile`/`Enforcement`/`ExecSandboxContext`/`WrappedCommand` types
  hold the C1–C4 semantics (`wrap` returns env **additions/overrides**; stateful
  lifecycle; async `probe`; per-call `cwd`) a real backend fills when the shared
  `saorsa-sandbox` crate ships (MVP 4 / 4e). With no backend attached, spawn
  behavior is byte-identical to 0.5. Degrade arms are fail-loud (`tracing::warn!`).
- **Embedding-first dependency guard (WP-3).** A CI test asserts
  `fluers-core` and `fluers-runtime` pull **no** `reqwest`/`hyper`/`axum`/`sqlx`/
  `opentelemetry`, directly or transitively (id-keyed resolve-graph walk, dev-only
  edges skipped). Falsifiable; verified both direct + transitive. An in-process
  `ModelProvider` example proves the trait accepts a zero-network backend. See
  [`docs/EMBEDDING.md`](docs/EMBEDDING.md).
- **Skill-packaging alignment gate (WP-4).** `docs/design/skills-packaging.md`
  aligns fluers to fae's `MANIFEST.json` schema v1 (source-verified): integrity
  gated on executability (instruction-only permits null; executable requires a
  populated SHA-256 checksum map with discovery + pre-execution re-verify);
  signing is integrity-only (empty hook). No third format invented.
- **macOS CI runner.** `.github/workflows/ci.yml` now compiles + tests on
  `macos-latest` alongside ubuntu — macOS is a first-class target (fae embeds
  there; future Seatbelt wiring is platform-specific).

### Changed

- **`CoreError::TurnTimeout`** split from `Cancelled` so the CLI maps turn-budget
  timeouts to exit `124` (timeout convention) vs `1` (cancellation) by type, not
  string-matching.
- **`MVP4_PLAN.md` 4e redefined** from "remote sandbox (E2B/Daytona)" to "wire
  the shared `saorsa-sandbox` crate"; E2B/Daytona demoted to backlog (neither
  consumer needs a remote container sandbox).
- **README status** + **PORTING_PLAN** updated to reflect the production-readiness
  reordering (WP-1..4 landed ahead of MVP 3.5/4; MVP 3.5 build/deploy/images stay
  last).

### Security

- Spawned processes route through the `ProcessSandbox` backend when configured
  (exec site: `env_clear` + minimal allowlist + backend additions; grep site:
  parent env inherited + additions). In-process file tools stay fd-anchored
  (containment, not a security boundary). See [`SECURITY.md`](SECURITY.md).

> **Note for consumers crossing from ≤0.5.1:** the exec env-clear behavior change
> shipped in **0.5.2**, not 0.6.0 — see the [0.5.2] entry above. 0.6.0 introduces
> no environment-behavior change.

[0.5.2]: https://github.com/saorsa-labs/fluers/releases/tag/v0.5.2
[0.6.0]: https://github.com/saorsa-labs/fluers/releases/tag/v0.6.0
