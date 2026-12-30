//! Read only the fields needed to follow one run. Never execute a prompt
//! as a shell command, read build logs, or forward CLI output to the model.
use crate::tools::{file::ensure_sandbox, shell, ToolCtx};
use serde::Deserialize;
use std::{path::PathBuf, process::Stdio};
use tokio::{io::AsyncReadExt, process::Command};

const FIELDS: &str = "databaseId,status,conclusion";
#[derive(Default)]
pub(super) struct Probe {
    id: Option<u64>,
    branch: Option<String>,
}

#[derive(Deserialize)]
struct Run {
    #[serde(rename = "databaseId")]
    id: u64,
    status: String,
    conclusion: Option<String>,
}

impl Probe {
    pub(super) async fn check(&mut self, ctx: &ToolCtx) -> Result<String, String> {
        let run: Run = if let Some(id) = self.id {
            let out = query(
                ctx,
                "gh",
                &["run", "view", &id.to_string(), "--json", FIELDS],
            )
            .await?;
            serde_json::from_slice(&out).map_err(|_| "Invalid GitHub Actions run")?
        } else {
            if self.branch.is_none() {
                let raw = query(ctx, "git", &["branch", "--show-current"]).await?;
                let name = std::str::from_utf8(&raw)
                    .map_err(|_| "Invalid branch name")?
                    .trim();
                if name.is_empty() || name.starts_with('-') || name.chars().any(char::is_control) {
                    return Err("Check out a named branch to follow CI".into());
                }
                self.branch = Some(name.into());
            }
            let out = query(
                ctx,
                "gh",
                &[
                    "run",
                    "list",
                    "--branch",
                    self.branch.as_deref().unwrap_or_default(),
                    "--limit",
                    "1",
                    "--json",
                    FIELDS,
                ],
            )
            .await?;
            let runs: Vec<Run> =
                serde_json::from_slice(&out).map_err(|_| "Invalid GitHub Actions run list")?;
            runs.into_iter()
                .next()
                .ok_or("No Actions run for this branch")?
        };
        self.observe(run)
    }
    fn observe(&mut self, run: Run) -> Result<String, String> {
        if run.id == 0 || self.id.is_some_and(|id| id != run.id) {
            return Err("GitHub returned a different run".into());
        }
        self.id = Some(run.id);
        let state = match run.status.as_str() {
            "completed" => match run.conclusion.as_deref() {
                Some("success") => "success",
                None | Some("") => return Err("Missing CI conclusion".into()),
                _ => "failed",
            },
            "queued" | "in_progress" | "waiting" | "requested" | "pending" | "action_required" => {
                "running"
            }
            _ => return Err("Unknown CI status".into()),
        };
        Ok(format!("{state} · run #{}", run.id))
    }
}

// Search only absolute PATH entries. In particular never let Windows choose
// an executable in the monitored working directory ahead of the real CLI.
fn executable(name: &str) -> Option<PathBuf> {
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(&file))
        .find(|path| path.is_file())
}

async fn query(ctx: &ToolCtx, program: &str, args: &[&str]) -> Result<Vec<u8>, String> {
    if ctx.permission.blocked() || ctx.write_refusal("CI check").is_some() {
        return Err("permission denied · CI checks need command access".into());
    }
    ensure_sandbox(ctx.sandbox_root.as_deref(), &ctx.cwd)
        .map_err(|_| "permission denied · project outside allowed root")?;
    let mut cmd =
        Command::new(executable(program).ok_or_else(|| format!("{program} not found on PATH"))?);
    shell::no_console_window(&mut cmd);
    #[cfg(unix)]
    cmd.process_group(0);
    cmd.args(args)
        .current_dir(&ctx.cwd)
        .kill_on_drop(true)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().map_err(|_| format!("Cannot start {program}"))?;
    let mut tree = shell::ProcessTree::new(&child);
    let mut buf = Vec::new();
    child
        .stdout
        .take()
        .ok_or("Missing CI output")?
        .take(16385)
        .read_to_end(&mut buf)
        .await
        .map_err(|_| "Cannot read CI output")?;
    if buf.len() > 16384 {
        return Err("Unexpectedly large CI result".into());
    }
    let status = child.wait().await.map_err(|_| "Cannot wait for CI check")?;
    tree.disarm();
    if !status.success() {
        return Err(match (program, status.code()) {
            ("gh", Some(4)) => "permission denied · check gh auth status",
            ("gh", _) => "GitHub CLI failed · check gh auth status and repository access",
            _ => "Git failed · open a branch in a repository",
        }
        .into());
    }
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn checks_pin_the_first_run_and_require_a_conclusion() {
        let mut p = Probe::default();
        let run = |id, status: &str, outcome: &str| Run {
            id,
            status: status.into(),
            conclusion: Some(outcome.into()),
        };
        assert!(p
            .observe(run(42, "in_progress", ""))
            .unwrap()
            .starts_with("running"));
        assert!(p.observe(run(43, "completed", "success")).is_err());
        assert!(p.observe(run(42, "completed", "")).is_err());
        assert!(p
            .observe(run(42, "completed", "failure"))
            .unwrap()
            .starts_with("failed"));
        assert!(p
            .observe(run(42, "completed", "success"))
            .unwrap()
            .starts_with("success"));
    }
}
