# Fluers Production-Readiness Brief (implementation mega-prompt)

> Hand this document, verbatim, to the implementing dev team / agent session.
> It is self-contained: context, constraints, work packages, acceptance
> criteria, and reporting format. Authored 2026-07-02 from the session-lead
> review of the x0x-symphony sandbox draft and the fluers codebase at v0.5.2.

---

## ROLE & MISSION

You are implementing the production-readiness milestone for **fluers**, the
Rust agent-harness layer of the Saorsa stack. Your mission is to complete the
six work packages below, in order, keeping `main` green after every landing.
"Production ready" means: fluers is drivable headlessly by x0x-symphony as a
child runner, embeddable by fae as a library, shaped to accept the shared
`saorsa-sandbox` backend without rework, and holds Saorsa quality standards
throughout. You are NOT porting more of Flue in this milestone; you are
hardening and integrating what exists.

## CONTEXT: THE STACK

```
fae            product — local head-butler agent (orb UI, skills, forge, nightly retraining)
  ├── fluers        harness — agent loop, tools, skills, sessions, sandbox   ← YOU ARE HERE
  ├── x0x-symphony  work distribution — issues, claims, workspaces, runners, signed handoffs
  └── x0x           transport — PQC gossip, identity, DMs, groups
```

Four **binding decisions** (settled direction from David — not suggestions):

1. **Do NOT build a sandbox.** x0x-symphony implements the ecosystem sandbox
   (XSY-0027, design: `../x0x-symphony/docs/design/sandbox-profiles-draft.md`
   — layered `wrap(argv)` + `probe() -> FullyEnforced|Partial|Unavailable`,
   srt default backend, native Seatbelt/bubblewrap Tier 2, fail-closed for
   untrusted work). Its backends will be extracted into a shared crate
   (working name `saorsa-sandbox`). Fluers' job now is **trait shape only**;
   sandbox implementations stay stubbed.
2. **The headless runner contract is fluers' first deliverable.** x0x-symphony
   drives coding agents as child processes (see
   `../x0x-symphony/crates/x0x-symphony-runner-shell/src/runner.rs` and
   `../x0x-symphony/docs/design/symphony.md` §5.2). `fluers run` must speak
   that contract so it becomes a symphony RunnerSpec preset (config-only
   integration; symphony's issue is blocked on this).
3. **Layer discipline is a hard boundary.** Fluers never grows
   work-distribution concerns (claims, issue tracking, handoffs — symphony's
   job) or transport (x0x's job). If any task looks like "distribute agents
   across machines" or "agent-to-agent messaging", STOP and raise it.
   Conversely: sessions, tools, skills, the agent loop, and the model
   abstraction are fluers' alone.
4. **fae's embedding constrains the core.** fae runs local models (mistral.rs
   on Metal/CPU, llama.cpp fallback): the `ModelProvider` abstraction must
   support in-process providers (no remote-HTTP assumption). fluers-runtime
   stays embedding-first: no mandatory Postgres/server/otel in the core path.
   Skill packaging must align with fae's signed-manifest + SHA-256 scheme.

## CURRENT STATE (verified 2026-07-02)

- MVP 0–3 are **done and live-verified** (see `docs/PORTING_PLAN.md`): agent
  loop, OpenAI-compatible provider (OpenRouter/MiniMax), real SSE streaming,
  cancellation, budgets, `--session` JSON-file resume, axum HTTP server + SDK.
- `fluers-core` has **no HTTP dependency** — `ModelProvider`
  (`crates/fluers-core/src/model.rs:95`) is already transport-agnostic.
- `fluers-runtime` depends only on core + tokio + serde + rustix — the
  embedding-first constraint already holds. Your job is to *prove and guard*
  it, not refactor.
- The exec chokepoint is `LocalSessionEnv::exec`
  (`crates/fluers-runtime/src/local_env.rs:458`) — runs `sh -c <command>`
  with fd-anchored cwd, env-clear + allowlist (`safe_exec_env`), timeout
  (exit 124), kill_on_drop. A second spawn site is the `grep` shell at
  `local_env.rs:606`. Current isolation is path-confinement only —
  `SECURITY.md` says explicitly it is NOT a security boundary. That stays
  true until saorsa-sandbox lands; do not change it.
- The `Sandbox` trait is a 75-line SessionEnv factory at
  `crates/fluers-runtime/src/sandbox.rs:21` (`name()` + `env_for(workdir)`).
- CLI: `fluers run` takes `--prompt` as a flag; `tracing_subscriber` writes
  to **stdout** (`crates/fluers-cli/src/main.rs:40`) — both must change for
  headless mode.

## NON-NEGOTIABLE CONSTRAINTS

- **Quality gate:** `just check` green (fmt, clippy `-D warnings`, nextest,
  doc). Zero warnings. No `unwrap()`, `expect()`, `panic!()`, `todo!()`,
  `unimplemented!()` in production code (tests OK). All public APIs
  documented. The workspace lint deny-set already enforces this — do not
  weaken it.
- **Surgical changes:** touch only what each work package requires. No
  speculative abstractions, no adjacent refactors.
- **Every WP lands as its own PR** with tests, on a branch off `main`;
  `main` stays green between WPs.
- **Do not implement sandbox backends** (no Seatbelt profiles, no bubblewrap
  arg builders, no seccomp, no srt invocation). Shape only (WP-2).
- **Fail loud:** if an acceptance criterion cannot be met, say so in the
  report; never mark a box done with skipped steps.

---

## WORK PACKAGES (execute in order; WP-3/WP-4 may run parallel to WP-1/WP-2)

### WP-1 — Headless runner contract  [size S: 1–2 days]  ← FIRST, unblocks symphony

Add `--headless` to `fluers run` so symphony's `ShellRunner` can drive fluers
exactly as it drives any preset. Contract (derived from
`x0x-symphony-runner-shell/src/runner.rs` — reread it before coding):

| Aspect | Requirement |
|---|---|
| Invocation | `fluers run --headless [--model M] [--session ID --sessions-dir DIR] [--max-turns N]` — flags only; never a shell; nothing rendered from external fields into argv |
| Prompt | Read from **stdin until EOF** (symphony writes the prompt then closes the pipe). Never block on a tty; never prompt interactively. Empty stdin ⇒ exit 2 |
| Turn model | One process invocation = one turn. Multi-turn continuity via the existing `--session` JSON-file resume with `--sessions-dir` inside the workspace (symphony respawns per turn — this maps 1:1) |
| stdout | Agent output ONLY: streamed text deltas, final assistant message last. No banners, no ANSI, no log lines |
| stderr | ALL diagnostics. Move `tracing_subscriber` to stderr in headless mode (today it defaults to stdout at `crates/fluers-cli/src/main.rs:40` and would corrupt the stream) |
| Exit codes | `0` turn succeeded · `1` turn failed (agent error, max-turns exhausted) · `2` config/usage error (bad flags, missing key, empty prompt) · `124` internal turn-budget timeout. Implement via `std::process::ExitCode`, not `panic`/`anyhow` bubbling to a generic 1 |
| Env | Must run correctly under `env_clear` + allowlist. Document required secrets per provider (e.g. `OPENROUTER_API_KEY`) — symphony denies `*_TOKEN/_KEY/_SECRET` names unless listed in `allow_secret_env`, and that default-deny is correct; do not rename keys to dodge it |
| Process group | No detaching/daemonizing; all children (bash-tool spawns) stay in the caller's process group so symphony's whole-group SIGKILL reaps everything |

Deliverables:
1. Implementation in `fluers-cli` (flag, stdin read, stderr tracing, exit-code
   mapping).
2. `docs/HEADLESS_CONTRACT.md` documenting the table above **plus** a worked
   symphony preset example:
   ```toml
   [runner]
   command = "fluers"
   args = ["run", "--headless", "--session", "sym-{issue}", "--sessions-dir", ".fluers/sessions"]
   allow_secret_env = ["OPENROUTER_API_KEY"]
   ```
3. Integration test that drives `fluers run --headless` exactly as
   `ShellRunner` does: spawn with argv + `env_clear` + allowlist, write prompt
   to stdin, close stdin, capture stdout/stderr separately, assert exit codes
   for success / config-error / timeout paths, assert stdout contains zero
   tracing output. Use the mock provider (CI-safe, no keys).

Acceptance: the integration test passes on macOS and Linux; a second
invocation with the same `--session` resumes context (assert the model sees
turn-1 history); `just check` green.

### WP-2 — Sandbox trait reshape + symphony feedback  [size S: 1–2 days]

**Shape only. Implementations stay stubbed.** Reshape fluers' sandbox surface
so a `wrap(argv)+probe()` backend slots in when `saorsa-sandbox` ships:

1. In `fluers-runtime`, define the *slot* (types only, no backend logic):
   ```rust
   /// Mirrors the saorsa-sandbox (XSY-0027) contract. Local placeholder
   /// until the shared crate is published; then re-export from it.
   pub enum Enforcement { FullyEnforced, Partial, Unavailable }

   pub struct ExecSandboxContext {
       pub workspace_path: PathBuf,
       pub cwd: Option<PathBuf>,        // per-call cwd; None = workspace_path
       pub profile: SandboxProfile,     // ReadOnly | RepoWrite | NoNetwork | FullDev | CiOnly
       pub egress: Vec<String>,
   }

   pub struct WrappedCommand {
       pub argv: Vec<String>,
       pub env: BTreeMap<String, String>,   // backend-required additions
   }

   #[async_trait]
   pub trait ProcessSandbox: Send + Sync {
       async fn prepare(&self, ctx: &ExecSandboxContext) -> RuntimeResult<()>;
       fn wrap(&self, argv: &[String], ctx: &ExecSandboxContext) -> RuntimeResult<WrappedCommand>;
       async fn probe(&self, profile: &SandboxProfile) -> RuntimeResult<Enforcement>;
       async fn shutdown(&self) -> RuntimeResult<()>;
   }
   ```
   Name it `ProcessSandbox` to avoid colliding with the existing `Sandbox`
   SessionEnv-factory trait (`sandbox.rs:21`), which keeps its name and role.
2. `LocalSandbox::with_exec_sandbox(backend: Arc<dyn ProcessSandbox>, policy: SandboxPolicy)`
   where `SandboxPolicy { profile, egress, on_unavailable: Refuse|Degrade }`.
   `env_for` calls `probe` at session construction and **fail-closes**
   (returns an error, loudly) when policy requires `FullyEnforced` and the
   probe reports less — mirroring symphony's refuse-to-dispatch semantics.
3. `LocalSessionEnv` threads the optional backend to BOTH spawn sites
   (`exec` at `local_env.rs:458`, grep shell at `local_env.rs:606`), wrapping
   as `wrap(["sh", "-c", cmd])` — the shell runs *inside* the boundary. With
   no backend configured, behavior is byte-identical to today (assert this
   with the existing test suite).
4. Update `SECURITY.md`: document the enforced-boundary split (spawned
   processes go through ProcessSandbox when configured; in-process file tools
   remain under fd-anchored containment by design) and replace the
   "chroot/landlock/seatbelt later" roadmap item with the saorsa-sandbox
   integration plan.
5. **File the feedback to the symphony team** (session lead relays; put the
   text in the PR description) — four trait-shape requests, needed while
   XSY-0027 can still absorb them:
   - **C1:** `wrap` must return env additions too (`WrappedCommand`), not
     bare argv — srt's proxy env/CA vars die under the runner's `env_clear`.
   - **C2:** backend must be stateful with `prepare/shutdown` — srt-per-exec
     boots Node on every call; fluers spawns dozens of short-lived commands
     per turn and needs initialize-once/wrap-cheap.
   - **C3:** `probe` should be async (it spawns children; all consumers are
     tokio).
   - **C4:** context needs optional per-call `cwd` (bubblewrap `--chdir`;
     parent `current_dir` doesn't survive mount-ns pivots).
   - Strategic note: prioritize native (no-Node) Tier 2 backends in the
     saorsa-sandbox extraction — fae ships to end users who won't have Node.

Acceptance: workspace compiles with the new types; all existing runtime tests
pass unchanged with no backend configured; a test with a mock
`ProcessSandbox` asserts (a) wrap is applied at both spawn sites, (b)
`Refuse` policy + `Partial` probe ⇒ `env_for` errors, (c) wrap-injected env
survives into the child. `just check` green.

### WP-3 — Embedding-first guard + local-provider proof  [size S: 1 day]

1. Add an in-process `ModelProvider` example (`examples/` or a
   `#[cfg(test)]` provider in `fluers-providers`) that implements the trait
   over a local closure/state machine — zero network, zero HTTP types —
   proving the trait accepts what fae needs for mistral.rs/llama.cpp. Do NOT
   add a mistralrs dependency; fae owns the real implementation.
2. Add a CI-enforced dependency guard: a test (e.g. parsing
   `cargo metadata`) asserting `fluers-core` and `fluers-runtime` have no
   dependency on `reqwest`/`hyper`/`axum`/`sqlx`/`opentelemetry` — so the
   embedding-first constraint cannot regress silently.
3. One-page `docs/EMBEDDING.md`: how fae embeds fluers-runtime (construct
   agent + provider + sandbox + session store in-process), what's
   deliberately excluded from the core path.

Acceptance: guard test fails if a forbidden dep is added (verify by
temporarily adding one locally — do not commit); example compiles in CI.

### WP-4 — Skill-packaging alignment gate  [size S: design-only]

BEFORE any SKILL.md frontmatter/injection work (deferred from MVP 2): obtain
and read fae's signed-manifest + SHA-256 skill scheme. Write
`docs/design/skills-packaging.md`: fluers' skill format aligned to fae's
scheme, or each divergence documented with a reason. No third format. No
implementation in this WP — it gates future skill work.

Acceptance: doc exists, session lead signs off before skill implementation
starts. If fae's scheme is not yet available, record that as a blocker in the
report — do not guess.

### WP-5 — MVP 4, rescoped  [size M per slice; only after WP-1..4]

Order: 4a Postgres → 4b mem0 → 4c OTel → 4d MCP → 4f subagents (per
`docs/MVP4_PLAN.md`), with these changes:
- **4e is redefined** as "wire the published `saorsa-sandbox` crate into the
  WP-2 slot" (delete the placeholder types, re-export the real ones, add the
  probe matrix to CI where the host supports it). Config + wiring only —
  if you find yourself writing Seatbelt or bwrap logic, stop: wrong layer.
- E2B/Daytona remote-container sandbox: **demoted to optional/backlog** —
  neither fae nor symphony needs it.
- All adapters stay adapters: Postgres/otel/server must never become
  dependencies of fluers-core/runtime (the WP-3 guard enforces this).

### WP-6 — Hardening & release  [size S–M]

1. **CI:** add a macOS runner to `.github/workflows/ci.yml` (currently
   ubuntu-only despite macOS being a first-class target — the headless
   contract and future Seatbelt wiring need both platforms tested).
2. Docs pass: `README.md` status section, `docs/PORTING_PLAN.md` updated with
   the reordering (H-phases above MVP 3.5/4), `SECURITY.md` current.
3. `docs/MVP4_PLAN.md`: record the 4e redefinition and E2B demotion.
4. Release `0.6.0` via the standard flow (`/gsd-commit-and-release minor`):
   version bump, full validation, tag, CI green before declaring done.
5. MVP 3.5 (build/deploy, container images) stays LAST — fae embeds the
   library and symphony runs the binary; images serve neither consumer now.

---

## EXECUTION ORDER & PARALLELISM

```
WP-1 (headless)  ──┐
WP-2 (trait)     ──┼──►  WP-5 (MVP4 slices)  ──►  WP-6 (release)
WP-3 (embedding) ──┤        (4e waits on saorsa-sandbox publishing)
WP-4 (skills gate)─┘
```
WP-1..4 are independent and may be parallelized across agents/branches;
WP-1 has the highest external urgency (symphony is blocked on it). Merge
order on conflict: WP-1 first.

## GLOBAL DEFINITION OF DONE

- [ ] WP-1 integration test green on macOS + Linux; symphony preset documented
- [ ] WP-2 types compile; fail-closed test green; C1–C4 feedback delivered
- [ ] WP-3 dep-guard active in CI; in-process provider example compiles
- [ ] WP-4 alignment doc signed off (or blocker recorded)
- [ ] `just check` green on `main` after every WP
- [ ] No new `unwrap`/`expect`/`panic`/`todo` in production code (CI enforces)
- [ ] CI includes macOS; release 0.6.0 tagged with CI green

## REPORTING

After each WP, report: what landed (PR link), what's verified (test names +
platforms), deviations from this brief and why, and any blocker — explicitly.
Never report "done" over a skipped criterion. The session lead audits against
the checklists above.
