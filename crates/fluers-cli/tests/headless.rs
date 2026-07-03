//! Headless runner contract integration test.
//!
//! Drives `fluers run --headless` exactly as x0x-symphony's `ShellRunner`
//! drives any preset: spawn with argv-only (no shell), `env_clear` + a minimal
//! allowlist, write the prompt to stdin then close it, and capture stdout /
//! stderr separately. Asserts the contract documented in
//! `docs/HEADLESS_CONTRACT.md`:
//!
//! - exit `0` on success; stdout carries agent output only (no tracing,
//!   no banners — those are stderr);
//! - exit `2` on config/usage errors (empty prompt; `--prompt`+`--headless`);
//! - exit `124` on a turn-budget timeout;
//! - a second invocation with the same `--session` resumes context (the model
//!   sees turn-1 history).
//!
//! Uses the in-process `mock` provider so the suite is CI-safe — no API keys,
//! no network.

// Tests may panic for clarity and speed (project policy).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg(test)]

use std::process::Stdio;

use tempfile::TempDir;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

/// Locate the built `fluers` binary. `CARGO_BIN_EXE_fluers` is set by cargo
/// for integration tests and points at the compiled bin.
fn fluers_bin() -> &'static str {
    env!("CARGO_BIN_EXE_fluers")
}

/// A symphony-shaped argv prefix: flags only, nothing rendered from external
/// fields. `--provider mock --no-tools` keeps the run deterministic and
/// key-free; `--sessions-dir` points inside the workspace temp dir.
fn headless_argv(session: &str, sessions_dir: &str) -> Vec<String> {
    vec![
        "run".into(),
        "--headless".into(),
        "--provider".into(),
        "mock".into(),
        "--no-tools".into(),
        "--session".into(),
        session.into(),
        "--sessions-dir".into(),
        sessions_dir.into(),
    ]
}

/// Like [`headless_argv`] but WITHOUT `--no-tools` — exercises the
/// tool-enabled buffered path (streaming transparently falls back to buffered
/// mode when tools are present), so the stdout-purity contract is asserted on
/// that path too, not just the streaming path.
fn headless_argv_with_tools(session: &str, sessions_dir: &str) -> Vec<String> {
    let mut argv = headless_argv(session, sessions_dir);
    argv.retain(|a| a != "--no-tools");
    argv
}

/// Spawn `fluers` the way symphony does: `env_clear` + a minimal allowlist,
/// all three stdio piped, one process group. Returns the joined child handle
/// so each case can write stdin and await the result.
fn spawn_symphony_style(
    argv: &[String],
    cwd: &std::path::Path,
    extra_env: &[(&str, &str)],
) -> tokio::process::Child {
    let mut cmd = Command::new(fluers_bin());
    cmd.args(argv).current_dir(cwd);
    // Mirror symphony's `env_clear()` + explicit allowlist. The mock provider
    // needs no secrets; PATH is required so `fluers` (and any tooling it
    // shells out to) can execute. We also forward the mock-delay + RUST_LOG
    // knobs when a test sets them.
    cmd.env_clear();
    // A minimal PATH: inherit the parent's so the binary and sh are found.
    // (Under env_clear the child gets *only* what we set here.)
    if let Ok(path) = std::env::var("PATH") {
        cmd.env("PATH", path);
    }
    // Required on macOS so the tokio runtime can create threads / the process
    // can query locale. Harmless on Linux.
    if let Ok(lang) = std::env::var("LANG") {
        cmd.env("LANG", lang);
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Match symphony's ShellRunner: keep children in the caller's process
    // group so a whole-group SIGKILL reaps everything. Unix-only.
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }
    cmd.spawn()
        .unwrap_or_else(|e| panic!("failed to spawn fluers: {e}"))
}

/// Write the prompt to the child's stdin, then close it — exactly symphony's
/// `write_prompt` + `shutdown` sequence. Errors are tolerated: some cases
/// under test cause the child to exit *before* the write completes (e.g. an
/// oversized prompt the child rejects mid-read, or a usage error), closing the
/// pipe while bytes remain. In those cases the child's exit code, not the
/// write outcome, is the subject of the assertion.
async fn write_prompt_and_close(child: &mut tokio::process::Child, prompt: &str) {
    let mut stdin = child.stdin.take().expect("stdin must be piped");
    // Ignore errors: a broken pipe (child exited) is an acceptable outcome
    // here, not a test failure.
    let _ = stdin.write_all(prompt.as_bytes()).await;
    let _ = stdin.shutdown().await;
}

/// Outcome of one child run.
struct RunOutcome {
    status: i32,
    stdout: String,
    stderr: String,
}

/// Wait for the child, draining both pipes (avoids deadlock when the child
/// writes more than the OS pipe buffer).
async fn collect(child: tokio::process::Child) -> RunOutcome {
    let output = child
        .wait_with_output()
        .await
        .expect("wait for fluers child");
    RunOutcome {
        status: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

#[tokio::test]
async fn headless_success_stdout_is_pure_agent_output() {
    // Run in an EMPTY temp dir so a stray ./fluers.toml can't be picked up.
    let cwd = TempDir::new().expect("temp cwd");
    let sessions = TempDir::new().expect("sessions dir");
    let argv = headless_argv("sym-1", sessions.path().to_str().unwrap());

    let mut child = spawn_symphony_style(&argv, cwd.path(), &[]);
    write_prompt_and_close(&mut child, "hello world").await;
    let out = collect(child).await;

    assert_eq!(
        out.status, 0,
        "exit 0 on success; stderr was:\n{}",
        out.stderr
    );
    // stdout is the mock reply only.
    assert!(
        out.stdout.contains("[fluers-mock] user_messages=1"),
        "stdout must contain mock reply; got:\n{}",
        out.stdout
    );
    // stdout must NOT carry any tracing or banner output.
    assert!(
        !out.stdout.contains("→"),
        "stdout must not contain banners (→); got:\n{}",
        out.stdout
    );
    assert!(
        !out.stdout.contains("fluers.event"),
        "stdout must not contain tracing; got:\n{}",
        out.stdout
    );
    assert!(
        !out.stdout.contains("level="),
        "stdout must not contain tracing log lines; got:\n{}",
        out.stdout
    );
}

#[tokio::test]
async fn headless_tool_enabled_stdout_stays_pure() {
    // The contract's stdout-purity guarantee must hold on the TOOL-ENABLED path
    // too (symphony's realistic preset runs with tools). With tools present,
    // streaming transparently falls back to buffered mode, which prints
    // `outcome.final_text` after the (tool-free) turn. The mock emits no tool
    // calls, so this needs nothing external — it just exercises the buffered
    // stdout path and asserts the same invariants as the streaming test.
    let cwd = TempDir::new().expect("temp cwd");
    let sessions = TempDir::new().expect("sessions dir");
    let argv = headless_argv_with_tools("sym-tools-1", sessions.path().to_str().unwrap());

    let mut child = spawn_symphony_style(&argv, cwd.path(), &[]);
    write_prompt_and_close(&mut child, "hello with tools").await;
    let out = collect(child).await;

    assert_eq!(
        out.status, 0,
        "exit 0 on success (tool-enabled); stderr was:\n{}",
        out.stderr
    );
    assert!(
        out.stdout.contains("[fluers-mock] user_messages=1"),
        "stdout must contain the mock reply; got:\n{}",
        out.stdout
    );
    assert!(
        !out.stdout.contains("→"),
        "stdout must not contain banners; got:\n{}",
        out.stdout
    );
    assert!(
        !out.stdout.contains("level="),
        "stdout must not contain tracing; got:\n{}",
        out.stdout
    );
}

#[tokio::test]
async fn headless_empty_stdin_exits_two() {
    let cwd = TempDir::new().expect("temp cwd");
    let sessions = TempDir::new().expect("sessions dir");
    let argv = headless_argv("sym-empty", sessions.path().to_str().unwrap());

    let mut child = spawn_symphony_style(&argv, cwd.path(), &[]);
    // Close stdin immediately with no bytes.
    write_prompt_and_close(&mut child, "").await;
    let out = collect(child).await;

    assert_eq!(
        out.status, 2,
        "empty prompt => exit 2; stderr was:\n{}",
        out.stderr
    );
    // A whitespace-only prompt is also empty for this purpose.
    assert!(
        out.stdout.is_empty(),
        "stdout must be empty on usage error; got:\n{}",
        out.stdout
    );
}

#[tokio::test]
async fn headless_prompt_flag_rejected_with_exit_two() {
    let cwd = TempDir::new().expect("temp cwd");
    let sessions = TempDir::new().expect("sessions dir");
    // argv with an explicit --prompt (forbidden in headless).
    let mut argv = headless_argv("sym-flag", sessions.path().to_str().unwrap());
    argv.push("--prompt".into());
    argv.push("should-be-rejected".into());

    let mut child = spawn_symphony_style(&argv, cwd.path(), &[]);
    write_prompt_and_close(&mut child, "ignored").await;
    let out = collect(child).await;

    assert_eq!(
        out.status, 2,
        "--prompt + --headless => exit 2; stderr was:\n{}",
        out.stderr
    );
}

#[tokio::test]
async fn headless_timeout_exits_one_hundred_twenty_four() {
    let cwd = TempDir::new().expect("temp cwd");
    let sessions = TempDir::new().expect("sessions dir");
    // mock delay 1000ms vs turn-timeout 100ms => deadline elapses => exit 124.
    let mut argv = headless_argv("sym-to", sessions.path().to_str().unwrap());
    argv.push("--turn-timeout-ms".into());
    argv.push("100".into());

    let mut child = spawn_symphony_style(&argv, cwd.path(), &[("FLUERS_MOCK_DELAY_MS", "1000")]);
    write_prompt_and_close(&mut child, "slow").await;
    let out = collect(child).await;

    assert_eq!(
        out.status, 124,
        "turn-budget timeout => exit 124; stderr was:\n{}",
        out.stderr
    );
    // On timeout the partial reply is dropped (the contract's stdout is the
    // final assistant message; a timed-out turn has none). stdout may be empty
    // or partial — we only assert the exit code here.
    let _ = out.stdout;
}

#[tokio::test]
async fn headless_resumes_context_across_invocations() {
    // The keystone acceptance criterion: a second invocation with the same
    // --session must feed turn-1 history to the model. The mock echoes the
    // user-message count, so it must grow from 1 to 2.
    let cwd = TempDir::new().expect("temp cwd");
    let sessions = TempDir::new().expect("sessions dir");
    let session = "sym-resume-issue-42";

    // Turn 1.
    let argv = headless_argv(session, sessions.path().to_str().unwrap());
    let mut child = spawn_symphony_style(&argv, cwd.path(), &[]);
    write_prompt_and_close(&mut child, "turn one").await;
    let out1 = collect(child).await;
    assert_eq!(out1.status, 0, "turn 1 exit 0; stderr:\n{}", out1.stderr);
    assert!(
        out1.stdout.contains("user_messages=1"),
        "turn 1 must see 1 user message; got:\n{}",
        out1.stdout
    );

    // Turn 2, SAME session alias — resumes the JSON session on disk.
    let argv = headless_argv(session, sessions.path().to_str().unwrap());
    let mut child = spawn_symphony_style(&argv, cwd.path(), &[]);
    write_prompt_and_close(&mut child, "turn two").await;
    let out2 = collect(child).await;
    assert_eq!(out2.status, 0, "turn 2 exit 0; stderr:\n{}", out2.stderr);
    assert!(
        out2.stdout.contains("user_messages=2"),
        "turn 2 must see 2 user messages (history resumed); got:\n{}",
        out2.stdout
    );
    assert!(
        out2.stdout.contains("last=\"turn two\""),
        "turn 2 last user message must be the new prompt; got:\n{}",
        out2.stdout
    );
}

#[tokio::test]
async fn headless_runs_under_env_clear() {
    // Belt-and-suspenders: confirm the runner works even when a provider key
    // is NOT in the (cleared) environment — the mock needs none. This is the
    // env symphony provides; a real provider would need its key in
    // `allow_secret_env`.
    let cwd = TempDir::new().expect("temp cwd");
    let sessions = TempDir::new().expect("sessions dir");
    let argv = headless_argv("sym-envclear", sessions.path().to_str().unwrap());

    let mut child = spawn_symphony_style(&argv, cwd.path(), &[]);
    write_prompt_and_close(&mut child, "env-cleared run").await;
    let out = collect(child).await;
    assert_eq!(
        out.status, 0,
        "env_clear run exit 0; stderr:\n{}",
        out.stderr
    );
}

#[tokio::test]
async fn headless_bounded_stdin_rejects_overflow() {
    // The contract bounds the prompt to HEADLESS_MAX_PROMPT_BYTES so a runaway
    // orchestrator can't OOM fluers. Feeding MORE than the cap is a usage error
    // (exit 2): the contract expects a prompt terminated by EOF, not an
    // arbitrarily large stream. The overflow probe reads one byte past the cap
    // and rejects if present.
    let cwd = TempDir::new().expect("temp cwd");
    let sessions = TempDir::new().expect("sessions dir");
    let argv = headless_argv("sym-big", sessions.path().to_str().unwrap());

    let mut child = spawn_symphony_style(&argv, cwd.path(), &[]);
    // Write well over the 1 MiB cap.
    let huge = "a".repeat(2 * 1024 * 1024);
    write_prompt_and_close(&mut child, &huge).await;
    let out = collect(child).await;
    assert_eq!(
        out.status, 2,
        "oversized prompt => exit 2; stderr:\n{}",
        out.stderr
    );
}

#[tokio::test]
async fn headless_list_sessions_rejected_with_exit_two() {
    // `--list-sessions` prints ids to stdout, which would corrupt the
    // agent-output stream in headless mode. Reject it with exit 2.
    let cwd = TempDir::new().expect("temp cwd");
    let sessions = TempDir::new().expect("sessions dir");
    let mut argv = headless_argv("sym-list", sessions.path().to_str().unwrap());
    argv.push("--list-sessions".into());

    let mut child = spawn_symphony_style(&argv, cwd.path(), &[]);
    write_prompt_and_close(&mut child, "ignored").await;
    let out = collect(child).await;
    assert_eq!(
        out.status, 2,
        "--list-sessions + --headless => exit 2; stderr:\n{}",
        out.stderr
    );
    assert!(
        out.stdout.is_empty(),
        "no stdout on rejection; got:\n{}",
        out.stdout
    );
}

#[tokio::test]
async fn headless_rejects_unsafe_session_alias() {
    // A session alias with control/ANSI chars must be rejected with exit 2
    // (the alias charset is [A-Za-z0-9._~-]; defence in depth against
    // log/terminal corruption).
    let cwd = TempDir::new().expect("temp cwd");
    let sessions = TempDir::new().expect("sessions dir");
    let argv = headless_argv("sym-\x1bbad", sessions.path().to_str().unwrap());

    let mut child = spawn_symphony_style(&argv, cwd.path(), &[]);
    write_prompt_and_close(&mut child, "hi").await;
    let out = collect(child).await;
    assert_eq!(
        out.status, 2,
        "unsafe alias => exit 2; stderr:\n{}",
        out.stderr
    );
    // The raw control char must NOT appear in stderr: resolve_session_id
    // debug-formats the alias so ANSI escapes can't corrupt the terminal/log.
    assert!(
        !out.stderr.contains('\x1b'),
        "stderr must not contain a raw ESC char; got:\n{:?}",
        out.stderr
    );
}
