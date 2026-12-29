//! Background jobs: long-running commands that outlive one tool round.
//!
//! A dev server, a watch task, a slow build — running them through the
//! foreground `run_command` blocks the agent loop for the whole duration (and
//! usually hits the timeout). Here they get a job id, a capped output tail and
//! an exit status, and the model can poll them with `job_output` between
//! rounds. Provider and session changes stop live jobs and keep their output
//! available in the table until its final owner exits.

use crate::llm::CommandRecord;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The two streams share a single output byte budget.
const OUTPUT_CAP: usize = 256 * 1024;
/// How often the waiter checks `try_wait` so `kill` can act.
const POLL: Duration = Duration::from_millis(120);
/// Live background jobs one session may hold at once. Admission is atomic and
/// counts LIVE children, not round starts: a per-round semaphore alone admits
/// a fresh batch every round, and a timed-out job whose child is still alive
/// must keep counting until it actually dies (or is killed).
pub const MAX_LIVE_JOBS: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobStatus {
    Running,
    Exited(i32),
    /// `job_kill` (or the table shutting down) terminated it.
    Killed,
    Failed(String),
}

impl JobStatus {
    pub fn label(&self) -> String {
        match self {
            Self::Running => "running".to_string(),
            Self::Exited(0) => "exited 0".to_string(),
            Self::Exited(code) => format!("exited {code} (failed)"),
            Self::Killed => "killed".to_string(),
            Self::Failed(e) => format!("failed: {e}"),
        }
    }

    pub fn is_running(&self) -> bool {
        matches!(self, Self::Running)
    }
}

#[derive(Debug, Clone, Copy)]
enum Pipe {
    Stdout,
    Stderr,
}

#[derive(Default)]
struct Capture {
    // Tag bytes in arrival order. This keeps both the cap and tail length
    // global even when independent reads split lines (or UTF-8 characters).
    bytes: VecDeque<(Pipe, u8)>,
    total: usize,
}

impl Capture {
    fn push(&mut self, pipe: Pipe, data: &[u8]) {
        self.total = self.total.saturating_add(data.len());
        let data = &data[data.len().saturating_sub(OUTPUT_CAP)..];
        let excess = (self.bytes.len() + data.len()).saturating_sub(OUTPUT_CAP);
        self.bytes.drain(..excess);
        self.bytes.extend(data.iter().map(|&b| (pipe, b)));
    }

    fn streams(&self, lines: usize) -> (String, String, bool) {
        let mut remaining = lines.max(1);
        let mut buffers = [Vec::new(), Vec::new()];
        let mut done = [false; 2];
        for &(pipe, b) in self.bytes.iter().rev() {
            let index = pipe as usize;
            if done[index] {
                continue;
            }
            let bytes = &mut buffers[index];
            // The very last byte starts a line even without a trailing LF.
            if bytes.is_empty() || b == b'\n' {
                if remaining == 0 {
                    done[index] = true;
                    if done == [true, true] {
                        break;
                    }
                    continue;
                }
                remaining -= 1;
            }
            bytes.push(b);
        }
        let [stdout, stderr] = buffers.map(|mut data| {
            data.reverse();
            String::from_utf8_lossy(&data).into_owned()
        });
        (
            stdout,
            stderr,
            self.total > self.bytes.len() || done.contains(&true),
        )
    }
}

/// One running or finished command.
pub struct Job {
    pub id: u64,
    pub command: String,
    pub cwd: std::path::PathBuf,
    started: Instant,
    finished: OnceLock<Duration>,
    status: Mutex<JobStatus>,
    output: Mutex<Capture>,
    child: Mutex<Option<tokio::process::Child>>,
    /// The table's live counter, shared so the child's death releases its
    /// admission slot exactly once.
    live: Arc<AtomicUsize>,
    /// Whether this job still holds its admission slot.
    admitted: AtomicBool,
}

impl Job {
    pub fn elapsed(&self) -> Duration {
        self.finished
            .get()
            .copied()
            .unwrap_or_else(|| self.started.elapsed())
    }

    pub fn status(&self) -> JobStatus {
        self.status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The last `lines` lines of combined output, plus whether it was truncated.
    pub fn tail(&self, lines: usize) -> (String, bool) {
        let (record, truncated) = self.snapshot(lines);
        (
            record.output().lines().collect::<Vec<_>>().join("\n"),
            truncated,
        )
    }

    pub(crate) fn snapshot(&self, lines: usize) -> (CommandRecord, bool) {
        let status = self.status();
        let (stdout, stderr, truncated) = self
            .output
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .streams(lines);
        let code = match status {
            JobStatus::Exited(code) => Some(code),
            _ => None,
        };
        let mut notice = format!("Job #{} · {}", self.id, status.label());
        if truncated {
            notice.push_str(" · earlier output omitted");
        }
        if self.is_live() {
            notice.push_str(&format!(" · /jobs kill {} to stop", self.id));
        }
        (
            CommandRecord {
                stdout,
                stderr,
                code,
                elapsed_ms: self.elapsed().as_millis() as u64,
                command: self.command.clone(),
                cwd: self.cwd.display().to_string(),
                background: true,
                notice,
                ..Default::default()
            },
            truncated,
        )
    }

    pub(crate) fn output_revision(&self) -> usize {
        self.output.lock().unwrap_or_else(|e| e.into_inner()).total
    }

    /// Total bytes still buffered (capped).
    pub fn output_len(&self) -> usize {
        self.output
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .bytes
            .len()
    }

    /// Whether the child process is still alive. A job whose timeout fired is
    /// no longer `running`, but until the process actually dies it still holds
    /// an admission slot — and it still needs `job_kill`.
    pub fn is_live(&self) -> bool {
        self.admitted.load(Ordering::SeqCst)
    }

    /// Release the admission slot once the child is really gone (exit, error,
    /// or kill). Idempotent: an exit racing a kill releases one slot, not two.
    fn release_slot(&self) {
        self.finished.get_or_init(|| self.started.elapsed());
        if self.admitted.swap(false, Ordering::SeqCst) {
            self.live.fetch_sub(1, Ordering::SeqCst);
        }
    }

    fn push(&self, pipe: Pipe, bytes: &[u8]) {
        self.output
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(pipe, bytes);
    }
}

/// All jobs of one session. Cheap to clone via `Arc`; the last drop kills the
/// still-running children.
#[derive(Default)]
pub struct JobTable {
    next: AtomicU64,
    jobs: Mutex<VecDeque<Arc<Job>>>,
    /// Live children across ALL rounds (including ones whose status is
    /// `Failed` because they outlived their timeout but are still running).
    live: Arc<AtomicUsize>,
}

impl JobTable {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn list(&self) -> Vec<Arc<Job>> {
        self.jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    pub fn get(&self, id: u64) -> Option<Arc<Job>> {
        self.jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|j| j.id == id)
            .cloned()
    }

    pub fn running(&self) -> usize {
        self.list()
            .iter()
            .filter(|j| j.status().is_running())
            .count()
    }

    /// Admission slots in use: every job whose child is still alive, whether
    /// it is `Running` or was marked failed by its timeout.
    pub fn live(&self) -> usize {
        self.live.load(Ordering::SeqCst)
    }

    /// How many live jobs one session may hold ([`MAX_LIVE_JOBS`]).
    pub fn capacity(&self) -> usize {
        MAX_LIVE_JOBS
    }

    /// Spawn `command` in `cwd` and return its job. The child's stdout and
    /// stderr are drained into a capped buffer by background tasks, so a chatty
    /// server cannot grow memory without bound.
    pub fn spawn(
        &self,
        command: &str,
        cwd: &std::path::Path,
        timeout: Duration,
    ) -> std::io::Result<Arc<Job>> {
        // Reserve first (fetch_add is atomic), then verify: concurrent rounds
        // cannot each "see room" and overshoot the cap.
        if self.live.fetch_add(1, Ordering::SeqCst) + 1 > MAX_LIVE_JOBS {
            self.live.fetch_sub(1, Ordering::SeqCst);
            return Err(std::io::Error::other(format!(
                "too many live background jobs ({MAX_LIVE_JOBS} max); stop one with job_kill before starting another"
            )));
        }
        let mut cmd = super::shell::build_command(command, cwd);
        cmd.stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .stdin(std::process::Stdio::null());
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(error) => {
                self.live.fetch_sub(1, Ordering::SeqCst);
                return Err(error);
            }
        };
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let job = Arc::new(Job {
            id,
            command: command.to_string(),
            cwd: cwd.to_path_buf(),
            started: Instant::now(),
            finished: OnceLock::new(),
            status: Mutex::new(JobStatus::Running),
            output: Mutex::new(Capture::default()),
            child: Mutex::new(None),
            live: self.live.clone(),
            admitted: AtomicBool::new(true),
        });

        // drain both pipes into the same buffer (order is arrival order)
        if let Some(stdout) = child.stdout.take() {
            let job2 = job.clone();
            tokio::spawn(async move {
                drain(stdout, job2, Pipe::Stdout).await;
            });
        }
        if let Some(stderr) = child.stderr.take() {
            let job2 = job.clone();
            tokio::spawn(async move {
                drain(stderr, job2, Pipe::Stderr).await;
            });
        }

        *job.child.lock().unwrap_or_else(|e| e.into_inner()) = Some(child);
        self.jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(job.clone());

        // waiter: poll try_wait so `kill` can take the same lock
        let job2 = job.clone();
        tokio::spawn(async move {
            loop {
                {
                    let mut guard = job2.child.lock().unwrap_or_else(|e| e.into_inner());
                    let Some(child) = guard.as_mut() else { break };
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            let mut st = job2.status.lock().unwrap_or_else(|e| e.into_inner());
                            // `Killed` set by `kill` wins over the exit code
                            if st.is_running() {
                                *st = JobStatus::Exited(status.code().unwrap_or(-1));
                            }
                            *guard = None;
                            break;
                        }
                        Ok(None) => {}
                        Err(e) => {
                            let mut st = job2.status.lock().unwrap_or_else(|e| e.into_inner());
                            if st.is_running() {
                                *st = JobStatus::Failed(e.to_string());
                            }
                            *guard = None;
                            break;
                        }
                    }
                }
                if job2.elapsed() > timeout {
                    let mut st = job2.status.lock().unwrap_or_else(|e| e.into_inner());
                    if st.is_running() {
                        *st = JobStatus::Failed(format!(
                            "still running after {}s (tools.command_timeout_secs); job_kill to stop it",
                            timeout.as_secs()
                        ));
                    }
                }
                tokio::time::sleep(POLL).await;
            }
            // the child is really gone: its admission slot is free again
            job2.release_slot();
        });
        Ok(job)
    }

    /// Stop every job that is still running — task cancellation, and the TUI's
    /// `/provider` and `/session` switches, call this so a switch never leaves
    /// orphaned servers behind. Finished jobs stay listed (with their tail) so
    /// `/jobs` and `job_output` can still explain what happened.
    ///
    /// Returns how many jobs were killed.
    pub fn stop_all(&self) -> usize {
        let mut killed = 0;
        for job in self.list() {
            if self.kill(job.id) {
                killed += 1;
            }
        }
        killed
    }

    /// Terminate a running job (and, on Windows, its whole process tree).
    ///
    /// Returns false when it was already finished. `cmd /C some-server` starts
    /// a CHILD process: killing the shell alone would leave the server holding
    /// the port, which is exactly the failure this tool exists to prevent, so
    /// Windows gets a `taskkill /T` on the shell's pid.
    pub fn kill(&self, id: u64) -> bool {
        let Some(job) = self.get(id) else {
            return false;
        };
        let mut guard = job.child.lock().unwrap_or_else(|e| e.into_inner());
        let Some(child) = guard.as_mut() else {
            return false;
        };
        let killed = kill_process_tree(child.id()) || child.start_kill().is_ok();
        if killed {
            *job.status.lock().unwrap_or_else(|e| e.into_inner()) = JobStatus::Killed;
            *guard = None;
            job.release_slot();
        }
        killed
    }
}

/// Stop descendants before dropping the direct child handle. Foreground
/// commands, checks and jobs all start in their own Unix process group.
pub(crate) fn kill_process_tree(pid: Option<u32>) -> bool {
    let Some(pid) = pid else {
        return false;
    };
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut c = std::process::Command::new("taskkill");
        c.args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .stdin(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        c.status().is_ok_and(|status| status.success())
    }
    #[cfg(unix)]
    {
        std::process::Command::new("kill")
            .args(["-KILL", "--", &format!("-{pid}")])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }
    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}

impl Drop for JobTable {
    fn drop(&mut self) {
        self.stop_all();
    }
}

async fn drain<R>(mut reader: R, job: Arc<Job>, pipe: Pipe)
where
    R: tokio::io::AsyncRead + Unpin,
{
    use tokio::io::AsyncReadExt;
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => job.push(pipe, &buf[..n]),
        }
    }
}

/// `job_output`: status plus the tail of a background job.
pub struct JobOutput;

#[async_trait::async_trait]
impl super::Tool for JobOutput {
    fn name(&self) -> &str {
        "job_output"
    }

    fn description(&self) -> &str {
        "Read a background job's status and the tail of its output. Use it after run_command with background=true (or to check whether a started server/build is still alive). The buffer keeps the last 256 KiB."
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "id": {"type": "integer", "description": "Job id returned by run_command"},
                "lines": {"type": "integer", "description": "How many trailing lines to show (default 80, max 400)"}
            },
            "required": ["id"]
        })
    }

    async fn run(
        &self,
        args: &serde_json::Value,
        ctx: &super::ToolCtx,
    ) -> Result<String, super::ToolError> {
        self.run_with_attachments(args, ctx)
            .await
            .map(|out| out.text)
    }

    async fn run_with_attachments(
        &self,
        args: &serde_json::Value,
        ctx: &super::ToolCtx,
    ) -> Result<super::ToolOutcome, super::ToolError> {
        let Some(table) = &ctx.jobs else {
            return Err(super::ToolError::new(
                "background jobs are not available in this configuration",
            ));
        };
        let id = args
            .get("id")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| super::ToolError::new("missing or non-integer argument `id`"))?;
        let Some(job) = table.get(id) else {
            let running = table
                .list()
                .iter()
                .filter(|j| j.status().is_running())
                .map(|j| format!("#{}", j.id))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(super::ToolError::new(format!(
                "no job #{id}; running: {}",
                if running.is_empty() { "none" } else { &running }
            )));
        };
        let lines = args
            .get("lines")
            .and_then(serde_json::Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(80)
            .clamp(1, 400);
        let (record, truncated) = job.snapshot(lines);
        let mut text = format!(
            "#{} {}\ncommand: {}\ncwd: {}\noutput ({} bytes{}):",
            job.id,
            job.status().label(),
            job.command,
            job.cwd.display(),
            job.output_len(),
            if truncated {
                format!(", last {lines} lines at most")
            } else {
                String::new()
            }
        );
        if job.is_live() {
            text.push_str("\n(still running — poll again, or job_kill to stop it)");
        }
        if record.stdout.is_empty() && record.stderr.is_empty() {
            text.push_str("\n(no output yet)");
        }
        for (label, pipe) in [("stdout", &record.stdout), ("stderr", &record.stderr)] {
            if !pipe.is_empty() {
                text.push_str(&format!("\n{label}:\n{pipe}"));
            }
        }
        let mut outcome = super::ToolOutcome::ok(text);
        outcome.command_record = Some(Box::new(record));
        Ok(outcome)
    }
}

/// `job_kill`: stop a running background job.
pub struct JobKill;

#[async_trait::async_trait]
impl super::Tool for JobKill {
    fn name(&self) -> &str {
        "job_kill"
    }

    fn description(&self) -> &str {
        "Terminate a running background job started by run_command with background=true. Use it before starting a second server on the same port."
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {"id": {"type": "integer", "description": "Job id"}},
            "required": ["id"]
        })
    }

    async fn run(
        &self,
        args: &serde_json::Value,
        ctx: &super::ToolCtx,
    ) -> Result<String, super::ToolError> {
        let Some(table) = &ctx.jobs else {
            return Err(super::ToolError::new(
                "background jobs are not available in this configuration",
            ));
        };
        let id = args
            .get("id")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| super::ToolError::new("missing or non-integer argument `id`"))?;
        match table.get(id) {
            None => Err(super::ToolError::new(format!("no job #{id}"))),
            Some(job) if !job.status().is_running() => {
                Ok(format!("#{id} already finished ({})", job.status().label()))
            }
            Some(_) => {
                if table.kill(id) {
                    Ok(format!("#{id} killed"))
                } else {
                    Err(super::ToolError::new(format!(
                        "#{id} could not be killed (already exited?)"
                    )))
                }
            }
        }
    }
}

/// One-line description for `/jobs` and tool text.
pub fn describe(job: &Job) -> String {
    let mut line = job.command.lines().next().unwrap_or("").to_string();
    if line.chars().count() > 70 {
        line = line.chars().take(67).collect::<String>() + "...";
    }
    format!(
        "#{:>2}  {:<12}  {:>6.1}s  {line}",
        job.id,
        job.status().label(),
        job.elapsed().as_secs_f64()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> Arc<JobTable> {
        JobTable::new()
    }

    #[test]
    fn pipe_tails_share_the_limit_and_preserve_split_lines_and_utf8() {
        let mut captured = Capture::default();
        let utf8 = "完成".as_bytes();
        captured.push(Pipe::Stdout, b"old line\nShell \xc2\xb7 ");
        captured.push(Pipe::Stdout, &utf8[..1]);
        captured.push(Pipe::Stderr, b"Auto-approved\n--- end (0 ms) ---");
        captured.push(Pipe::Stdout, &utf8[1..]);
        captured.push(Pipe::Stdout, b"\r\n");
        assert_eq!(
            captured.streams(1),
            ("Shell · 完成\r\n".into(), String::new(), true)
        );
        assert_eq!(
            captured.streams(2),
            ("Shell · 完成\r\n".into(), "--- end (0 ms) ---".into(), true)
        );
        assert_eq!(
            captured.streams(4),
            (
                "old line\nShell · 完成\r\n".into(),
                "Auto-approved\n--- end (0 ms) ---".into(),
                false
            )
        );
        captured.push(Pipe::Stderr, &vec![b'x'; OUTPUT_CAP]);
        captured.push(Pipe::Stdout, b"ok");
        let (out, err, truncated) = captured.streams(usize::MAX);
        assert_eq!(out, "ok");
        assert_eq!(err.len(), OUTPUT_CAP - 2);
        assert!(truncated);
    }

    #[tokio::test]
    async fn job_output_attaches_independent_streams_and_freezes_elapsed_time() {
        use crate::tools::Tool;
        let mut ctx = super::super::tests::test_ctx();
        let table = table();
        ctx.jobs = Some(table.clone());
        let job = table
            .spawn(
                "echo OUT-ONE && echo ERR-TWO 1>&2 && exit 7",
                std::path::Path::new("."),
                Duration::from_secs(10),
            )
            .unwrap();
        for _ in 0..200 {
            if !job.is_live() && job.output_len() >= 14 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let outcome = JobOutput
            .run_with_attachments(&serde_json::json!({"id":job.id}), &ctx)
            .await
            .unwrap();
        let record = outcome.command_record.unwrap();
        assert_eq!(record.code, Some(7));
        assert_eq!(record.stdout.trim(), "OUT-ONE");
        assert_eq!(record.stderr.trim(), "ERR-TWO");
        assert!(record.background && record.source.is_empty());
        assert_eq!(record.elapsed_ms, job.elapsed().as_millis() as u64);
        assert!(!record.output().contains("cwd:"));
        assert!(outcome.text.contains("stdout:") && outcome.text.contains("stderr:"));
    }

    #[tokio::test]
    async fn captures_output_and_reports_the_exit_code() {
        let t = table();
        let job = t
            .spawn(
                "echo hello-from-a-job",
                std::path::Path::new("."),
                Duration::from_secs(20),
            )
            .unwrap();
        // poll until the waiter notices the exit
        for _ in 0..100 {
            if !job.status().is_running() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(job.status(), JobStatus::Exited(0), "{:?}", job.status());
        let (tail, _) = job.tail(20);
        assert!(tail.contains("hello-from-a-job"), "{tail:?}");
        assert_eq!(t.running(), 0);
    }

    #[tokio::test]
    async fn kill_stops_a_long_running_job() {
        let t = table();
        // a SINGLE long-lived process on both platforms: killing a shell whose
        // child survives would leave the pipe open and delay the test
        let cmd = if cfg!(windows) {
            "powershell -NoProfile -NonInteractive -Command Start-Sleep -Seconds 30"
        } else {
            "sleep 30"
        };
        let job = t
            .spawn(cmd, std::path::Path::new("."), Duration::from_secs(60))
            .unwrap();
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(job.status().is_running(), "job should still be running");
        assert!(t.kill(job.id), "kill returns true while running");
        for _ in 0..60 {
            if !job.status().is_running() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(job.status(), JobStatus::Killed);
        assert!(!t.kill(job.id), "a finished job cannot be killed twice");
    }

    /// Cancellation and session/provider switches must not leave servers
    /// holding ports: `stop_all` kills the running ones and keeps the finished
    /// ones readable.
    #[tokio::test]
    async fn stop_all_kills_running_jobs_and_keeps_the_list() {
        let t = table();
        let cmd = if cfg!(windows) {
            "powershell -NoProfile -NonInteractive -Command Start-Sleep -Seconds 30"
        } else {
            "sleep 30"
        };
        let slow = t
            .spawn(cmd, std::path::Path::new("."), Duration::from_secs(60))
            .unwrap();
        let quick = t
            .spawn(
                "echo done-already",
                std::path::Path::new("."),
                Duration::from_secs(20),
            )
            .unwrap();
        for _ in 0..100 {
            if !quick.status().is_running() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(quick.status(), JobStatus::Exited(0));
        assert_eq!(t.running(), 1);
        assert_eq!(t.stop_all(), 1, "exactly the running job is killed");
        assert_eq!(slow.status(), JobStatus::Killed);
        assert_eq!(t.running(), 0, "nothing stays alive after stop_all");
        assert_eq!(t.list().len(), 2, "finished jobs remain inspectable");
        assert_eq!(t.stop_all(), 0, "a second stop_all is a no-op");
    }

    #[tokio::test]
    async fn output_is_capped() {
        let job = Job {
            id: 1,
            command: "x".into(),
            cwd: std::path::PathBuf::from("."),
            started: Instant::now(),
            finished: OnceLock::new(),
            status: Mutex::new(JobStatus::Running),
            output: Mutex::new(Capture::default()),
            child: Mutex::new(None),
            live: Arc::new(AtomicUsize::new(0)),
            admitted: AtomicBool::new(false),
        };
        // ~1 KiB per line, a few more lines than the cap holds
        for i in 0..(OUTPUT_CAP / 1024 + 8) {
            job.push(
                Pipe::Stdout,
                format!("line {i} {}\n", "x".repeat(1000)).as_bytes(),
            );
        }
        job.push(Pipe::Stdout, b"THE-END\n");
        assert!(job.output_len() <= OUTPUT_CAP, "the buffer is capped");
        let (tail, truncated) = job.tail(10);
        assert!(truncated, "older lines must be reported as dropped");
        assert!(tail.ends_with("THE-END"), "newest output survives");
        assert!(!tail.contains("line 0 "), "oldest output is gone");
    }

    fn long_sleep() -> &'static str {
        if cfg!(windows) {
            "powershell -NoProfile -NonInteractive -Command Start-Sleep -Seconds 30"
        } else {
            "sleep 30"
        }
    }

    /// Admission is session-wide, not per round: once `MAX_LIVE_JOBS` children
    /// are alive, the next spawn is refused instead of piling up servers.
    #[tokio::test]
    async fn admission_refuses_more_than_the_live_cap_and_frees_a_slot_on_kill() {
        let t = table();
        let dir = std::env::temp_dir();
        let mut jobs = Vec::new();
        for _ in 0..MAX_LIVE_JOBS {
            jobs.push(
                t.spawn(long_sleep(), &dir, Duration::from_secs(60))
                    .unwrap(),
            );
        }
        assert_eq!(t.live(), MAX_LIVE_JOBS);
        let error = t
            .spawn(long_sleep(), &dir, Duration::from_secs(60))
            .err()
            .expect("the cap refuses another live job");
        assert!(
            error.to_string().contains("too many live background jobs"),
            "the refusal names the limit: {error}"
        );
        assert_eq!(t.live(), MAX_LIVE_JOBS, "a refused spawn leaks no slot");

        assert!(t.kill(jobs[0].id), "kill the first job");
        for _ in 0..40 {
            if t.live() < MAX_LIVE_JOBS {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(t.live(), MAX_LIVE_JOBS - 1, "the kill freed one slot");
        let admit = t
            .spawn(long_sleep(), &dir, Duration::from_secs(60))
            .expect("a freed slot admits the next job");
        assert!(admit.status().is_running());
        t.stop_all();
        for _ in 0..40 {
            if t.live() == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(t.live(), 0, "every killed child released its slot");
    }

    /// A job whose timeout fired but whose child is still alive keeps its
    /// slot: otherwise every round could start another one and nothing would
    /// bound the number of live processes.
    #[tokio::test]
    async fn a_timed_out_child_still_counts_against_the_cap_until_it_dies() {
        let t = table();
        let dir = std::env::temp_dir();
        let job = t
            .spawn(long_sleep(), &dir, Duration::from_millis(150))
            .unwrap();
        for _ in 0..100 {
            if !job.status().is_running() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        match job.status() {
            JobStatus::Failed(message) => assert!(
                message.contains("still running"),
                "the timeout explains itself: {message}"
            ),
            other => panic!("expected the timeout status, got {other:?}"),
        }
        assert_eq!(
            t.live(),
            1,
            "the child is alive, so its admission slot stays taken"
        );
        assert!(t.kill(job.id));
        assert_eq!(t.live(), 0, "killing the child frees the slot");
    }
}
