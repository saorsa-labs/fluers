# Migration Guide

This guide documents runtime behavior changes that are **invisible to
`cargo check`** — changes where the public API (types, signatures) is stable but
the *behavior* behind it differs. Compile success is necessary but not
sufficient to verify a bump; the items below must be checked at runtime.

## Crossing ≤0.5.1 → ≥0.5.2: model-run exec clears the parent environment

**Shipped in v0.5.2** (commit `b1506d0`, "harden exec env"). Applies to every
release ≥0.5.2, including 0.6.0 — crossing from 0.5.2 to 0.6.0 introduces **no**
environment-behavior change.

### What changed

Before 0.5.2, the `bash`/exec tool (`LocalSessionEnv::exec`, which backs the
"Run Shell" tool registered via `mvp_tools_with_limits`) spawned `sh -c` with
the **full parent environment inherited**. From 0.5.2, exec calls `.env_clear()`
then re-applies a **strict minimal allowlist** (`safe_exec_env()`) before
spawning.

**Allowlist:** `PATH`, `HOME`, `USER`, `LOGNAME`, `SHELL`, `TMPDIR`, `TZ`,
`LANG`, `LANGUAGE`, and anything `LC_*`-prefixed. Every other environment
variable is stripped. The allowlist deliberately does **not** broad-prefix-match
`LANG` — so `LANGCHAIN_API_KEY` / `LANGFUSE_SECRET_KEY` are stripped, not
preserved.

### Why

Secret-leak prevention. A prompt-injected model can no longer exfiltrate
provider keys or tokens from a model-run command (`env | grep KEY`,
`echo $OPENAI_API_KEY`). This is intentional hardening, not a regression to roll
back.

### Impact on consumers

This change is **invisible to `cargo check`** — types and signatures are
unchanged across the boundary. It only surfaces at runtime:

- **Model `bash` calls** that read a non-allowlisted env var now receive an empty
  value. For secret-adjacent reads (API keys, tokens) this is the intended win.
  For legitimate config reads (a custom `$MY_TOOL_CONFIG`, a credential a skill
  expects) this is a behavior change to verify.
- **Skills / tool scripts** that read non-allowlisted env via inheritance break
  silently — they compile and deploy, then see empty values at runtime.

### Migration paths

1. **Accept the strip** and migrate env-dependent code off parent-env
   inheritance (read config from files or explicit arguments instead).
2. **Explicit env/secret bindings that survive `env_clear`** are the planned
   long-term path (WP-5). They will be **trusted-host / policy-controlled only**
   (never model-requested), **exact-name allowlisted** (no broad prefixes),
   **redacted/audited**, with **collisions reconciled under the locked D1
   sandbox contract**, and **falsifiable-tested** in both directions. Tracked in
   `TODO-d3d1271c`; scheduled with WP-5 and **decoupled from** the
   `saorsa-sandbox` extraction (XSY-0042) — it composes with 4e's policy surface
   but need not wait for it. Until then, there is **no** backend-independent
   env-injection channel: `wrapped.env` is empty unless a `ProcessSandbox`
   backend is attached, and `LocalSessionEnv::new` attaches none.

### Grep tool — unchanged

The `grep` tool intentionally does **not** `env_clear` (it inherits the parent
env) in all of 0.5.0–0.6.0. grep reads file *contents*, not environment-variable
*values*; env affects grep's behavior/locale (`LC_*`, `PATH`), not its output.
The residual exposure is "model greps a file containing a secret literal" — a
file-access surface that exec's `env_clear` does not address either.
