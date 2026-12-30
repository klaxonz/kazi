//! Local sensors never invoke the agent. Keep file bytes and job output out
//! of snapshots; only the requested, bounded log matches can leave a sensor.
use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path};

use super::{ci, Event, Probe, Source};
use crate::tools::{file::ensure_sandbox, jobs::JobStatus, ToolCtx};

const MISSING: &str = "Source unavailable";
const DENIED: &str = "permission denied · choose a regular file inside the project";
const CHUNK: usize = 256 * 1024;
const ANCHOR: usize = 256;

pub(super) enum Sensor {
    Ci(ci::Probe),
    Status,
    Log(Tail),
    File([u8; 32]),
    Job,
}

impl Sensor {
    pub(super) fn new(ctx: &ToolCtx, source: &Source) -> Result<Self, String> {
        ensure_sandbox(ctx.sandbox_root.as_deref(), &ctx.cwd)
            .map_err(|_| "permission denied · project outside allowed root")?;
        let initial = |path: &Path| {
            open(ctx, path).map_err(|e| {
                if e == MISSING {
                    "Missing source · choose an existing file".into()
                } else {
                    e
                }
            })
        };
        match source {
            Source::Ci => {
                if ctx.permission.blocked() || ctx.write_refusal("CI monitor").is_some() {
                    return Err("permission denied · CI checks need command access".into());
                }
                Ok(Self::Ci(ci::Probe::default()))
            }
            Source::Status(path) => {
                initial(path)?;
                Ok(Self::Status)
            }
            Source::File(path) => Ok(Self::File(fingerprint(initial(path)?)?)),
            Source::Log(path, needle) => {
                if needle.len() > 512 || needle.contains(char::is_control) {
                    return Err("Enter a short, single-line log filter.".into());
                }
                Ok(Self::Log(Tail::start(initial(path)?)?))
            }
            Source::Job(id) => {
                if ctx.jobs.as_ref().and_then(|table| table.get(*id)).is_none() {
                    return Err(format!("Job #{id} unavailable · check /jobs"));
                }
                Ok(Self::Job)
            }
        }
    }

    fn local(&mut self, ctx: &ToolCtx, source: &Source) -> Result<Event, String> {
        match (self, source) {
            (Self::Status, Source::Status(path)) => {
                let mut bytes = Vec::new();
                open(ctx, path)?
                    .take(4096)
                    .read_to_end(&mut bytes)
                    .map_err(io_error)?;
                let first = bytes.split(|&c| c == b'\n').next().unwrap_or_default();
                let word = std::str::from_utf8(first)
                    .map_err(|_| "Invalid UTF-8 in status")?
                    .trim_start_matches('\u{feff}')
                    .split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                outcome("Status", word)
            }
            (Self::File(before), Source::File(path)) => {
                let after = fingerprint(open(ctx, path)?)?;
                if *before == after {
                    return Ok(Event::Quiet);
                }
                *before = after;
                Ok(Event::Changed("File changed".into()))
            }
            (Self::Log(cursor), Source::Log(path, pattern)) => {
                cursor.poll(open(ctx, path)?, pattern)
            }
            (Self::Job, Source::Job(id)) => {
                let job = ctx
                    .jobs
                    .as_ref()
                    .and_then(|table| table.get(*id))
                    .ok_or_else(|| format!("Job #{id} unavailable · check /jobs"))?;
                let (reason, text) = match job.status() {
                    JobStatus::Running => {
                        return Ok(Event::Progress(format!("Job #{id} · running")))
                    }
                    JobStatus::Exited(0) => ("success", "exited 0".to_string()),
                    JobStatus::Exited(n) => ("failed", format!("exited {n} (failed)")),
                    JobStatus::Failed(_) => ("failed", "failed · check /jobs".into()),
                    JobStatus::Killed => ("cancelled", "killed".into()),
                };
                Ok(Event::Done(reason.into(), format!("Job #{id} · {text}")))
            }
            _ => Err(MISSING.into()),
        }
    }
}

impl Probe for Sensor {
    async fn check(&mut self, ctx: &ToolCtx, source: &Source) -> Result<Event, String> {
        if let Self::Ci(probe) = self {
            return outcome("CI", probe.check(ctx).await?);
        }
        // Local reads are bounded regular-file operations. Keep the cursor
        // and its read in one task so a cancelled check leaves no detached
        // blocking reader competing for the next slice.
        if tokio::runtime::Handle::current().runtime_flavor()
            == tokio::runtime::RuntimeFlavor::MultiThread
        {
            tokio::task::block_in_place(|| self.local(ctx, source))
        } else {
            self.local(ctx, source)
        }
    }
}

fn outcome(label: &str, value: String) -> Result<Event, String> {
    match value.split_whitespace().next().unwrap_or_default() {
        "running" => Ok(Event::Progress(value)),
        final_state @ ("success" | "failed") => Ok(Event::Done(
            final_state.into(),
            format!("{label} · {value}"),
        )),
        _ => Err("Expected status running, success or failed".into()),
    }
}

fn io_error(error: std::io::Error) -> String {
    if error.kind() == std::io::ErrorKind::PermissionDenied {
        DENIED
    } else {
        MISSING
    }
    .into()
}

fn open(ctx: &ToolCtx, path: &Path) -> Result<File, String> {
    let root = ctx.cwd.canonicalize().map_err(io_error)?;
    let relative = if path.is_absolute() {
        path.strip_prefix(&ctx.cwd)
            .or_else(|_| path.strip_prefix(&root))
            .map_err(|_| DENIED)?
    } else {
        path
    };
    let mut file = root.clone();
    for component in relative.components() {
        let name = match component {
            Component::CurDir => continue,
            Component::Normal(name) => name,
            _ => return Err(DENIED.into()),
        };
        #[cfg(windows)]
        if name.to_string_lossy().contains(':') {
            return Err(DENIED.into());
        }
        file.push(name);
        let meta = fs::symlink_metadata(&file).map_err(io_error)?;
        if meta.is_symlink() {
            return Err(DENIED.into());
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return Err(DENIED.into());
            }
        }
    }
    if !fs::metadata(&file).map_err(io_error)?.is_file()
        || !file.canonicalize().map_err(io_error)?.starts_with(&root)
    {
        return Err(DENIED.into());
    }
    ensure_sandbox(ctx.sandbox_root.as_deref(), &file).map_err(|_| DENIED)?;
    File::open(file).map_err(io_error)
}

fn fingerprint(mut file: File) -> Result<[u8; 32], String> {
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    let mut block = [0; 16384];
    let mut size = 0;
    loop {
        let n = file.read(&mut block).map_err(io_error)?;
        if n == 0 {
            return Ok(hash.finish().as_ref().try_into().unwrap());
        }
        size += n;
        if size > 8 * 1024 * 1024 {
            return Err("File too large for content checks (8 MiB). Use log mode.".into());
        }
        hash.update(&block[..n]);
    }
}

#[derive(Default)]
pub(super) struct Tail {
    offset: u64,
    anchor: Vec<u8>,
    partial: Vec<u8>,
    skip_partial: bool,
    seen: VecDeque<[u8; 32]>,
}

impl Tail {
    fn start(mut file: File) -> Result<Self, String> {
        let offset = file.seek(SeekFrom::End(0)).map_err(io_error)?;
        let mut anchor = vec![0u8; offset.min(ANCHOR as u64) as usize];
        file.seek(SeekFrom::Start(offset - anchor.len() as u64))
            .map_err(io_error)?;
        file.read_exact(&mut anchor).map_err(io_error)?;
        let skip_partial = !anchor.is_empty() && !anchor.ends_with(b"\n");
        Ok(Self {
            offset,
            anchor,
            skip_partial,
            ..Self::default()
        })
    }

    fn poll(&mut self, mut file: File, pattern: &str) -> Result<Event, String> {
        // A copied/rotated file may have the same length, or already be
        // longer. Compare the bytes just before the cursor before resuming.
        let start = self.offset - self.anchor.len() as u64;
        file.seek(SeekFrom::Start(start)).map_err(io_error)?;
        let mut prior = Vec::new();
        (&mut file)
            .take(self.anchor.len() as u64)
            .read_to_end(&mut prior)
            .map_err(io_error)?;
        let rotated = prior != self.anchor;
        if rotated {
            file.seek(SeekFrom::Start(0)).map_err(io_error)?;
            prior.clear();
        }
        let mut bytes = Vec::new();
        file.take(CHUNK as u64)
            .read_to_end(&mut bytes)
            .map_err(io_error)?;
        if bytes.is_empty() {
            // Rotation can briefly expose an empty replacement before a
            // copy is restored. Keep the original cursor until data arrives.
            return Ok(Event::Quiet);
        }
        if rotated {
            self.partial.clear();
            self.skip_partial = false;
            self.offset = 0;
        }
        self.offset += bytes.len() as u64;
        prior.extend_from_slice(&bytes);
        self.anchor = prior[prior.len().saturating_sub(ANCHOR)..].to_vec();
        let mut found = Vec::new();
        let mut count = 0;
        let pattern = if pattern.trim().is_empty() {
            "error".to_owned()
        } else {
            pattern.to_lowercase()
        };
        for part in bytes.split_inclusive(|&c| c == b'\n') {
            if !self.skip_partial {
                self.partial.extend_from_slice(part);
            }
            if !part.ends_with(b"\n") {
                if self.partial.len() > CHUNK {
                    self.partial.clear();
                    self.skip_partial = true;
                    return Err("Log line too long (256 KiB)".into());
                }
                break;
            }
            if self.skip_partial {
                self.skip_partial = false;
                continue;
            }
            let raw = std::mem::take(&mut self.partial);
            let line = String::from_utf8_lossy(&raw);
            let text = line.trim().to_lowercase();
            let event = without_timestamp(&text);
            let recovered = recovery(event);
            if text.contains(&pattern) && !(pattern == "error" && recovered) {
                let key: [u8; 32] = ring::digest::digest(&ring::digest::SHA256, event.as_bytes())
                    .as_ref()
                    .try_into()
                    .unwrap();
                if self.seen.contains(&key) {
                    continue;
                }
                if self.seen.len() >= 128 {
                    self.seen.pop_front();
                }
                self.seen.push_back(key);
                count += 1;
                if found.len() < 4 {
                    let snippet = crate::tools::clip_line(line.trim(), 180);
                    found.push(crate::tools::shell::approval_text(&snippet, false));
                }
            } else if recovered {
                self.seen.clear();
            }
        }
        if count == 0 {
            return Ok(Event::Quiet);
        }
        let extra = if count > found.len() {
            format!(" · +{} more", count - found.len())
        } else {
            String::new()
        };
        Ok(Event::Changed(format!(
            "Log · {}{extra}",
            found.join(" | ")
        )))
    }
}

fn without_timestamp(mut line: &str) -> &str {
    while let Some((prefix, rest)) = line.split_once(char::is_whitespace) {
        if !prefix.contains([':', '-'])
            || !prefix.chars().any(|c| c.is_ascii_digit())
            || !prefix
                .chars()
                .all(|c| c.is_ascii_digit() || "[]:.-+tz".contains(c))
        {
            break;
        }
        line = rest.trim_start();
    }
    line
}

// Recovery is a status assertion, not a word anywhere in a log message.
// An unrelated "INFO ping ok" must not re-arm every prior failure.
fn recovery(line: &str) -> bool {
    let line = ["[info]", "info:", "info ", "status:", "status="]
        .into_iter()
        .find_map(|prefix| line.strip_prefix(prefix))
        .unwrap_or(line)
        .trim()
        .trim_end_matches(['.', '!', '。']);
    matches!(
        line,
        "recovered"
            | "resolved"
            | "success"
            | "healthy"
            | "ok"
            | "service recovered"
            | "server recovered"
            | "back to normal"
            | "error resolved"
            | "errors resolved"
            | "incident resolved"
            | "已恢复"
            | "已解决"
            | "恢复正常"
            | "服务已恢复"
    )
}
