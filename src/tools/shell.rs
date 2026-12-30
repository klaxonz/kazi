//! `run_command` — the impactful tool. Policy, in order:
//!
//! 1. **Allowlist** — commands whose *exact prefix* matches a configured
//!    `tools.allow_commands` entry AND that contain no shell separators
//!    (`; & | < > backtick`, newline, `$(`; `%` on Windows, where cmd expands
//!    it before parsing) run without prompting.
//! 2. **Prompt** — otherwise the user confirms via the [`Approver`]; in
//!    headless mode the CLI denies unless `--yolo` was passed.
//! 3. Denials are reported as tool errors, so the model adapts instead of
//!    retrying the same call.
//!
//! Safety notes (documented in README too): this runs a real shell. The
//! separator check is heuristic — allowlist entries should be commands you
//! trust end-to-end. Every execution is visible in the terminal.

use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::process::Command;

use super::{arg_str, optional_str, Tool, ToolCtx, ToolError, ToolOutcome};
use crate::llm::CommandRecord;

mod approval;
pub use approval::{approval_text, command_risks, CommandApproval};

pub struct RunCommand;

/// Only interactive tasks subscribe. The foreground process owns the sender;
/// the TUI samples a bounded tail on its existing refresh tick. Output is
/// never enqueued per line or sent through the public agent event stream.
#[derive(Default)]
pub(crate) struct PipeTails {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}
pub(crate) type CommandTail = tokio::sync::watch::Receiver<PipeTails>;
type TailObserver = std::sync::Arc<dyn Fn(String, CommandTail) + Send + Sync>;
tokio::task_local! {
    pub(crate) static OBSERVE_COMMANDS: TailObserver;
    pub(crate) static COMMAND_ID: String;
}

fn begin_tail() -> Option<tokio::sync::watch::Sender<PipeTails>> {
    let observer = OBSERVE_COMMANDS.try_with(Clone::clone).ok()?;
    let id = COMMAND_ID.try_with(Clone::clone).ok()?;
    let (tx, rx) = tokio::sync::watch::channel(PipeTails::default());
    observer(id, rx);
    Some(tx)
}

async fn capture_pipe(
    pipe: impl tokio::io::AsyncRead + Unpin,
    tail: &tokio::sync::watch::Sender<PipeTails>,
    stderr: bool,
) -> std::io::Result<Vec<u8>> {
    let mut output = Vec::new();
    capture_into(pipe, tail, stderr, &mut output).await?;
    Ok(output)
}

/// Keep the caller's buffer intact if a stopped process cannot close a pipe.
pub(crate) async fn capture_into(
    mut pipe: impl tokio::io::AsyncRead + Unpin,
    tail: &tokio::sync::watch::Sender<PipeTails>,
    stderr: bool,
    output: &mut Vec<u8>,
) -> std::io::Result<()> {
    use tokio::io::AsyncReadExt;
    const LIMIT: usize = 4096;
    loop {
        let start = output.len();
        if pipe.read_buf(output).await? == 0 {
            return Ok(());
        }
        // Bound each stream independently. An active stdout must not evict stderr.
        let chunk = &output[start.max(output.len().saturating_sub(LIMIT))..];
        tail.send_modify(|pipes| {
            let bytes = if stderr {
                &mut pipes.stderr
            } else {
                &mut pipes.stdout
            };
            let discard = (bytes.len() + chunk.len()).saturating_sub(LIMIT);
            bytes.drain(..discard);
            bytes.extend_from_slice(chunk);
        });
    }
}

/// Text handed back to the model when the user denies a command. It lives in
/// the engine's pre-flight now — the model gets it as an error tool-result.
pub const COMMAND_DENIED: &str =
    "the user declined to run this command. Do not retry it; acknowledge and propose a different approach.";

/// Preserve the user constraint without adding a retry instruction.
pub fn command_denied(reason: Option<&str>) -> String {
    match reason.filter(|r| !r.trim().is_empty()) {
        Some(reason) => format!("the user declined to run this command. User constraint: {reason}"),
        None => COMMAND_DENIED.to_string(),
    }
}

/// True when an allowlist entry covers this command *and* the command cannot
/// smuggle a second statement through shell metacharacters.
pub fn is_auto_approved(cmd: &str, allow: &[String]) -> bool {
    let t = cmd.trim();
    if t.is_empty() {
        return false;
    }
    let smuggleable = t
        .chars()
        .any(|c| matches!(c, ';' | '&' | '|' | '`' | '\n' | '<' | '>'))
        // command substitution runs a nested command without any separator
        // (`git log $(cat secret)` under sh); cmd expands `%VAR%` the same way,
        // which is why `%` is only a hazard on Windows
        || t.contains("$(")
        || (cfg!(windows) && t.contains('%'));
    if smuggleable {
        return false;
    }
    allow.iter().any(|a| {
        let a = a.trim();
        a == t || t.starts_with(&format!("{a} "))
    })
}

#[async_trait]
impl Tool for RunCommand {
    fn name(&self) -> &'static str {
        "run_command"
    }
    fn description(&self) -> &str {
        "Execute a shell command (Windows `cmd /C`, Unix `sh -c`). Non-allowlisted commands require user approval; a declined command means: do not retry it, propose another way. Set background=true for a long-running process (dev server, watch task): it returns a job id immediately and job_output / job_kill manage it. Do not use for plain file operations your tools cover."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": {"type": "string", "description": "Full command line, e.g. `cargo test --lib`"},
                "purpose": {"type":"string", "description":"What this command should accomplish, including expected effects"},
                "cwd": {"type": "string", "description": "Optional working directory (default: launch directory)"},
                "background": {"type": "boolean", "description": "Run detached and return a job id (default false). Use job_output to poll it."}
            },
            "required": ["command"]
        })
    }

    /// Gate for the engine's serial pre-flight: allowlisted (and
    /// metacharacter-free) commands run without asking, everything else
    /// produces a one-screen summary the user confirms. `yolo` skips the
    /// gate entirely; read-only and plan modes refuse commands before this
    /// point.
    fn approval_summary(&self, args: &Value, ctx: &ToolCtx) -> Option<String> {
        if matches!(
            ctx.permission.get(),
            crate::tools::PermissionMode::Yolo
                | crate::tools::PermissionMode::ReadOnly
                | crate::tools::PermissionMode::Plan
        ) {
            return None;
        }
        let Some(cmd) = args.get("command").and_then(Value::as_str) else {
            return None; // malformed call; run() will reject with a precise error
        };
        let cmd = cmd.trim();
        if is_auto_approved(cmd, &ctx.allow_commands) {
            return None;
        }
        let cwd = args
            .get("cwd")
            .and_then(Value::as_str)
            .map(|d| ctx.cwd.join(d))
            .unwrap_or_else(|| ctx.cwd.clone());
        let background = args
            .get("background")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        Some(format!(
            "$ {cmd}\n  cwd: {}{}",
            cwd.display(),
            if background {
                "\n  (background: it keeps running after this round)"
            } else {
                ""
            }
        ))
    }

    async fn run(&self, args: &Value, ctx: &ToolCtx) -> Result<String, ToolError> {
        Self::execute(args, ctx, &mut CommandRecord::default()).await
    }

    async fn run_with_attachments(
        &self,
        args: &Value,
        ctx: &ToolCtx,
    ) -> Result<ToolOutcome, ToolError> {
        let mut record = CommandRecord {
            command: optional_str(args, "command")
                .unwrap_or_default()
                .trim()
                .into(),
            cwd: optional_str(args, "cwd")
                .map_or_else(|| ctx.cwd.clone(), |dir| ctx.cwd.join(dir))
                .display()
                .to_string(),
            background: args["background"].as_bool().unwrap_or(false),
            ..Default::default()
        };
        let mut outcome = match Self::execute(args, ctx, &mut record).await {
            Ok(text) => ToolOutcome::ok(text),
            Err(error) => ToolOutcome::err(error.0),
        };
        if record.code.is_none() && record.notice.is_empty() {
            record.notice = outcome.text.clone();
        }
        outcome.command_record = Some(Box::new(record));
        Ok(outcome)
    }
}

impl RunCommand {
    async fn execute(
        args: &Value,
        ctx: &ToolCtx,
        record: &mut CommandRecord,
    ) -> Result<String, ToolError> {
        match ctx.permission.get() {
            crate::tools::PermissionMode::ReadOnly => {
                return Err(ToolError::new(
                    "run_command is blocked in read-only permission mode (Ctrl+P or /permission to change)",
                ));
            }
            crate::tools::PermissionMode::Plan => {
                return Err(ToolError::new(
                    "run_command is refused in plan mode: propose, don't edit — gather context \
                     with the read tools and present the plan; commands run once the user \
                     switches to edit mode",
                ));
            }
            _ => {}
        }
        let cmd = arg_str(args, "command")?.trim().to_string();
        if cmd.is_empty() {
            return Err(ToolError::new("argument `command` must not be empty"));
        }
        let dir = match optional_str(args, "cwd") {
            Some(d) => {
                let p = ctx.cwd.join(d);
                if !p.is_dir() {
                    return Err(ToolError::new(format!("cwd {p:?} is not a directory")));
                }
                // a sandboxed session must not run commands *outside* its root
                super::file::ensure_sandbox(ctx.sandbox_root.as_deref(), &p)?;
                p
            }
            None => ctx.cwd.clone(),
        };
        // NOTE: approval already happened (engine pre-flight / allowlist).
        if args
            .get("background")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            let Some(table) = &ctx.jobs else {
                return Err(ToolError::new(
                    "background jobs are not available in this configuration",
                ));
            };
            let job = table
                .spawn(&cmd, &dir, ctx.timeout)
                .map_err(|e| ToolError::new(format!("cannot start `{cmd}`: {e}")))?;
            return Ok(format!(
                "started background job #{}: {cmd}\n  cwd: {}\n  Use job_output with id {} to read its tail, job_kill to stop it (the TUI lists it under /jobs).",
                job.id,
                dir.display(),
                job.id
            ));
        }
        let mut c = build_command(&cmd, &dir);
        c.stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .stdin(std::process::Stdio::null());

        let started = std::time::Instant::now();
        let child = c
            .spawn()
            .map_err(|e| ToolError::new(format!("cannot start `{cmd}`: {e}")))?;
        let output = {
            let wait = wait_with_tail(child, begin_tail());
            tokio::pin!(wait);
            tokio::select! {
                out = &mut wait => match out {
                    Ok(o) => o,
                    Err(e) => return Err(ToolError::new(format!("command failed: {e}"))),
                },
                _ = tokio::time::sleep(ctx.timeout) => {
                    record.elapsed_ms = started.elapsed().as_millis() as u64;
                    return Err(ToolError::new(format!(
                        "command timed out after {}s (tools.command_timeout_secs); split it into smaller steps",
                        ctx.timeout.as_secs()
                    )));
                }
            }
        };
        let duration_ms = started.elapsed().as_millis();

        record.elapsed_ms = duration_ms as u64;
        record.code = output.status.code();
        if record.code.is_none() {
            record.notice = output.status.to_string();
        }
        // Capture before adding any model-only markers or truncation. A
        // script is free to emit strings identical to those markers.
        record.stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        record.stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        let half = ctx.output_limit.max(2) / 2;
        let stdout = truncate_lossy(&output.stdout, half);
        let stderr = truncate_lossy(&output.stderr, half);
        let code = output.status.code().unwrap_or(-1);
        let body = format!(
            "--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}\n--- end ({duration_ms} ms) ---"
        );
        // Non-zero exits are tool *results* with full output, but flagged as
        // errors so the model treats the state change as real and adapts.
        if code == 0 {
            Ok(format!("exit code: 0\n{body}"))
        } else {
            Err(ToolError::new(format!("exit code: {code}\n{body}")))
        }
    }
}

/// Drop the tree guard before dropping the wait future. On Windows the shell
/// must still exist for taskkill to find its descendants.
pub(crate) async fn wait_for_output(
    child: tokio::process::Child,
) -> std::io::Result<std::process::Output> {
    wait_with_tail(child, None).await
}

/// Also used by the user shell. Arm this before handing a child to a task
/// so shutdown before the task's first poll still stops its descendants.
pub(crate) struct ProcessTree(Option<u32>);

impl ProcessTree {
    pub(crate) fn new(child: &tokio::process::Child) -> Self {
        Self(child.id())
    }

    pub(crate) fn disarm(&mut self) {
        self.0 = None;
    }

    pub(crate) fn stop(&mut self) {
        super::jobs::kill_process_tree(self.0.take());
    }
}

impl Drop for ProcessTree {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn wait_with_tail(
    mut child: tokio::process::Child,
    tail: Option<tokio::sync::watch::Sender<PipeTails>>,
) -> std::io::Result<std::process::Output> {
    let tree = ProcessTree::new(&child);
    let wait = std::pin::pin!(async move {
        let Some(tail) = tail else {
            return child.wait_with_output().await;
        };
        let stdout = child
            .stdout
            .take()
            .expect("foreground command pipes stdout");
        let stderr = child
            .stderr
            .take()
            .expect("foreground command pipes stderr");
        let (status, stdout, stderr) = tokio::try_join!(
            child.wait(),
            capture_pipe(stdout, &tail, false),
            capture_pipe(stderr, &tail, true),
        )?;
        Ok(std::process::Output {
            status,
            stdout,
            stderr,
        })
    });
    let mut tree = tree;
    let result = wait.await;
    if result.is_ok() {
        tree.disarm();
    }
    result
}

pub(crate) fn build_command(cmd: &str, dir: &std::path::Path) -> Command {
    #[cfg(windows)]
    let mut c = {
        // The approved text is one complete shell program. Windows argv
        // escaping inserts backslashes before quotes, which cmd.exe would
        // pass on literally. /S removes exactly our outer quote pair, even
        // when the command itself starts with a quoted executable path.
        let mut c = Command::new("cmd");
        c.args(["/S", "/C"]).raw_arg(format!("\"{cmd}\""));
        c
    };
    #[cfg(not(windows))]
    let mut c = {
        let mut c = Command::new("sh");
        c.arg("-c").arg(cmd);
        c
    };
    no_console_window(&mut c);
    #[cfg(unix)]
    c.process_group(0);
    c.current_dir(dir).kill_on_drop(true);
    c
}

/// CREATE_NO_WINDOW avoids console flashes for spawned processes.
/// (Platform-gated: the attribute exists only on Windows.)
#[cfg(windows)]
pub(crate) fn no_console_window(c: &mut Command) {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let _ = c.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
pub(crate) fn no_console_window(_c: &mut Command) {}

fn truncate_lossy(bytes: &[u8], cap: usize) -> String {
    let s = String::from_utf8_lossy(bytes);
    if s.chars().count() <= cap {
        return s.into_owned();
    }
    format!(
        "{}...[truncated, {} chars total]",
        s.chars().take(cap).collect::<String>(),
        s.chars().count()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_matches_prefix_requirements() {
        let allow = vec!["cargo test".to_string(), "git status".to_string()];
        assert!(is_auto_approved("cargo test --lib", &allow));
        assert!(is_auto_approved("git status", &allow));
        assert!(!is_auto_approved("cargo build", &allow));
        // separators must never be auto-approved
        assert!(!is_auto_approved("cargo test; rm -rf", &allow));
        assert!(!is_auto_approved("cargo test && cargo build", &allow));
        assert!(!is_auto_approved("type a | findstr b", &allow));
        assert!(!is_auto_approved("", &allow));
        // command substitution / cmd variable expansion must never auto-approve
        assert!(!is_auto_approved("cargo test $(cat secret)", &allow));
        assert!(!is_auto_approved("cargo test `rm -rf x`", &allow));
        if cfg!(windows) {
            assert!(!is_auto_approved("cargo test %PWN%", &allow));
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_preserves_argument_quotes_and_quoted_executable_paths() {
        use crate::tools::jobs::{JobStatus, JobTable};
        let ctx = super::super::tests::test_ctx();
        // cmd's own FOR tokenizer reports one row per quoted argument.
        let script = r#"for %i in ("sync files" "two  spaces") do @echo [%~i]"#;
        let expected = ["[sync files]", "[two  spaces]"];
        let result = RunCommand
            .run_with_attachments(&json!({"command":script}), &ctx)
            .await
            .unwrap();
        let record = result.command_record.unwrap();
        assert_eq!(record.code, Some(0), "{record:?}");
        assert_eq!(record.stdout.lines().collect::<Vec<_>>(), expected);
        assert_eq!(record.command, script);

        let jobs = JobTable::new();
        let quoted = format!(r#""%ComSpec%" /S /C "{script}""#);
        let job = jobs.spawn(&quoted, &ctx.cwd, ctx.timeout).unwrap();
        tokio::time::timeout(ctx.timeout, async {
            // Process exit and stdout drain run in separate tasks.
            while job.status().is_running()
                || (job.status() == JobStatus::Exited(0)
                    && job.snapshot(20).0.stdout.lines().count() < expected.len())
            {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(job.status(), JobStatus::Exited(0));
        let (record, _) = job.snapshot(20);
        assert_eq!(record.stdout.lines().collect::<Vec<_>>(), expected);
        assert_eq!(record.command, quoted);
    }

    #[tokio::test]
    async fn runs_portable_echo() {
        let ctx = super::super::tests::test_ctx();
        let out = RunCommand
            .run(&json!({"command": "echo kazi-ok"}), &ctx)
            .await
            .expect("echo must work on both platforms");
        assert!(out.contains("exit code: 0"));
        assert!(out.contains("kazi-ok"));
    }

    #[tokio::test]
    async fn command_notices_are_never_counted_as_process_output() {
        let mut ctx = super::super::tests::test_ctx();
        ctx.jobs = Some(super::super::jobs::JobTable::new());
        let launch = RunCommand
            .run_with_attachments(
                &json!({"command":"echo background","background":true}),
                &ctx,
            )
            .await
            .unwrap();
        let record = launch.command_record.unwrap();
        assert!(record.background && !launch.is_error);
        assert_eq!(record.code, None);
        assert!(record.output().is_empty());
        assert!(record.notice.contains("started background job #1"));
        assert_eq!(record.notice, launch.text);
        let failure = RunCommand
            .run_with_attachments(
                &json!({"command":"echo never","cwd":"nonexistent-kazi-folder/__does_not_exist__"}),
                &ctx,
            )
            .await
            .unwrap();
        let record = failure.command_record.unwrap();
        assert!(failure.is_error);
        assert_eq!(record.notice, failure.text);
        assert_eq!(record.code, None);
        assert!(record.output().is_empty());
    }

    #[test]
    fn copied_output_does_not_merge_lines_or_interpret_command_markers() {
        for (stdout, stderr, expected) in [
            ("", "", ""),
            ("left", "right", "left\nright"),
            ("left\r\n", "right", "left\r\nright"),
            ("left", "\nright", "left\nright"),
            ("", "only stderr\n", "only stderr\n"),
            (
                "Shell · test\n--- end (5 ms) ---",
                "Auto-approved",
                "Shell · test\n--- end (5 ms) ---\nAuto-approved",
            ),
        ] {
            let record = CommandRecord {
                stdout: stdout.into(),
                stderr: stderr.into(),
                source: "once".into(),
                notice: "notice".into(),
                ..Default::default()
            };
            assert_eq!(record.output(), expected);
        }
    }

    #[tokio::test]
    async fn command_preview_is_bounded_and_updated_before_pipe_close() {
        use tokio::io::AsyncWriteExt;
        let (mut writer, reader) = tokio::io::duplex(8192);
        let (tx, mut rx) = tokio::sync::watch::channel(PipeTails::default());
        let pump = tokio::spawn(async move { capture_pipe(reader, &tx, false).await.unwrap() });
        let mut data = vec![b'x'; 6000];
        data.extend_from_slice(b"\nlast line\n");
        writer.write_all(&data).await.unwrap();
        let tail = rx
            .wait_for(|b| b.stdout.ends_with(b"last line\n"))
            .await
            .unwrap();
        assert_eq!(tail.stdout.len(), 4096);
        assert!(tail.stderr.is_empty());
        drop(tail);
        assert!(!pump.is_finished());
        drop(writer);
        assert_eq!(pump.await.unwrap(), data);
    }

    #[tokio::test]
    async fn command_observer_keeps_the_tool_result_intact() {
        let ctx = super::super::tests::test_ctx();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let observer: TailObserver =
            std::sync::Arc::new(move |id, tail| tx.send((id, tail)).unwrap());
        let args = json!({"command": "echo kazi-live"});
        let run = COMMAND_ID.scope("cmd".into(), RunCommand.run(&args, &ctx));
        let output = OBSERVE_COMMANDS.scope(observer, run).await.unwrap();
        let (id, tail) = rx.recv().await.unwrap();
        assert_eq!(id, "cmd");
        assert!(String::from_utf8_lossy(&tail.borrow().stdout).contains("kazi-live"));
        assert!(output.starts_with("exit code: 0\n--- stdout ---\nkazi-live"));
        assert!(output.contains("--- stderr ---"));
    }

    #[tokio::test]
    async fn sandbox_blocks_a_cwd_outside_the_root() {
        let root = std::env::temp_dir().join(format!("kazi-sbx-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let mut ctx = super::super::tests::test_ctx();
        ctx.sandbox_root = Some(root.clone());
        // the test cwd lives in the repo; `..` is outside the temp sandbox
        let err = RunCommand
            .run(&json!({"command": "echo hi", "cwd": ".."}), &ctx)
            .await
            .unwrap_err();
        assert!(err.0.contains("sandbox"), "got: {}", err.0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn read_only_blocks_commands() {
        let ctx = super::super::tests::test_ctx();
        ctx.permission.set(crate::tools::PermissionMode::ReadOnly);
        let err = RunCommand
            .run(&json!({"command": "echo hi"}), &ctx)
            .await
            .unwrap_err();
        assert!(err.0.contains("read-only"), "got: {}", err.0);
    }

    /// A timed-out command must take its child down too, or the timeout leaves
    /// a server/watcher holding a port after the round already returned.
    #[tokio::test]
    async fn timeout_stops_the_process_tree() {
        let mut ctx = super::super::tests::test_ctx();
        ctx.timeout = std::time::Duration::from_millis(300);
        let cmd = if cfg!(windows) {
            "powershell -NoProfile -NonInteractive -Command Start-Sleep -Seconds 30"
        } else {
            "sleep 30"
        };
        let started = std::time::Instant::now();
        let err = RunCommand
            .run(&json!({"command": cmd}), &ctx)
            .await
            .unwrap_err();
        assert!(err.0.contains("timed out"), "{}", err.0);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "the timeout must bite promptly, took {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn nonzero_exit_is_error_outcome() {
        // `cmd /C "exit 3"` on Windows, `sh -c "exit 3"` elsewhere → the
        // portable trick is a command enabled in both shells: `cmd` cleanup.
        let ctx = super::super::tests::test_ctx();
        let cmd = if cfg!(windows) {
            "cmd /C exit 3"
        } else {
            "exit 3"
        };
        let err = RunCommand
            .run(&json!({"command": cmd}), &ctx)
            .await
            .unwrap_err();
        assert!(err.0.contains("exit code: 3"));
    }
}
