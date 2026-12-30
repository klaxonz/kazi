//! Bounded, non-interactive Git and gh readers. Never forward stderr: it
//! may contain private remotes, credentials or an unsolicited login URL.
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::{BYTE_LIMIT, TOO_LARGE};

pub(super) fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    run(root, "git", args)
}

pub(super) fn run(root: &Path, exe: &str, args: &[&str]) -> Result<String, String> {
    let mut c = Command::new(exe);
    let reason = if exe == "git" {
        c.args([
            "--no-pager",
            "--no-optional-locks",
            "--no-replace-objects",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.quotePath=false",
            "-c",
            "core.hooksPath=",
            "-c",
            "diff.suppressBlankEmpty=false",
        ]);
        "Git comparison unavailable. Check the revision and repository access."
    } else {
        "PR unavailable. Check gh installation, access and the PR number or URL."
    };
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_EXTERNAL_DIFF",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
        "GH_REPO",
        "GIT_DIFF_OPTS",
    ] {
        c.env_remove(key);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        c.process_group(0);
    }
    let mut child = c
        .args(args)
        .current_dir(root)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GH_PAGER", "cat")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| reason)?;
    let pipe = child.stdout.take().expect("piped review stdout");
    let (sender, reader) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let result = pipe.take(BYTE_LIMIT as u64 + 1).read_to_end(&mut buf);
        let _ = sender.send(result.map(|_| buf));
    });
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut collect = || {
        let bytes = reader
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| "Review timed out. Nothing was sent.")?
            .map_err(|_| reason)?;
        if bytes.len() > BYTE_LIMIT {
            return Err(TOO_LARGE.to_owned());
        }
        while Instant::now() < deadline {
            if let Some(status) = child.try_wait().map_err(|_| reason)? {
                if !status.success() {
                    return Err(reason.to_owned());
                }
                return String::from_utf8(bytes)
                    .map_err(|_| "Cannot review a non-UTF-8 diff or path.".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Err("Review timed out. Nothing was sent.".to_string())
    };
    let result = collect();
    if result.is_err() && !matches!(child.try_wait(), Ok(Some(_))) {
        crate::tools::jobs::kill_process_tree(Some(child.id()));
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}
