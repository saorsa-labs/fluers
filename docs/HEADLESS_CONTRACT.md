# Headless Runner Contract

> `fluers run --headless` is drivable as a **child process** by
> x0x-symphony's `ShellRunner` (see
> `../x0x-symphony/crates/x0x-symphony-runner-shell/src/runner.rs`), exactly as
> any preset is driven. This document is the binding contract; symphony becomes
> a fluers RunnerSpec preset with **config-only integration** (no code in
> symphony knows about fluers specifically).

Authored with the v0.6.0 headless landing. Mirrors the table in
`docs/DEV_BRIEF.md` (WP-1) plus the verified details.

## Contract

| Aspect | Requirement |
|---|---|
| **Invocation** | `fluers run --headless [--model M] [--provider P] [--session ID --sessions-dir DIR] [--max-turns N] [--turn-timeout-ms MS]` — flags only. Never a shell; nothing rendered from external/issue fields into argv. |
| **Prompt** | Read from **stdin until EOF** (symphony writes the prompt then closes the pipe). Never blocks on a tty; never prompts interactively. Empty stdin ⇒ exit `2`. `--prompt` is rejected in headless (ambiguous source) ⇒ exit `2`. Stdin must be a **pipe** (not a tty) or fluers exits `2`; prompts are bounded to **1 MiB** (overflow ⇒ exit `2`). |
| **Turn model** | One process invocation = one turn. Multi-turn continuity via the existing `--session` JSON-file resume (`--sessions-dir` inside the workspace). Symphony respawns per turn — this maps 1:1. |
| **stdout** | Agent output ONLY: streamed text deltas, final assistant message last. No banners, no ANSI, no log/tracing lines. (Text-only runs stream deltas live; tool-enabled runs emit the final assistant message after the tool loop completes — still stdout-pure.) |
| **stderr** | ALL diagnostics. `tracing` is redirected to stderr in headless mode; the `→ …` status banners also go here. |
| **Exit codes** | `0` turn succeeded · `1` turn failed (agent error, max-turns exhausted) · `2` config/usage error (bad flags, missing key, empty prompt) · `124` turn-budget timeout. Implemented via `std::process::ExitCode`, never `panic`/`anyhow` bubbling to a generic `1`. |
| **Env** | Runs correctly under `env_clear` + allowlist. Required secrets are read by **name** from the (allowlisted) environment — symphony denies `*_TOKEN`/`*_KEY`/`*_SECRET` names unless listed in `allow_secret_env`, and that default-deny is correct; do **not** rename keys to dodge it. |
| **Process group** | No detaching/daemonizing. All children (bash-tool spawns) stay in the caller's process group (`process_group(0)` on symphony's side; fluers uses `kill_on_drop` + `SIGKILL`) so symphony's whole-group `SIGKILL` reaps everything. |

## Exit codes

| Code | Meaning | Source |
|---|---|---|
| `0` | turn succeeded | `run()` returned `Ok(())` |
| `1` | turn failed (agent error, `max_turns` exhausted, cancellation, I/O) | `RunError::Failed` |
| `2` | config/usage error (bad flags, missing API key, empty prompt, `--prompt`+`--headless`, tty stdin, oversized prompt, `--list-sessions`+`--headless`, unsafe `--session` alias) | `RunError::Usage` — also clap's own usage errors |
| `124` | per-turn deadline elapsed (`--turn-timeout-ms`) | `RunError::TurnTimeout`, mapped from `fluers_core::CoreError::TurnTimeout` |

`124` matches the `timeout(1)` convention and the bash tool's own timeout exit
code. A *caller-initiated* cancellation (`CoreError::Cancelled`, e.g. SIGINT) is
distinct from a deadline and maps to `1`, not `124`.

### Note on `--turn-timeout-ms` scope

`--turn-timeout-ms` budgets the **model provider call** (the `invoke`/stream
read), not whole-turn wall-clock. Tool execution runs *after* the provider
returns and is governed by each tool's own timeout (the bash tool's
`timeout_ms`, the grep tool's fixed 30s ceiling). A turn can therefore take
longer than `--turn-timeout-ms` if the model issues long-running tool calls.
Symphony's retry signal (`124`) fires only on a provider deadline. This is
intentional (the turn budget is the model-latency budget) and consistent with
the pre-headless behavior.

## Required secret environment variables

These are read by name by the providers; symphony must list them in
`allow_secret_env`:

| Provider (`--provider`) | Env var | Notes |
|---|---|---|
| `openrouter` (default) | `OPENROUTER_API_KEY` | Required (non-empty). |
| `minimax` | `MINIMAX_API_KEY` | Required (non-empty). |
| `custom` | `<api_key_env>` (default `OPENAI_API_KEY`) | Set with `--api-key-env`; **not** required for localhost servers. |
| `mock` | — | CI/test provider; no key, no network. **Debug builds only** — gated behind `cfg(debug_assertions)` so a release/production binary refuses it with exit `2` (fail-loud: a misconfigured preset can't silently get fake responses). |

> **Do not** name a secret to dodge the `*_KEY`/`*_TOKEN`/`*_SECRET` deny rule —
> list it in `allow_secret_env` instead.

## Worked symphony preset example

```toml
# A fluers RunnerSpec preset. Drop into symphony's preset registry; no symphony
# code change is required — the ShellRunner spawns this argv verbatim.
[runner]
command = "fluers"
args = ["run", "--headless", "--session", "sym-{issue}", "--sessions-dir", ".fluers/sessions"]
allow_secret_env = ["OPENROUTER_API_KEY"]
```

- `--session "sym-{issue}"` — a non-UUID alias. Fluers hashes it (v5 over a
  fixed namespace) to a **deterministic** internal UUID, so the same alias
  resumes the same on-disk JSON session across invocations and machines. The
  human-readable alias stays in symphony's logs; fluers echoes the resolved
  UUID to stderr for debugging.
- `--sessions-dir ".fluers/sessions"` — kept **inside the workspace** so
  session state is colocated with the work and cleaned up with it.
- `--provider`/`--model` may be added (or left to `fluers.toml` in the
  workspace root).

## What symphony's runner does (for implementers)

For reference, symphony's `ShellRunner` (already implemented, XSY side):

1. Resolves the `RunnerSpec` argv + a per-session `env_allowlist`.
2. `env_clear()` + applies the allowlist; rejects `*_TOKEN`/`*_KEY`/`*_SECRET`
   unless in `allow_secret_env`.
3. Spawns with `Stdio::piped()` on all three streams and `process_group(0)`.
4. Writes the prompt to stdin, then `shutdown()` (EOF).
5. Streams stdout/stderr until the child exits; maps the exit status to a
   `TurnOutcome`.

Fluers' headless mode is shaped to satisfy steps 3–5 exactly.

## Constraints honored

- **Layer discipline:** no work-distribution (claims, issues, handoffs) or
  transport concerns leak into fluers via this contract. Symphony owns the
  process orchestration; fluers owns one turn.
- **Surgical:** the headless flag reuses the existing agent loop, `--session`
  JSON resume, streaming path, and `tracing` plumbing — it adds a stdin read,
  an exit-code mapping, and a stderr tracing writer. No new dependencies.
- **CI-safe testing:** the integration test (`crates/fluers-cli/tests/headless.rs`)
  uses the in-process `mock` provider — no API keys, no network — and asserts
  every exit-code path plus cross-invocation resume.
