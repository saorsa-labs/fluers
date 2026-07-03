//! CLI subcommands.

use clap::Args;
use std::path::PathBuf;
use std::sync::Arc;

use fluers_core::message::{AgentMessage, ContentBlock, Role};
use fluers_core::tool::Tool;
use fluers_core::{run_agent, run_agent_streaming, Model, RunConfig, StreamEvent};
use fluers_providers::OpenAiCompatibleProvider;
use fluers_runtime::{Limits, LocalSessionEnv};
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;

/// Redact the password component of any `postgres://user:pass@host` URL
/// embedded in a driver error string, so credentials never leak to stderr
/// or downstream logs. Leaves the rest of the message intact for debugging.
fn redact_postgres_url(message: &str) -> String {
    // Match `postgres[ql]://user:pass@` and replace `pass` with `***`.
    // Keep it simple and robust: operate on the whole message.
    let mut out = String::with_capacity(message.len());
    let bytes = message.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if message[i..].to_ascii_lowercase().starts_with("postgres") {
            // Look for `://` after `postgres` or `postgresql`.
            let rest = &message[i..];
            let scheme_len = if rest.to_ascii_lowercase().starts_with("postgresql://") {
                13
            } else if rest.to_ascii_lowercase().starts_with("postgres://") {
                11
            } else {
                out.push(bytes[i] as char);
                i += 1;
                continue;
            };
            // Find the end of this URL (next whitespace or end of string).
            let url_end = message[i..]
                .char_indices()
                .skip(scheme_len)
                .find(|(_, c)| c.is_whitespace())
                .map(|(idx, _)| i + idx)
                .unwrap_or(message.len());
            let url = &message[i..url_end];
            out.push_str(&redact_url_password(url));
            i = url_end;
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    out
}

/// Replace the password in a single URL with `***`, if present.
fn redact_url_password(url: &str) -> String {
    // Split on `://`, then on the first `@` in the authority.
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    let Some(at_idx) = rest.find('@') else {
        return url.to_string(); // no userinfo
    };
    let userinfo = &rest[..at_idx];
    let host_and_path = &rest[at_idx..]; // includes the '@'
    let Some((user, _password)) = userinfo.split_once(':') else {
        return url.to_string(); // no password
    };
    format!("{scheme}://{user}:***{host_and_path}")
}

/// `fluers version`
pub(crate) fn version() -> anyhow::Result<()> {
    println!("fluers {}", env!("CARGO_PKG_VERSION"));
    println!("  crates: fluers-core fluers-runtime fluers-providers fluers-cli fluers-sdk fluers-mcp fluers-postgres fluers-otel");
    println!("  upstream: Flue (https://github.com/withastro/flue) — Apache-2.0");
    Ok(())
}

/// Args for `run`.
#[derive(Args, Debug)]
pub(crate) struct RunArgs {
    /// Model id. OpenRouter: `minimax/minimax-m3`, `anthropic/claude-sonnet-4`,
    /// etc. MiniMax direct: `MiniMax-M3`.
    #[arg(long)]
    pub model: Option<String>,
    /// Provider backend: `openrouter` (default), `minimax`, or `custom`.
    #[arg(long)]
    pub provider: Option<String>,
    /// Custom base URL (with `--provider custom`). Ignored otherwise.
    #[arg(long)]
    pub base_url: Option<String>,
    /// The prompt to run.
    #[arg(long)]
    pub prompt: Option<String>,
    /// Headless mode: read the prompt from stdin until EOF, stream the agent's
    /// reply to stdout, and emit ALL diagnostics to stderr. Designed to be
    /// driven as a child process (one invocation = one turn). See
    /// `docs/HEADLESS_CONTRACT.md`. Mutually exclusive with `--prompt`.
    #[arg(long, default_value_t = false)]
    pub headless: bool,
    /// Working directory the sandbox is rooted in (default: cwd).
    #[arg(long)]
    pub workdir: Option<PathBuf>,
    /// Maximum model turns.
    #[arg(long)]
    pub max_turns: Option<usize>,
    /// Per-turn provider deadline, in milliseconds.
    #[arg(long)]
    pub turn_timeout_ms: Option<u64>,
    /// How many tool calls may run in parallel within a turn (1 = sequential).
    #[arg(long)]
    pub tool_concurrency: Option<usize>,
    /// Disable all tools (text-only round-trip).
    #[arg(long, default_value_t = false)]
    pub no_tools: bool,
    /// Stream tokens to stdout as they arrive (text-only; falls back to
    /// non-streaming when tools are enabled).
    #[arg(long, default_value_t = false)]
    pub stream: bool,
    /// Override the env var name the API key is read from (custom provider).
    #[arg(long)]
    pub api_key_env: Option<String>,
    /// Optional TOML config file (see `Config`). Defaults to `fluers.toml` if present.
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Session id to resume. If omitted, a new session is created (and its id
    /// printed). If the id exists on disk, the conversation is continued;
    /// otherwise a new session with that id is started.
    #[arg(long)]
    pub session: Option<String>,
    /// Directory for JSON session files (default: `~/.fluers/sessions`).
    /// Ignored when `--database-url` is set.
    #[arg(long)]
    pub sessions_dir: Option<PathBuf>,
    /// Postgres connection URL for session persistence (e.g.
    /// `postgres://user:pass@host:5432/db`). When set, sessions are persisted
    /// to Postgres instead of JSON files. Falls back to the
    /// `FLUERS_DATABASE_URL` environment variable so credentials need not
    /// appear in shell history / `ps` output.
    #[arg(long, env = "FLUERS_DATABASE_URL")]
    pub database_url: Option<String>,
    /// mem0 base URL for semantic long-term memory (e.g.
    /// `https://api.mem0.ai`). Memory is enabled only when this **and**
    /// `--memory-user-id` are both set. Falls back to `FLUERS_MEM0_URL`.
    #[arg(long, env = "FLUERS_MEM0_URL")]
    pub memory_url: Option<String>,
    /// mem0 API key (sent as `Authorization: Token <key>`). Falls back to
    /// `FLUERS_MEM0_API_KEY`.
    #[arg(long, env = "FLUERS_MEM0_API_KEY")]
    pub memory_api_key: Option<String>,
    /// Per-user partition id for semantic memory. Falls back to
    /// `FLUERS_MEMORY_USER_ID`.
    #[arg(long, env = "FLUERS_MEMORY_USER_ID")]
    pub memory_user_id: Option<String>,
    /// Maximum memories to inject into the system prompt for new sessions
    /// (default 5).
    #[arg(long, default_value_t = 5)]
    pub memory_limit: usize,
    /// OTLP collector endpoint for OpenTelemetry span export (e.g.
    /// `http://localhost:4318/v1/traces`). When set, spans are exported via
    /// OTLP; otherwise events are logged via tracing. Falls back to
    /// `FLUERS_OTEL_ENDPOINT`.
    #[arg(long, env = "FLUERS_OTEL_ENDPOINT")]
    pub otel_endpoint: Option<String>,
    /// Which declared agent profile to run (from `[agents.<name>]` in the
    /// config file). Defaults to `"default"` when the config declares agents;
    /// ignored in legacy mode (no `[agents.*]`).
    #[arg(long)]
    pub agent: Option<String>,
    /// List persisted session ids and exit.
    #[arg(long, default_value_t = false)]
    pub list_sessions: bool,
}

/// Args for `dev`.
#[derive(Args, Debug)]
pub(crate) struct DevArgs {
    /// Port to serve on.
    #[arg(long, default_value_t = 3000)]
    pub port: u16,
    /// Host/interface to bind. Defaults to loopback (`127.0.0.1`) for safety —
    /// the agents carry the `exec` tool. Binding a non-loopback interface
    /// (e.g. `0.0.0.0`) REQUIRES `--auth-token` or the server refuses to start.
    #[arg(long, default_value = "127.0.0.1")]
    pub host: String,
    /// Bearer token required on all routes except `/health` (and CORS
    /// preflight). Falls back to `FLUERS_SERVER_TOKEN`. REQUIRED for a
    /// non-loopback bind.
    #[arg(long, env = "FLUERS_SERVER_TOKEN")]
    pub auth_token: Option<String>,
    /// Provider backend (default `openrouter`).
    #[arg(long)]
    pub provider: Option<String>,
    /// Model id.
    #[arg(long)]
    pub model: Option<String>,
    /// Working directory the sandbox is rooted in.
    #[arg(long)]
    pub workdir: Option<PathBuf>,
    /// Directory for JSON session files (default: `~/.fluers/sessions`).
    /// Ignored when `--database-url` is set.
    #[arg(long)]
    pub sessions_dir: Option<PathBuf>,
    /// Postgres connection URL for session persistence. When set, dev-server
    /// sessions are persisted to Postgres instead of JSON files. Falls back to
    /// the `FLUERS_DATABASE_URL` environment variable.
    #[arg(long, env = "FLUERS_DATABASE_URL")]
    pub database_url: Option<String>,
    /// mem0 base URL for semantic long-term memory. Falls back to
    /// `FLUERS_MEM0_URL`.
    #[arg(long, env = "FLUERS_MEM0_URL")]
    pub memory_url: Option<String>,
    /// mem0 API key. Falls back to `FLUERS_MEM0_API_KEY`.
    #[arg(long, env = "FLUERS_MEM0_API_KEY")]
    pub memory_api_key: Option<String>,
    /// Per-user partition id for semantic memory. Falls back to
    /// `FLUERS_MEMORY_USER_ID`.
    #[arg(long, env = "FLUERS_MEMORY_USER_ID")]
    pub memory_user_id: Option<String>,
    /// Maximum memories to inject into the system prompt (default 5).
    #[arg(long, default_value_t = 5)]
    pub memory_limit: usize,
    /// OTLP collector endpoint for OpenTelemetry span export. Falls back to
    /// `FLUERS_OTEL_ENDPOINT`.
    #[arg(long, env = "FLUERS_OTEL_ENDPOINT")]
    pub otel_endpoint: Option<String>,
    /// Disable all tools (text-only agent).
    #[arg(long, default_value_t = false)]
    pub no_tools: bool,
    /// Path to a TOML config file. Defaults to `./fluers.toml` if present.
    /// When the config declares `[agents.*]`, the dev server serves the
    /// selected agent (MCP tools + subagent delegation) instead of the legacy
    /// static-tools agent.
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Name of the agent to run (from `[agents.<name>]`). Defaults to
    /// `"default"`. Only used when the config declares agents.
    #[arg(long)]
    pub agent: Option<String>,
}

/// Args for `build`.
#[derive(Args, Debug, Default)]
pub(crate) struct BuildArgs {
    /// Also build a Docker image after the binary (requires Docker).
    #[arg(long, default_value_t = false)]
    pub docker: bool,
    /// Override the Docker image tag (default `fluers:latest`).
    #[arg(long)]
    pub tag: Option<String>,
}

/// Args for `deploy`.
#[derive(Args, Debug)]
pub(crate) struct DeployArgs {
    /// Target platform. Only `docker` is supported (MVP).
    #[arg(long, default_value = "docker")]
    pub target: String,
    /// Host port to publish (maps to the container's 3000). `docker run -p`.
    #[arg(long, default_value_t = 3000)]
    pub port: u16,
    /// Bearer token the containerized server requires. Required for a
    /// network-exposed container (the server refuses a `0.0.0.0` bind without
    /// one). Falls back to `FLUERS_SERVER_TOKEN`.
    #[arg(long, env = "FLUERS_SERVER_TOKEN")]
    pub auth_token: Option<String>,
    /// Trailing args passed to `fluers` inside the container
    /// (everything after `--`).
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub passthrough: Vec<String>,
}

/// Build an optional semantic-memory adapter from the memory flags. Memory is
/// enabled only when `--memory-url` and `--memory-user-id` are both present and
/// non-empty (whitespace-only values are rejected). Returns `Ok(None)`
/// (memory disabled) when either is missing — no error.
fn build_memory_adapter(
    args: &RunArgs,
) -> anyhow::Result<Option<Arc<dyn fluers_memory::MemoryAdapter>>> {
    let url = args
        .memory_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let user_id = args
        .memory_user_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match (url, user_id) {
        (Some(url), Some(_user_id)) => {
            let api_key = args.memory_api_key.clone().unwrap_or_default();
            let adapter = fluers_memory::Mem0RestAdapter::new(url, api_key)
                .map_err(|e| anyhow::anyhow!("memory adapter setup failed: {e}"))?;
            Ok(Some(Arc::new(adapter)))
        }
        (None, None) => Ok(None),
        _ => {
            eprintln!("→ memory disabled: both --memory-url and --memory-user-id are required (and non-empty)");
            Ok(None)
        }
    }
}

/// Resolve a provider from the chosen backend.
/// The outcome category of `fluers run`, mapped to a process exit code.
///
/// `main` translates this into [`std::process::ExitCode`] so the headless
/// runner contract is honored exactly (success `0`, turn failure `1`,
/// usage/config `2`, turn-budget timeout `124`) — no `anyhow` bubbling to a
/// generic `1`. See `docs/HEADLESS_CONTRACT.md`.
#[derive(Debug)]
pub(crate) enum RunError {
    /// Config/usage error (bad flags, missing key, empty prompt, …) → exit `2`.
    Usage(String),
    /// A per-turn deadline elapsed → exit `124` (the `timeout(1)` convention;
    /// also the bash tool's timeout exit code).
    TurnTimeout {
        /// The per-turn deadline that was exceeded, in milliseconds.
        ms: u64,
    },
    /// Any other agent/run failure → exit `1`.
    Failed(String),
}

impl RunError {
    /// Construct a usage/config error.
    fn usage(msg: impl Into<String>) -> Self {
        Self::Usage(msg.into())
    }
}

impl From<anyhow::Error> for RunError {
    fn from(e: anyhow::Error) -> Self {
        Self::Failed(e.to_string())
    }
}

impl From<fluers_core::CoreError> for RunError {
    fn from(e: fluers_core::CoreError) -> Self {
        match e {
            // The one variant that must not collapse into a generic exit `1`.
            fluers_core::CoreError::TurnTimeout { ms } => Self::TurnTimeout { ms },
            other => Self::Failed(other.to_string()),
        }
    }
}

impl From<fluers_runtime::RuntimeError> for RunError {
    fn from(e: fluers_runtime::RuntimeError) -> Self {
        match e {
            // Surface a turn-budget timeout (wrapped from core) as exit `124`.
            fluers_runtime::RuntimeError::Core(fluers_core::CoreError::TurnTimeout { ms }) => {
                Self::TurnTimeout { ms }
            }
            other => Self::Failed(other.to_string()),
        }
    }
}

/// Map an agent-run [`fluers_core::CoreError`] into a [`RunError`], preserving
/// the per-turn timeout as exit `124` and prefixing everything else with the
/// `agent run failed: ` context.
fn map_run_error(e: fluers_core::CoreError) -> RunError {
    match e {
        fluers_core::CoreError::TurnTimeout { ms } => RunError::TurnTimeout { ms },
        other => RunError::Failed(format!("agent run failed: {other}")),
    }
}

/// Stable namespace for [`resolve_session_id`]'s v5 alias hashing.
///
/// A fixed, opaque 128-bit constant (NOT derived from any secret or
/// machine-specific value — just random bytes pinned once). Hardcoded so a
/// given alias (e.g. `sym-123`) always maps to the **same** internal UUID
/// across fluers versions, builds, and machines: resume would break if this
/// changed per run or per host. If it ever MUST change, all prior alias-derived
/// sessions become unresumable — treat edits as a breaking change.
const SESSION_ALIAS_NAMESPACE: uuid::Uuid =
    uuid::Uuid::from_u128(0x44c5_b6f1_2e9a_4f7d_a8c3_0172_9e55_d4b0);

/// Maximum bytes accepted on stdin in headless mode. Guards against a
/// runaway/malicious orchestrator exhausting memory with an unbounded prompt
/// read. Symphonic prompts are small (an issue body + context); 1 MiB is
/// ample headroom. Exceeding it is a usage error (exit 2).
const HEADLESS_MAX_PROMPT_BYTES: u64 = 1024 * 1024;

/// Resolve a `--session` value to an internal [`uuid::Uuid`].
///
/// - A bare UUID is returned unchanged (legacy/normal behavior).
/// - Any other string (e.g. symphony's `sym-<issue>`) is hashed via v5 (SHA-1
///   over [`SESSION_ALIAS_NAMESPACE`]) into a **deterministic** UUID, so the
///   same alias resumes the same on-disk JSON session across invocations.
///
/// This keeps the symphony preset's human-readable `--session "sym-{issue}"`
/// working without widening `SessionId` (a `Uuid` type alias used throughout
/// persistence/runner) to `String`.
fn resolve_session_id(value: &str) -> anyhow::Result<uuid::Uuid> {
    match uuid::Uuid::parse_str(value) {
        Ok(id) => Ok(id),
        Err(_) => {
            // Validate the alias is filesystem-safe AND log-safe even though
            // the on-disk filename ends up being the hashed UUID. Defence in
            // depth: reject path separators, `..`, control/ANSI chars, and
            // non-printable unicode so the alias can't corrupt terminal/log
            // output (it's echoed into stderr banners) or surprise a future
            // change that stores the literal string. Allow only printable
            // ASCII alphanumerics plus `-`, `_`, `.`, and `~` (URL-safe set).
            if value.is_empty()
                || value == ".."
                || value.contains("..")
                || !value.bytes().all(is_safe_alias_byte)
            {
                // Debug-format the value so control/ANSI chars are escaped and
                // cannot corrupt the terminal/log line carrying this message.
                return Err(anyhow::anyhow!(
                    "invalid --session alias {:?}: must be non-empty and use \
                     only [A-Za-z0-9._~-] (no path separators, `..`, control, or ANSI chars)",
                    value
                ));
            }
            Ok(uuid::Uuid::new_v5(
                &SESSION_ALIAS_NAMESPACE,
                value.as_bytes(),
            ))
        }
    }
}

/// Is this byte allowed in a `--session` alias? See [`resolve_session_id`].
///
/// Accepts URL-safe printable ASCII: alphanumerics, `-`, `_`, `.`, `~`.
/// Rejects everything else (path separators, spaces, control/ANSI, non-ASCII).
const fn is_safe_alias_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~')
}

fn build_provider(args: &RunArgs) -> anyhow::Result<Arc<dyn fluers_core::ModelProvider>> {
    match args.provider.as_deref().unwrap_or("openrouter") {
        "mock" => {
            // The mock provider is a test/dev convenience ONLY. Gated behind
            // `debug_assertions` so a release (production) binary fails loud
            // (config error → exit 2) instead of silently serving fake
            // responses — a misconfigured `--provider mock` preset must not
            // produce fake-green runs in production. Debug builds (incl. the
            // binary the integration test spawns, built in the dev profile)
            // keep it available.
            #[cfg(debug_assertions)]
            {
                Ok(Arc::new(fluers_providers::MockProvider::new()))
            }
            #[cfg(not(debug_assertions))]
            {
                Err(anyhow::anyhow!(
                    "the mock provider is unavailable in release builds \
                     (it is a test/dev convenience, not a production backend)"
                ))
            }
        }
        "openrouter" => Ok(Arc::new(
            OpenAiCompatibleProvider::try_openrouter()
                .map_err(|e| anyhow::anyhow!("{e}"))?
                .with_header("X-Title", "fluers")
                .with_header("HTTP-Referer", "https://github.com/saorsa-labs/fluers"),
        )),
        "minimax" => Ok(Arc::new(
            OpenAiCompatibleProvider::try_minimax().map_err(|e| anyhow::anyhow!("{e}"))?,
        )),
        "custom" => {
            let url = args
                .base_url
                .clone()
                .ok_or_else(|| anyhow::anyhow!("--provider custom requires --base-url"))?;
            let envvar = args
                .api_key_env
                .clone()
                .unwrap_or_else(|| "OPENAI_API_KEY".into());
            let key = std::env::var(&envvar).unwrap_or_default();
            // Local servers (llama-server, etc.) need no key: use `new` (no
            // empty-key check) when the host is localhost/127.0.0.1, so users
            // don't need to set a dummy env var. Remote hosts still require a
            // real key.
            let is_local = url.contains("127.0.0.1") || url.contains("localhost");
            if is_local && key.trim().is_empty() {
                Ok(Arc::new(OpenAiCompatibleProvider::new(url, "local-no-key")))
            } else {
                Ok(Arc::new(
                    OpenAiCompatibleProvider::try_new(url, key, envvar)
                        .map_err(|e| anyhow::anyhow!("{e}"))?,
                ))
            }
        }
        other => Err(anyhow::anyhow!(
            "unknown provider `{other}` (openrouter|minimax|custom|mock)"
        )),
    }
}

/// `fluers run`
pub(crate) async fn run(args: RunArgs) -> Result<(), RunError> {
    // Headless: read the prompt from stdin until EOF (symphony writes the
    // prompt then closes the pipe). Done FIRST — it's cheap, has no side
    // effects, and lets a missing prompt fail fast with exit 2 before any
    // provider/config work. `--prompt` is rejected in headless to avoid an
    // ambiguous double source of the prompt.
    let headless_prompt: Option<String> = if args.headless {
        // Reject --list-sessions + --headless BEFORE any stdin read or adapter
        // setup: it's a pure usage error (list-sessions is a management
        // command, not a headless turn; it would print ids to stdout and
        // corrupt the agent-output stream). Failing here avoids DB/network
        // side effects for the rejected case.
        if args.list_sessions {
            return Err(RunError::usage(
                "--list-sessions cannot be combined with --headless",
            ));
        }
        if args.prompt.is_some() {
            return Err(RunError::usage(
                "--prompt cannot be combined with --headless (headless reads stdin)",
            ));
        }
        // The headless contract: never block on a tty. If stdin is an
        // interactive terminal (an orchestrator misconfiguration — symphony
        // always pipes the prompt), fail fast with exit 2 instead of hanging.
        use std::io::IsTerminal;
        if std::io::stdin().is_terminal() {
            return Err(RunError::usage(
                "headless mode requires the prompt on stdin (piped), not a tty",
            ));
        }
        // Bound the read so a runaway/malicious caller can't exhaust memory.
        // Read up to (cap + 1) bytes in ONE pass: if we get more than the cap,
        // the caller exceeded the budget → usage error (exit 2), not a silent
        // truncation. Reading raw bytes (not a string) sidesteps a partial-UTF-8
        // error at the byte boundary; validity is checked after the size check.
        let mut raw = Vec::new();
        tokio::io::stdin()
            .take(HEADLESS_MAX_PROMPT_BYTES + 1)
            .read_to_end(&mut raw)
            .await
            .map_err(|e| RunError::usage(format!("failed to read prompt from stdin: {e}")))?;
        if raw.len() > HEADLESS_MAX_PROMPT_BYTES as usize {
            return Err(RunError::usage(format!(
                "headless prompt exceeds the {HEADLESS_MAX_PROMPT_BYTES}-byte cap"
            )));
        }
        let buf = String::from_utf8(raw)
            .map_err(|e| RunError::usage(format!("headless prompt is not valid UTF-8: {e}")))?;
        if buf.trim().is_empty() {
            return Err(RunError::usage(
                "headless mode requires a non-empty prompt on stdin",
            ));
        }
        Some(buf)
    } else {
        None
    };

    // Load config: explicit --config path, else ./fluers.toml if present.
    let config_path = args
        .config
        .clone()
        .unwrap_or_else(|| PathBuf::from("fluers.toml"));
    let cfg = crate::config::Config::load(&config_path)
        .map_err(|e| RunError::usage(format!("config load failed: {e}")))?;

    // Resolve effective args: CLI flags override config, config overrides defaults.
    let provider_name = args
        .provider
        .clone()
        .or(cfg.provider.clone())
        .unwrap_or_else(|| "openrouter".into());
    let model = args
        .model
        .clone()
        .or(cfg.model.clone())
        .unwrap_or_else(|| "minimax/minimax-m3".into());
    let workdir = args
        .workdir
        .clone()
        .or(cfg.workdir.clone())
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
    let max_turns = args.max_turns.or(cfg.max_turns).unwrap_or(12);
    let turn_timeout_ms = args.turn_timeout_ms.or(cfg.turn_timeout_ms);
    let tool_concurrency = args.tool_concurrency.or(cfg.tool_concurrency).unwrap_or(1);
    let api_key_env = args.api_key_env.clone().or(cfg.api_key_env.clone());

    let merged = RunArgs {
        provider: Some(provider_name),
        model: Some(model),
        base_url: args.base_url.clone().or(cfg.base_url.clone()),
        prompt: args.prompt.clone(),
        headless: args.headless,
        workdir: Some(workdir.clone()),
        max_turns: Some(max_turns),
        turn_timeout_ms,
        tool_concurrency: Some(tool_concurrency),
        no_tools: args.no_tools,
        stream: args.stream,
        api_key_env,
        config: None,
        session: args.session.clone(),
        sessions_dir: args.sessions_dir.clone(),
        database_url: args.database_url.clone(),
        memory_url: args.memory_url.clone(),
        memory_api_key: args.memory_api_key.clone(),
        memory_user_id: args.memory_user_id.clone(),
        memory_limit: args.memory_limit,
        otel_endpoint: args.otel_endpoint.clone(),
        agent: args.agent.clone(),
        list_sessions: false,
    };

    // Apply headless overrides: inject the stdin prompt and force streaming
    // (the headless contract streams text deltas to stdout). With tools
    // enabled the streaming path transparently falls back to buffered mode;
    // either way stdout carries agent output only.
    let merged = if let Some(prompt) = headless_prompt {
        let mut m = merged;
        m.prompt = Some(prompt);
        m.stream = true;
        m
    } else {
        merged
    };

    // ── Session persistence setup ──────────────────────────────────────────
    // Resolve the persistence adapter. `--database-url` selects a Postgres
    // backend; otherwise JSON files under the sessions directory are used.
    // `--list-sessions` is handled here, before provider/env setup, so it
    // works without an API key.
    let adapter: Arc<dyn fluers_runtime::PersistenceAdapter> =
        if let Some(url) = merged.database_url.as_ref() {
            Arc::new(
                fluers_postgres::PostgresAdapter::connect(url)
                    .await
                    .map_err(|e| {
                        let msg = redact_postgres_url(&e.to_string());
                        // A bad/unreachable database URL is a config error,
                        // not a turn failure — map to exit 2.
                        RunError::usage(format!("postgres connect failed: {msg}"))
                    })?,
            )
        } else {
            let sessions_dir = merged.sessions_dir.clone().unwrap_or_else(|| {
                let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
                PathBuf::from(home).join(".fluers").join("sessions")
            });
            Arc::new(fluers_runtime::JsonFileAdapter::new(sessions_dir))
        };

    if args.list_sessions {
        // (The headless case was already rejected before adapter setup above.)
        let ids = adapter
            .list_sessions()
            .await
            .map_err(|e| anyhow::anyhow!("list sessions failed: {e}"))?;
        if ids.is_empty() {
            println!("(no saved sessions)");
        } else {
            for id in &ids {
                println!("{id}");
            }
        }
        return Ok(());
    }

    let provider = build_provider(&merged).map_err(|e| RunError::usage(e.to_string()))?;
    let env: Arc<dyn fluers_runtime::SessionEnv> =
        Arc::new(LocalSessionEnv::new(&workdir, Limits::default()).await?);

    // Tools are built after the event bus + cancel token exist (config-UX
    // mode needs both to construct a TaskTool). Placeholder here; resolved
    // just before the run.
    let mut tools: Vec<Arc<dyn Tool>> = Vec::new();

    // Resolve the session id: explicit --session, else generate a new one.
    // A non-UUID `--session` (e.g. symphony's `sym-<issue>`) is hashed to a
    // deterministic UUID so the same alias resumes the same on-disk session.
    let session_id = match &merged.session {
        Some(s) => resolve_session_id(s)
            .map_err(|e| RunError::usage(format!("invalid --session id {:?}: {e}", s)))?,
        None => uuid::Uuid::new_v4(),
    };

    // Try to load an existing session. If found, the loaded runner becomes
    // the TurnSink — preserving its persisted model, max_turns, system_message,
    // and metadata. On resume, persisted config values win.
    let loaded = fluers_runtime::SessionRunner::load(adapter.clone(), session_id).await?;
    let resuming = loaded.is_some();

    // Build the optional semantic-memory adapter. Memory is enabled only when
    // both URL and user id are configured. The adapter is built once and shared
    // between the injection search (new sessions) and the per-turn sink.
    let memory_adapter: Option<Arc<dyn fluers_memory::MemoryAdapter>> =
        build_memory_adapter(&merged)?;

    let (model_id, max_turns, system_message, mut messages) = match loaded {
        Some(ref r) => {
            let mut msgs = r.messages();
            if let Some(prompt) = &merged.prompt {
                msgs.push(AgentMessage {
                    role: Role::User,
                    content: vec![ContentBlock::Text {
                        text: prompt.clone(),
                    }],
                });
            }
            (
                r.model_id().to_string(),
                r.max_turns(),
                r.system_message(),
                msgs,
            )
        }
        None => {
            let mut system = String::from(
                "You are a Fluers agent. Use the provided tools when they help. \
                 Paths are relative to the working directory. Be concise.",
            );
            // Memory injection — NEW sessions only. For resumed sessions, the
            // persisted system message is used unchanged (exact replay wins).
            if let Some(adapter) = &memory_adapter {
                let prompt = merged
                    .prompt
                    .clone()
                    .unwrap_or_else(|| "No prompt given.".to_string());
                match adapter
                    .search(&fluers_memory::MemorySearchRequest {
                        user_id: merged
                            .memory_user_id
                            .clone()
                            .unwrap_or_else(|| "default".into()),
                        query: prompt,
                        top_k: merged.memory_limit,
                    })
                    .await
                {
                    Ok(memories) => {
                        let block = fluers_memory::format_memories(&memories);
                        if !block.is_empty() {
                            system.push_str("\n\n");
                            system.push_str(&block);
                            eprintln!(
                                "→ injected {} memory(ies) into system prompt",
                                memories.len()
                            );
                        }
                    }
                    // Fail-open: injection failure is logged and skipped.
                    Err(e) => eprintln!("→ memory search failed (ignored): {e}"),
                }
            }
            let prompt = merged
                .prompt
                .clone()
                .unwrap_or_else(|| "No prompt given. Greet the user briefly.".to_string());
            let msgs = vec![
                AgentMessage {
                    role: Role::System,
                    content: vec![ContentBlock::Text {
                        text: system.clone(),
                    }],
                },
                AgentMessage {
                    role: Role::User,
                    content: vec![ContentBlock::Text { text: prompt }],
                },
            ];
            (
                merged
                    .model
                    .as_deref()
                    .unwrap_or("minimax/minimax-m3")
                    .to_string(),
                merged.max_turns.unwrap_or(12),
                Some(system),
                msgs,
            )
        }
    };

    // Build the session runner (TurnSink) that persists after each turn.
    // Reuse the loaded runner if we have one; otherwise create a new one.
    let runner = match loaded {
        Some(r) => r,
        None => fluers_runtime::SessionRunner::new(
            adapter,
            session_id,
            model_id.clone(),
            max_turns,
            system_message,
        ),
    };

    // Build the effective TurnSink: always fan out through persistence (the
    // runner), and — when memory is configured — append a fail-open memory
    // sink. The persistence sink runs first so a memory outage cannot affect
    // persistence ordering.
    let mut sink = fluers_core::FanoutTurnSink::new().push(Box::new(runner));
    if let Some(memory_adapter) = memory_adapter.as_ref() {
        let memory_sink = fluers_memory::MemoryTurnSink::new(
            memory_adapter.clone(),
            merged
                .memory_user_id
                .clone()
                .unwrap_or_else(|| "default".into()),
        );
        sink = sink.push(Box::new(memory_sink));
        eprintln!("→ semantic memory enabled (per-turn extraction)");
    }
    // Construct an EventBus for observability. When an OTLP endpoint is
    // configured, spawn the OTLP exporter; otherwise use tracing.
    // The provider + handle are held until the end of the run so pending
    // spans flush before the function returns.
    let event_bus = Arc::new(fluers_runtime::EventBus::new_default());
    let otel_provider: Option<fluers_otel::SdkTracerProvider> =
        if let Some(endpoint) = &merged.otel_endpoint {
            match fluers_otel::otlp_subscriber(event_bus.as_ref(), endpoint) {
                Ok((_handle, provider)) => {
                    eprintln!("→ OTLP tracing enabled: {endpoint}");
                    Some(provider)
                }
                Err(e) => {
                    eprintln!("→ OTLP setup failed (falling back to tracing): {e}");
                    let _tracing = fluers_otel::tracing_subscriber(event_bus.as_ref());
                    None
                }
            }
        } else {
            let _tracing = fluers_otel::tracing_subscriber(event_bus.as_ref());
            None
        };
    /// Force-flush the OTLP provider (if any) so pending spans export before
    /// the function returns and the provider drops. Called on both exit paths.
    macro_rules! flush_otel {
        () => {
            if let Some(provider) = &otel_provider {
                if let Err(e) = fluers_otel::flush_provider(provider) {
                    eprintln!("→ OTLP flush warning: {e}");
                }
            }
        };
    }
    let event_sink: &dyn fluers_core::EventSink = event_bus.as_ref();

    // Build the effective RunHooks: session id, persistence/memory turn sink,
    // and the event sink for observability.
    let hooks = fluers_core::RunHooks {
        session_id: Some(session_id),
        turn_sink: Some(&sink as &dyn fluers_core::TurnSink),
        event_sink: Some(event_sink),
        policy: None,
    };

    let model = Model::new(&model_id);
    let config = RunConfig {
        max_turns,
        turn_timeout_ms: merged.turn_timeout_ms.or(Some(120_000)),
        tool_concurrency: merged.tool_concurrency.unwrap_or(1),
        ..Default::default()
    };
    let cancel = CancellationToken::new();

    // Build the tool list now that the event bus + cancel exist.
    // - --no-tools: all tools disabled (builtins + MCP + task).
    // - config declares agents: resolve via agent_config (builtins + MCP + task).
    // - legacy: built-in tools only.
    if !merged.no_tools {
        if cfg.has_agents() {
            let agent_name = merged.agent.as_deref().unwrap_or("default");
            let builtin = fluers_runtime::mvp_tools(env.clone());
            let event_sink_for_task: Option<Arc<dyn fluers_core::EventSink>> =
                Some(Arc::clone(&event_bus) as Arc<dyn fluers_core::EventSink>);
            let resolved = crate::agent_config::resolve_agent(
                &cfg,
                agent_name,
                builtin,
                Arc::clone(&provider),
                model.clone(),
                config.clone(),
                event_sink_for_task,
                cancel.clone(),
                env.clone(),
            )
            .await
            .map_err(|e| anyhow::anyhow!("agent config: {e}"))?;
            tools = resolved.tools;
        } else {
            tools = fluers_runtime::mvp_tools(env.clone());
        }
    }

    if resuming {
        let prior = if merged.prompt.is_some() {
            messages.len().saturating_sub(1)
        } else {
            messages.len()
        };
        eprintln!("→ resumed session {session_id} ({prior} prior messages)");
    }
    eprintln!(
        "→ session: {session_id}   model: {model_id}   provider: {}   tools: {}",
        merged.provider.as_deref().unwrap_or("openrouter"),
        tools.len()
    );
    eprintln!(
        "→ workdir: {}   tool_concurrency: {}",
        workdir.display(),
        config.tool_concurrency
    );

    // Streaming path: token-by-token output (text-only). Also persists via
    // the TurnSink after each turn.
    if merged.stream && tools.is_empty() {
        let mut on_event = |ev: &StreamEvent| {
            if let StreamEvent::TextDelta(t) = ev {
                print!("{t}");
                use std::io::Write;
                let _ = std::io::stdout().flush();
            }
        };
        let outcome = run_agent_streaming(
            provider.as_ref(),
            &tools,
            &mut messages,
            &model,
            &config,
            &cancel,
            &mut on_event,
            &hooks,
        )
        .await
        .map_err(map_run_error)?;
        println!();
        // Flush stdout: under a piped stdout (symphony's Stdio::piped()) it is
        // block-buffered, and the final newline must reach the pipe before exit.
        use std::io::Write;
        let _ = std::io::stdout().flush();
        eprintln!("→ done in {} turn(s)", outcome.turns);
        eprintln!("→ session persisted: {session_id}  (resume with --session {session_id})");
        flush_otel!();
        return Ok(());
    }

    if merged.stream && !tools.is_empty() {
        eprintln!("→ note: streaming + tools together falls back to buffered mode");
    }

    let outcome = run_agent(
        provider.as_ref(),
        &tools,
        &mut messages,
        &model,
        &config,
        &cancel,
        &hooks,
    )
    .await
    .map_err(map_run_error)?;

    eprintln!("→ done in {} turn(s)", outcome.turns);
    eprintln!("→ session persisted: {session_id}  (resume with --session {session_id})");
    println!("{}", outcome.final_text);
    // Flush stdout (block-buffered under a pipe; the final answer must drain).
    use std::io::Write;
    let _ = std::io::stdout().flush();
    flush_otel!();
    Ok(())
}

/// `fluers dev` — boot the local HTTP server.
///
/// When `--config` points at a config that declares `[agents.*]`, the server
/// serves that agent (MCP tools + subagent delegation via a per-request tool
/// factory). Otherwise it serves the legacy static-tools default agent.
pub(crate) async fn dev(args: DevArgs) -> anyhow::Result<()> {
    // Load config: explicit --config, else ./fluers.toml if present.
    let config_path = args
        .config
        .clone()
        .unwrap_or_else(|| PathBuf::from("fluers.toml"));
    let cfg = crate::config::Config::load(&config_path)?;

    // Resolve effective provider/model (CLI overrides config).
    let provider_name = args
        .provider
        .clone()
        .or(cfg.provider.clone())
        .unwrap_or_else(|| "openrouter".into());
    let model_id = args
        .model
        .clone()
        .or(cfg.model.clone())
        .unwrap_or_else(|| "minimax/minimax-m3".into());
    let provider = build_provider(&RunArgs {
        provider: Some(provider_name),
        model: Some(model_id.clone()),
        base_url: cfg.base_url.clone(),
        prompt: None,
        headless: false,
        workdir: None,
        max_turns: None,
        turn_timeout_ms: None,
        tool_concurrency: None,
        no_tools: args.no_tools,
        stream: false,
        api_key_env: cfg.api_key_env.clone(),
        config: None,
        session: None,
        sessions_dir: None,
        database_url: None,
        memory_url: None,
        memory_api_key: None,
        memory_user_id: None,
        memory_limit: 5,
        otel_endpoint: args.otel_endpoint.clone(),
        agent: None,
        list_sessions: false,
    })?;
    // NOTE: full OTel tracing init in the dev server path (a server-wide
    // EventBus wired into every agent run) is a follow-up; the flag/env value
    // is threaded here so it is no longer silently dropped, and so a future
    // dev-side init consumes it without a second change here.
    let model = Model::new(&model_id);

    let workdir = args
        .workdir
        .clone()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
    let env: Arc<dyn fluers_runtime::SessionEnv> =
        Arc::new(LocalSessionEnv::new(&workdir, Limits::default()).await?);

    // Build the agent handle(s). Two paths:
    //  - config declares agents: resolve EVERY agent's spec, install a
    //    per-request ToolFactory for each (MCP tools + request-local `task`).
    //    Each agent is registered under its config name.
    //  - legacy: one static-tools agent under "default".
    let is_config_mode = cfg.has_agents();
    let mut registered_names: Vec<String> = Vec::new();

    let sessions: Arc<dyn fluers_runtime::PersistenceAdapter> =
        if let Some(url) = args.database_url.as_ref() {
            Arc::new(
                fluers_postgres::PostgresAdapter::connect(url)
                    .await
                    .map_err(|e| {
                        let msg = redact_postgres_url(&e.to_string());
                        anyhow::anyhow!("postgres connect failed: {msg}")
                    })?,
            )
        } else {
            let sessions_dir = args.sessions_dir.clone().unwrap_or_else(|| {
                let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
                PathBuf::from(home).join(".fluers").join("sessions")
            });
            Arc::new(fluers_runtime::JsonFileAdapter::new(sessions_dir))
        };
    let server_options = fluers_server::ServerOptions {
        auth_token: args.auth_token.clone(),
        ..fluers_server::ServerOptions::default()
    };
    let state = Arc::new(fluers_server::ServerState::new_with_options(
        sessions,
        server_options,
    ));

    // Honor config-level budgets (max_turns / turn_timeout_ms / tool_concurrency)
    // so the served agents match `fluers run` semantics.
    let run_config = RunConfig {
        max_turns: cfg.max_turns.unwrap_or(12),
        turn_timeout_ms: cfg.turn_timeout_ms.or(Some(120_000)),
        tool_concurrency: cfg.tool_concurrency.unwrap_or(1),
        ..Default::default()
    };

    if is_config_mode {
        // Multi-agent: resolve and register every declared agent.
        for name in cfg.agents.keys() {
            let builtin = if args.no_tools {
                Vec::new()
            } else {
                fluers_runtime::mvp_tools(env.clone())
            };
            let spec = Arc::new(
                crate::agent_config::resolve_agent_spec(&cfg, name, builtin, env.clone())
                    .await
                    .map_err(|e| anyhow::anyhow!("agent config for `{name}`: {e}"))?,
            );
            let system_prompt = spec
                .instructions
                .clone()
                .unwrap_or_else(|| "You are a Fluers agent.".into());
            let description = spec
                .description
                .clone()
                .unwrap_or_else(|| format!("{name} agent"));
            // The factory captures the spec by Arc; each request builds a fresh
            // tool list (static tools + a request-local TaskTool).
            let spec_for_factory = Arc::clone(&spec);
            let factory: fluers_core::ToolFactory =
                Arc::new(move |ctx| spec_for_factory.tools_for_run(ctx));
            let handle = fluers_server::AgentHandle {
                provider: Arc::clone(&provider),
                model: model.clone(),
                tools: Vec::new(),
                tool_factory: Some(factory),
                config: run_config.clone(),
                system_prompt,
                description,
            };
            state.register(name.clone(), handle);
            registered_names.push(name.clone());
        }
    } else {
        // Legacy: static builtins, no factory, single "default" agent.
        let tools = if args.no_tools {
            Vec::new()
        } else {
            fluers_runtime::mvp_tools(env.clone())
        };
        let handle = fluers_server::AgentHandle {
            provider,
            model,
            tools,
            tool_factory: None,
            config: run_config,
            system_prompt: "You are a Fluers agent. Use the provided tools when they help. \
             Paths are relative to the working directory. Be concise."
                .into(),
            description: "default Fluers agent".into(),
        };
        state.register("default", handle);
        registered_names.push("default".into());
    }

    let host = args.host.clone();
    let addr_str = format!("{host}:{}", args.port);
    let addr: std::net::SocketAddr = addr_str
        .parse()
        .map_err(|e| anyhow::anyhow!("invalid --host/--port `{addr_str}`: {e}"))?;
    eprintln!("→ fluers dev server");
    if is_config_mode {
        eprintln!("  mode: config (`[agents.*]` resolved at startup; restart to reload)");
    } else {
        eprintln!("  mode: legacy (built-in tools, no config agents)");
    }
    eprintln!("  note: single-user local dev — one shared workdir across requests");
    if !addr.ip().is_loopback() {
        if args.auth_token.is_some() {
            eprintln!("  auth: bearer-token enabled (non-loopback bind)");
        } else {
            eprintln!("  warning: non-loopback bind without --auth-token will be refused");
        }
    }
    eprintln!("  endpoints:");
    eprintln!("    GET    /health");
    eprintln!("    GET    /agents");
    for name in &registered_names {
        eprintln!("    POST   /agents/{name}/invoke");
        eprintln!("    POST   /agents/{name}/stream");
    }
    eprintln!("    GET    /runs/{{run_id}}");
    fluers_server::serve_with_options(addr, state).await
}

/// `fluers build` — build a release binary, optionally a Docker image.
pub(crate) fn build(args: BuildArgs) -> anyhow::Result<()> {
    eprintln!("→ building release binary…");
    let status = std::process::Command::new("cargo")
        .args(["build", "--release", "--bin", "fluers"])
        .status()
        .map_err(|e| anyhow::anyhow!("failed to run cargo: {e}"))?;
    if !status.success() {
        return Err(anyhow::anyhow!("cargo build failed with status {status}"));
    }
    eprintln!("✓ release binary built");

    if args.docker {
        let tag = args.tag.as_deref().unwrap_or("fluers:latest");
        ensure_docker()?;
        eprintln!("→ building Docker image `{tag}`…");
        let status = std::process::Command::new("docker")
            .args(["build", "-t", tag, "."])
            .status()
            .map_err(|e| anyhow::anyhow!("failed to run docker: {e}"))?;
        if !status.success() {
            return Err(anyhow::anyhow!("docker build failed with status {status}"));
        }
        eprintln!("✓ Docker image `{tag}` built");
    }
    Ok(())
}

/// `fluers deploy` — run the built image. Only `--target docker` (MVP).
pub(crate) async fn deploy(args: DeployArgs) -> anyhow::Result<()> {
    if args.target != "docker" {
        return Err(anyhow::anyhow!(
            "unsupported deploy target `{}` (only `docker` is supported in MVP)",
            args.target
        ));
    }
    ensure_docker()?;
    eprintln!("→ deploying via Docker…");
    // The container binds 0.0.0.0:3000 so it's reachable via the published port.
    // A non-loopback bind REQUIRES an auth token — pass it through to the
    // containerized server (`serve_with_options` enforces this).
    let auth_token = args.auth_token.clone().ok_or_else(|| {
        anyhow::anyhow!(
            "deploy requires --auth-token / FLUERS_SERVER_TOKEN (the container \
             binds 0.0.0.0 and the server refuses that without auth)"
        )
    })?;
    let mut cmd = std::process::Command::new("docker");
    cmd.args([
        "run",
        "--rm",
        "-i",
        "-p",
        &format!("{}:3000", args.port),
        "-e",
        &format!("FLUERS_SERVER_TOKEN={auth_token}"),
    ]);
    // Pass through common provider key env vars if the caller set them, so the
    // containerized agent can reach the model provider.
    for var in [
        "OPENAI_API_KEY",
        "OPENROUTER_API_KEY",
        "ANTHROPIC_API_KEY",
        "FLUERS_API_KEY",
        "FLUERS_PROVIDER",
        "FLUERS_MODEL",
    ] {
        if let Ok(val) = std::env::var(var) {
            if !val.is_empty() {
                cmd.args(["-e", &format!("{var}={val}")]);
            }
        }
    }
    cmd.arg("fluers:latest");
    // Inside the container: serve on all interfaces with the token.
    cmd.args(["dev", "--host", "0.0.0.0"]);
    // Pass through any trailing args to fluers inside the container.
    cmd.args(&args.passthrough);
    let status = cmd
        .status()
        .map_err(|e| anyhow::anyhow!("failed to run docker: {e}"))?;
    if !status.success() {
        return Err(anyhow::anyhow!("docker run failed with status {status}"));
    }
    Ok(())
}

/// Check that Docker is available; error clearly if not.
fn ensure_docker() -> anyhow::Result<()> {
    let result = std::process::Command::new("docker")
        .arg("--version")
        .output();
    match result {
        Ok(out) if out.status.success() => Ok(()),
        _ => Err(anyhow::anyhow!(
            "Docker is not available on PATH. Install Docker or run without --docker."
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::{redact_postgres_url, redact_url_password};

    #[test]
    fn redact_url_password_replaces_password() {
        let url = "postgres://alice:hunter2@localhost:5432/fluers";
        assert_eq!(
            redact_url_password(url),
            "postgres://alice:***@localhost:5432/fluers"
        );
    }

    #[test]
    fn redact_url_password_keeps_url_without_password() {
        assert_eq!(
            redact_url_password("postgres://localhost:5432/fluers"),
            "postgres://localhost:5432/fluers"
        );
        assert_eq!(
            redact_url_password("postgres://alice@localhost:5432/fluers"),
            "postgres://alice@localhost:5432/fluers"
        );
    }

    #[test]
    fn redact_postgres_url_redacts_embedded_url() {
        let msg = "error connecting: postgres://bob:secret@db.example.com:5432/prod";
        let redacted = redact_postgres_url(msg);
        assert!(
            redacted.contains("bob:***@db.example.com"),
            "got: {redacted}"
        );
        assert!(!redacted.contains("secret"), "password leaked: {redacted}");
    }

    #[test]
    fn redact_postgres_url_handles_postgresql_scheme() {
        let msg = "bad url: postgresql://u:p@h:5432/d?sslmode=disable done";
        let redacted = redact_postgres_url(msg);
        assert!(redacted.contains("u:***@h:5432"), "got: {redacted}");
        assert!(
            redacted.ends_with(" done"),
            "trailing text lost: {redacted}"
        );
    }

    #[test]
    fn redact_postgres_url_leaves_non_postgres_text_intact() {
        let msg = "some other error: no url here";
        assert_eq!(redact_postgres_url(msg), msg);
    }
}
