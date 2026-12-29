//! Filesystem tools: `list_dir`, `read_file`, `write_file`.
//!
//! All paths go through [`ensure_sandbox`]; when a sandbox root is configured
//! in `config.toml` (`tools.sandbox_root`), nothing outside it is touchable —
//! resolved symlinks included, since we canonicalize before comparing.

use std::path::Path;

use async_trait::async_trait;
use serde_json::{json, Value};

use super::{Tool, ToolCtx, ToolError};

/// Ensure a path is usable under the optional sandbox root.
///
/// `write` targets may not exist yet, so we canonicalize the nearest existing
/// ancestor and re-check the whole path against the canonicalized root.
pub(crate) fn ensure_sandbox(root: Option<&Path>, target: &Path) -> Result<(), ToolError> {
    let Some(root) = root else { return Ok(()) };

    let mut probe = target;
    loop {
        match std::fs::symlink_metadata(probe) {
            Ok(_) => break,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // A missing parent followed by ".." would be resolved only
                // after create_dir_all, potentially outside the checked root.
                if probe.file_name().is_none() {
                    return Err(ToolError::new(format!(
                        "unsafe unresolved path: {target:?}"
                    )));
                }
                probe = probe
                    .parent()
                    .ok_or_else(|| ToolError::new(format!("cannot resolve {target:?}")))?;
            }
            Err(e) => return Err(ToolError::new(format!("cannot inspect {probe:?}: {e}"))),
        }
    }

    let root_cx = root
        .canonicalize()
        .map_err(|e| ToolError::new(format!("sandbox root invalid: {e}")))?;
    let probe_cx = probe
        .canonicalize()
        .map_err(|e| ToolError::new(format!("cannot resolve {target:?}: {e}")))?;
    if !probe_cx.starts_with(&root_cx) {
        return Err(ToolError::new(format!(
            "path {:?} is outside the sandbox root {:?} (tools.sandbox_root in config)",
            target, root
        )));
    }
    Ok(())
}

/// ---------------------------------------------------------------------------
/// list_dir
/// ---------------------------------------------------------------------------
pub struct ListDir;

#[async_trait]
impl Tool for ListDir {
    fn name(&self) -> &'static str {
        "list_dir"
    }
    fn description(&self) -> &str {
        "List the entries of a directory (name, dirs with `/`, file sizes in bytes). Survey a location before reading files."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {"path": {"type": "string", "description": "Directory to list; defaults to the working directory"}},
            "required": []
        })
    }
    async fn run(&self, args: &Value, ctx: &ToolCtx) -> Result<String, ToolError> {
        let rel = super::optional_str(args, "path").unwrap_or(".");
        let dir = ctx.cwd.join(rel);
        ensure_sandbox(ctx.sandbox_root.as_deref(), &dir)?;
        let mut entries = tokio::fs::read_dir(&dir)
            .await
            .map_err(|e| ToolError::new(format!("cannot list {dir:?}: {e}")))?;
        let mut items: Vec<(String, bool, Option<u64>)> = Vec::new();
        while let Some(e) = entries.next_entry().await? {
            let meta = e.metadata().await?;
            let is_dir = meta.is_dir();
            let size = if is_dir { None } else { Some(meta.len()) };
            items.push((e.file_name().to_string_lossy().into_owned(), is_dir, size));
        }
        items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        if items.is_empty() {
            return Ok(format!("(empty directory: {})", dir.display()));
        }
        let mut out = String::new();
        let total = items.len();
        for (name, is_dir, size) in items.into_iter().take(2000) {
            if is_dir {
                out.push_str(&format!("{name}/\n"));
            } else {
                let shown = size
                    .map(|s| format!("{s}B"))
                    .unwrap_or_else(|| "?".to_string());
                out.push_str(&format!("{name} ({shown})\n"));
            }
        }
        if total > 2000 {
            out.push_str(&format!("...[truncated, {} entries total]\n", total));
        }
        Ok(out)
    }
}

/// ---------------------------------------------------------------------------
/// read_file
/// ---------------------------------------------------------------------------
pub struct ReadFile;

const READ_CAP: usize = 256 * 1024; // do not blow up the context window
const MAX_LINES_PER_READ: usize = 2000;
const MAX_LINE_CHARS: usize = 2000;

#[async_trait]
impl Tool for ReadFile {
    fn name(&self) -> &'static str {
        "read_file"
    }
    fn description(&self) -> &str {
        "Read a text file with 1-based line numbers. Binary files are refused. `offset` (1-based start line) and `limit` (max lines) page through large files."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "File path"},
                "offset": {"type": "integer", "description": "1-based start line (default 1)"},
                "limit": {"type": "integer", "description": "Max lines to read (default 2000, max 2000)"}
            },
            "required": ["path"]
        })
    }
    async fn run(&self, args: &Value, ctx: &ToolCtx) -> Result<String, ToolError> {
        let rel = arg_path(args)?;
        let path = ctx.cwd.join(rel);
        ensure_sandbox(ctx.sandbox_root.as_deref(), &path)?;
        let bytes = tokio::fs::read(&path)
            .await
            .map_err(|e| ToolError::new(format!("cannot read {path:?}: {e}")))?;
        if bytes.iter().take(8192).any(|b| *b == 0) {
            return Err(ToolError::new(format!(
                "{path:?} looks binary (NUL byte in first 8 KiB); use run_command for binary inspection"
            )));
        }
        if let Some(cp) = &ctx.checkpointing {
            cp.remember_read(&path, &bytes);
        }
        let total_bytes = bytes.len();
        let text = String::from_utf8_lossy(&bytes[..total_bytes.min(READ_CAP)]);
        let lines: Vec<&str> = text.lines().collect();
        let total_lines = lines.len();

        let offset = super::optional_usize(args, "offset").unwrap_or(1).max(1);
        if offset > total_lines.max(1) {
            return Err(ToolError::new(format!(
                "offset {offset} is beyond the end ({total_lines} lines); use a smaller offset"
            )));
        }
        let limit = super::optional_usize(args, "limit")
            .unwrap_or(MAX_LINES_PER_READ)
            .clamp(1, MAX_LINES_PER_READ);
        let end = (offset - 1 + limit).min(total_lines);

        let mut out = String::new();
        for (n, line) in lines[offset - 1..end].iter().enumerate() {
            let n = offset + n;
            let mut l = *line;
            if l.ends_with('\r') {
                l = &l[..l.len() - 1];
            }
            let shown: String = if l.chars().count() > MAX_LINE_CHARS {
                l.chars().take(MAX_LINE_CHARS).collect::<String>() + "...[line truncated]"
            } else {
                l.to_string()
            };
            out.push_str(&format!("{n}: {shown}\n"));
        }
        if end < total_lines {
            out.push_str(&format!(
                "...[showing lines {offset}..{end} of {total_lines}; repeat read_file with offset={} limit={} to continue]\n",
                end + 1,
                MAX_LINES_PER_READ.min(total_lines - end)
            ));
        }
        if total_bytes > READ_CAP {
            out.push_str(&format!(
                "...[file is {total_bytes} bytes; only the first {READ_CAP} were read]\n"
            ));
        }
        if out.trim().is_empty() {
            out.push_str("(empty file)\n");
        }
        Ok(out)
    }
}

/// ---------------------------------------------------------------------------
/// write_file
/// ---------------------------------------------------------------------------
pub struct WriteFile;

const WRITE_CAP: usize = 2 * 1024 * 1024;

#[async_trait]
impl Tool for WriteFile {
    fn name(&self) -> &'static str {
        "write_file"
    }
    fn description(&self) -> &str {
        "Create or (completely) overwrite a text file (UTF-8). Parent directories are created. Read a file before overwriting it."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "File path"},
                "content": {"type": "string", "description": "Full text file content"}
            },
            "required": ["path", "content"]
        })
    }
    async fn run(&self, args: &Value, ctx: &ToolCtx) -> Result<String, ToolError> {
        let rel = arg_path(args)?;
        let content = super::arg_str(args, "content")?;
        let path = ctx.cwd.join(rel);
        ensure_sandbox(ctx.sandbox_root.as_deref(), &path)?;
        if let Some(e) = ctx.write_refusal(self.name()) {
            return Err(e);
        }
        if content.len() > WRITE_CAP {
            return Err(ToolError::new(format!(
                "content is {} bytes, over the {WRITE_CAP}-byte write limit",
                content.len()
            )));
        }
        // review mode: park the planned content instead of touching the disk
        if let Some(staging) = ctx.staged.as_ref().filter(|_| ctx.reviewing()) {
            staging.stage_for(
                ctx,
                super::checkpoint::StagedChange::plan(
                    self.name(),
                    path,
                    content.to_string(),
                    None,
                    false,
                )
                .map_err(ToolError::new)?,
            )?;
            return Ok(format!(
                "staged {rel} ({} bytes) for review — nothing written yet",
                content.len()
            ));
        }
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| ToolError::new(format!("cannot create parent dirs: {e}")))?;
        }
        // write-ahead checkpoint: keep the pre-write content for /undo
        if let Some(cp) = &ctx.checkpointing {
            cp.snapshot(&path);
        }
        tokio::fs::write(&path, content)
            .await
            .map_err(|e| ToolError::new(format!("cannot write {path:?}: {e}")))?;
        Ok(format!(
            "wrote {} bytes to {}",
            content.len(),
            path.display()
        ))
    }
}

/// ---------------------------------------------------------------------------
/// delete_file
/// ---------------------------------------------------------------------------
pub struct DeleteFile;

#[async_trait]
impl Tool for DeleteFile {
    fn name(&self) -> &str {
        "delete_file"
    }
    fn description(&self) -> &str {
        "Delete ONE file (never a directory). The content is checkpointed first, so /undo restores it. Use dry_run to list what would be deleted. Prefer this over run_command for removing a file."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "File to delete"},
                "dry_run": {"type": "boolean", "description": "Only report what would be deleted (default false)"}
            },
            "required": ["path"]
        })
    }
    fn approval_summary(&self, args: &Value, ctx: &ToolCtx) -> Option<String> {
        let dry = args
            .get("dry_run")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !ctx.permission.get().writes_allowed()
            || ctx.permission.get() == crate::tools::PermissionMode::Yolo
            || (ctx.reviewing() && !dry)
        {
            return None;
        }
        let abs = ctx.cwd.join(args.get("path").and_then(Value::as_str)?);
        if dry {
            Some(format!(
                "Preview deletion only (no removal): {}",
                abs.display()
            ))
        } else {
            Some(format!("delete {}?", abs.display()))
        }
    }
    async fn run(&self, args: &Value, ctx: &ToolCtx) -> Result<String, ToolError> {
        let rel = arg_path(args)?;
        let path = ctx.cwd.join(rel);
        ensure_sandbox(ctx.sandbox_root.as_deref(), &path)?;
        if let Some(e) = ctx.write_refusal(self.name()) {
            return Err(e);
        }
        let meta = tokio::fs::metadata(&path)
            .await
            .map_err(|e| ToolError::new(format!("cannot stat {path:?}: {e}")))?;
        if meta.is_dir() {
            return Err(ToolError::new(format!(
                "{path:?} is a directory; delete its files individually (rm -r needs a shell command with its own approval)",
            )));
        }
        let dry = args
            .get("dry_run")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if dry {
            return Ok(format!(
                "dry run: would delete {} ({} bytes)",
                path.display(),
                meta.len()
            ));
        }
        if let Some(staging) = ctx.staged.as_ref().filter(|_| ctx.reviewing()) {
            staging.stage_for(
                ctx,
                super::checkpoint::StagedChange::plan(
                    self.name(),
                    path,
                    String::new(),
                    None,
                    false,
                )
                .map_err(ToolError::new)?,
            )?;
            return Ok(format!("staged deletion of {rel} for review"));
        }
        // checkpoint BEFORE deleting, so /undo can put the bytes back
        if let Some(cp) = &ctx.checkpointing {
            cp.snapshot(&path);
        }
        tokio::fs::remove_file(&path)
            .await
            .map_err(|e| ToolError::new(format!("cannot delete {path:?}: {e}")))?;
        Ok(format!(
            "deleted {} ({} bytes; /undo restores it)",
            path.display(),
            meta.len()
        ))
    }
}

/// ---------------------------------------------------------------------------
/// move_file
/// ---------------------------------------------------------------------------
pub struct MoveFile;

#[async_trait]
impl Tool for MoveFile {
    fn name(&self) -> &str {
        "move_file"
    }
    fn description(&self) -> &str {
        "Move or rename ONE file or directory. Both paths stay inside tools.sandbox_root when it is set. Refuses to overwrite an existing target unless `overwrite` is true. Checkpointed, so /undo restores the previous location."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "from": {"type": "string", "description": "Current path"},
                "to": {"type": "string", "description": "New path"},
                "overwrite": {"type": "boolean", "description": "Replace `to` if it exists (default false)"}
            },
            "required": ["from", "to"]
        })
    }
    async fn run(&self, args: &Value, ctx: &ToolCtx) -> Result<String, ToolError> {
        let from_rel = super::arg_str(args, "from")?;
        let to_rel = super::arg_str(args, "to")?;
        let from = ctx.cwd.join(from_rel);
        let to = ctx.cwd.join(to_rel);
        ensure_sandbox(ctx.sandbox_root.as_deref(), &from)?;
        ensure_sandbox(ctx.sandbox_root.as_deref(), &to)?;
        if let Some(e) = ctx.write_refusal(self.name()) {
            return Err(e);
        }
        if !from.exists() {
            return Err(ToolError::new(format!("{from:?} does not exist")));
        }
        let overwrite = args
            .get("overwrite")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if to.exists() && !overwrite {
            return Err(ToolError::new(format!(
                "{to:?} already exists; pass overwrite=true only if replacing it is intended",
            )));
        }
        if let Some(staging) = ctx.staged.as_ref().filter(|_| ctx.reviewing()) {
            staging.stage_for(
                ctx,
                super::checkpoint::StagedChange::plan(
                    self.name(),
                    to,
                    String::new(),
                    Some(from),
                    overwrite,
                )
                .map_err(ToolError::new)?,
            )?;
            return Ok(format!("staged move of {from_rel} -> {to_rel} for review"));
        }
        if let Some(parent) = to.parent().filter(|p| !p.as_os_str().is_empty()) {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| ToolError::new(format!("cannot create parent dirs: {e}")))?;
        }
        // checkpoint both ends: the source disappears and the target appears
        if let Some(cp) = &ctx.checkpointing {
            cp.snapshot(&from);
            cp.snapshot(&to);
        }
        tokio::fs::rename(&from, &to)
            .await
            .map_err(|e| ToolError::new(format!("cannot move {from:?} -> {to:?}: {e}")))?;
        Ok(format!(
            "moved {} -> {} (/undo restores it)",
            from.display(),
            to.display()
        ))
    }
}

/// Path-like argument that must be a string; the error text teaches models the
/// correct shape so they self-correct on the next round.
fn arg_path(args: &Value) -> Result<&str, ToolError> {
    super::arg_str(args, "path")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Arc;

    fn tempdir(name: &str) -> PathBuf {
        let id = std::process::id() as u64
            + std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos() as u64;
        let d = std::env::temp_dir().join(format!("kazi-test-{name}-{id}"));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn ctx_for(cwd: PathBuf, sandbox: Option<PathBuf>) -> ToolCtx {
        ToolCtx {
            cwd,
            sandbox_root: sandbox,
            timeout: std::time::Duration::from_secs(10),
            output_limit: 4096,
            allow_commands: vec![],
            approver: Arc::new(super::super::AutoApprover),
            checkpointing: None,
            todos: None,
            permission: super::super::Permission::default(),
            subagent: None,
            staged: None,
            reviewer: None,
            jobs: None,
        }
    }

    fn review_context(d: &std::path::Path) -> ToolCtx {
        let mut ctx = ctx_for(d.to_owned(), None);
        ctx.permission = crate::tools::Permission::new(crate::tools::PermissionMode::Review);
        ctx.staged = Some(Arc::new(crate::tools::checkpoint::Staging::new()));
        ctx
    }

    #[tokio::test]
    async fn review_move_overwrite_and_delete_are_deferred_and_undoable() {
        use crate::tools::{apply_reviewed, checkpoint::Checkpointing, ReviewOutcome};
        use std::fs;
        let d = tempdir("review-move");
        let ctx = review_context(&d);
        let staging = ctx.staged.as_ref().unwrap();
        let cp = Checkpointing::new(d.join("store"));
        let epoch = cp.open_task_epoch("review move and delete", 0, 0);
        fs::write(d.join("src"), "new").unwrap();
        fs::write(d.join("dest"), "old").unwrap();
        fs::write(d.join("remove"), [0, 2, 4]).unwrap();
        let dry = json!({"path":"remove","dry_run":true});
        assert!(DeleteFile
            .approval_summary(&dry, &ctx)
            .unwrap()
            .contains("no removal"));
        DeleteFile.run(&dry, &ctx).await.unwrap();
        assert!(staging.is_empty());
        let delete = json!({"path":"remove"});
        assert_eq!(DeleteFile.approval_summary(&delete, &ctx), None);
        DeleteFile.run(&delete, &ctx).await.unwrap();
        let mv_args = json!({"from":"src","to":"dest","overwrite":true});
        MoveFile.run(&mv_args, &ctx).await.unwrap();
        assert!(WriteFile
            .run(&json!({"path":"src","content":"oops"}), &ctx)
            .await
            .is_err());
        let changes = staging.take();
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0].kind(), "Delete");
        assert_eq!(changes[1].kind(), "Move + overwrite");
        assert_eq!(changes[1].display_path(&d), "src -> dest");
        assert_eq!(fs::read_to_string(d.join("dest")).unwrap(), "old");
        let verdict = ReviewOutcome::accept_all(&changes);
        for (path, original) in [("src", "new"), ("dest", "old")] {
            fs::write(d.join(path), "external").unwrap();
            let results = apply_reviewed(&changes, &verdict, Some(&cp));
            assert!(results.iter().all(Result::is_err));
            assert!(d.join("remove").exists());
            fs::write(d.join(path), original).unwrap();
        }
        fs::write(d.join("remove"), [0, 3, 4]).unwrap();
        assert!(apply_reviewed(&changes, &verdict, Some(&cp))
            .iter()
            .all(Result::is_err));
        fs::write(d.join("remove"), [0, 2, 4]).unwrap();
        let results = apply_reviewed(&changes, &verdict, Some(&cp));
        assert!(results.iter().all(Result::is_ok), "{results:?}");
        assert!(!d.join("remove").exists());
        assert!(!d.join("src").exists());
        assert_eq!(fs::read_to_string(d.join("dest")).unwrap(), "new");
        let receipt = cp.task_changes(epoch).unwrap().unwrap();
        cp.undo_task_changes(&receipt).unwrap();
        assert_eq!(fs::read_to_string(d.join("dest")).unwrap(), "old");
        assert_eq!(fs::read_to_string(d.join("src")).unwrap(), "new");
        assert_eq!(fs::read(d.join("remove")).unwrap(), [0, 2, 4]);
        fs::remove_dir_all(d).unwrap();
    }

    #[tokio::test]
    async fn review_directory_move_checks_contents_and_target() {
        use crate::tools::{apply_reviewed, ReviewOutcome};
        use std::fs;
        let d = tempdir("review-dir");
        let ctx = review_context(&d);
        fs::create_dir(d.join("old")).unwrap();
        fs::write(d.join("old/x"), "before").unwrap();
        MoveFile
            .run(&json!({"from":"old","to":"sub/new"}), &ctx)
            .await
            .unwrap();
        assert!(!d.join("sub").exists());
        let changes = ctx.staged.as_ref().unwrap().take();
        let verdict = ReviewOutcome::accept_all(&changes);
        assert_eq!(changes[0].kind(), "Move");
        assert!(changes[0].diff(&d).unwrap().text.contains("1 entries"));
        fs::write(d.join("old/x"), "edited").unwrap();
        assert!(apply_reviewed(&changes, &verdict, None)[0].is_err());
        assert!(!d.join("sub").exists());
        fs::write(d.join("old/x"), "before").unwrap();
        assert!(apply_reviewed(&changes, &verdict, None)[0].is_ok());
        assert_eq!(fs::read_to_string(d.join("sub/new/x")).unwrap(), "before");
        fs::remove_dir_all(d).unwrap();
    }

    #[tokio::test]
    async fn review_partial_hunks_preserve_line_endings_and_rejected_files() {
        use crate::tools::{apply_reviewed, ReviewIntent, ReviewOutcome};
        use std::fs;
        let d = tempdir("review-hunks");
        let ctx = review_context(&d);
        let unchanged = "middle\r\n".repeat(14);
        fs::write(d.join("edit"), format!("before\r\n{unchanged}last")).unwrap();
        WriteFile
            .run(
                &json!({"path":"edit","content":format!("after\r\n{unchanged}end\n")}),
                &ctx,
            )
            .await
            .unwrap();
        WriteFile
            .run(&json!({"path":"other","content":"no"}), &ctx)
            .await
            .unwrap();
        let changes = ctx.staged.as_ref().unwrap().take();
        assert_eq!(changes[0].kind(), "Overwrite");
        assert_eq!(changes[1].kind(), "Create");
        let mut verdict = ReviewOutcome::accept_all(&changes);
        for intent in [
            ReviewIntent::Revise,
            ReviewIntent::Block,
            ReviewIntent::Reread,
        ] {
            verdict.intent = intent;
            assert!(apply_reviewed(&changes, &verdict, None)
                .iter()
                .all(Result::is_err));
        }
        verdict.intent = ReviewIntent::Decide;
        verdict.files[0].hunks = vec![false, true];
        verdict.files[1].accepted = false;
        verdict.files[1].feedback = Some("Please leave this alone.\nJust this file.".into());
        let results = apply_reviewed(&changes, &verdict, None);
        assert!(results[0].is_ok());
        assert!(results[1].is_err());
        assert!(verdict
            .report(&changes[0], &d, results[0].clone())
            .contains("partially applied"));
        assert!(verdict
            .report(&changes[1], &d, results[1].clone())
            .ends_with("Please leave this alone.\nJust this file."));
        assert_eq!(
            fs::read_to_string(d.join("edit")).unwrap(),
            format!("before\r\n{unchanged}end\n")
        );
        assert!(!d.join("other").exists());
        fs::remove_dir_all(d).unwrap();
    }

    #[tokio::test]
    async fn write_file_snapshots_for_undo() {
        let d = tempdir("ckpt");
        let store = std::sync::Arc::new(crate::tools::checkpoint::Checkpointing::new(
            d.join("store"),
        ));
        let mut ctx = ctx_for(d.clone(), None);
        ctx.checkpointing = Some(store.clone());

        std::fs::write(d.join("a.txt"), "v1").unwrap();
        store.begin_epoch();
        WriteFile
            .run(&json!({"path": "a.txt", "content": "v2"}), &ctx)
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(d.join("a.txt")).unwrap(), "v2");

        let crate::tools::checkpoint::UndoOutcome::Replayed(done) = store.undo_latest().unwrap()
        else {
            panic!("epoch exists");
        };
        assert_eq!(done.restored, vec![d.join("a.txt")]);
        assert_eq!(
            std::fs::read_to_string(d.join("a.txt")).unwrap(),
            "v1",
            "undo must restore the pre-write content"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn read_only_blocks_writes() {
        let d = tempdir("ro");
        let ctx = ctx_for(d.clone(), None);
        ctx.permission.set(super::super::PermissionMode::ReadOnly);
        let err = WriteFile
            .run(&json!({"path": "x.txt", "content": "hi"}), &ctx)
            .await
            .unwrap_err();
        assert!(err.0.contains("read-only"), "got: {}", err.0);
        assert!(!d.join("x.txt").exists(), "nothing may be written");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn delete_is_checkpointed_and_refuses_directories() {
        let d = tempdir("del");
        let store = d.join("ckpt");
        let ctx = {
            let mut c = ctx_for(d.clone(), None);
            c.checkpointing = Some(std::sync::Arc::new(
                crate::tools::checkpoint::Checkpointing::new(store),
            ));
            c
        };
        ctx.checkpointing.as_ref().unwrap().begin_epoch();
        std::fs::write(d.join("gone.txt"), "precious").unwrap();
        // dry run touches nothing
        let out = DeleteFile
            .run(&json!({"path": "gone.txt", "dry_run": true}), &ctx)
            .await
            .unwrap();
        assert!(out.contains("would delete"), "{out}");
        assert!(d.join("gone.txt").exists());

        let out = DeleteFile
            .run(&json!({"path": "gone.txt"}), &ctx)
            .await
            .unwrap();
        assert!(out.contains("deleted"));
        assert!(!d.join("gone.txt").exists());
        // /undo can put it back: the checkpoint ran before the delete
        let undone = ctx.checkpointing.as_ref().unwrap().undo_latest().unwrap();
        assert!(matches!(
            undone,
            crate::tools::checkpoint::UndoOutcome::Replayed(_)
        ));
        assert_eq!(
            std::fs::read_to_string(d.join("gone.txt")).unwrap(),
            "precious"
        );

        std::fs::create_dir_all(d.join("dir")).unwrap();
        let err = DeleteFile
            .run(&json!({"path": "dir"}), &ctx)
            .await
            .unwrap_err();
        assert!(err.0.contains("is a directory"), "{}", err.0);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn move_file_refuses_to_clobber_without_overwrite() {
        let d = tempdir("move");
        let ctx = ctx_for(d.clone(), None);
        std::fs::write(d.join("a.txt"), "A").unwrap();
        std::fs::write(d.join("b.txt"), "B").unwrap();

        let err = MoveFile
            .run(&json!({"from": "a.txt", "to": "b.txt"}), &ctx)
            .await
            .unwrap_err();
        assert!(err.0.contains("already exists"), "{}", err.0);
        assert_eq!(std::fs::read_to_string(d.join("b.txt")).unwrap(), "B");

        MoveFile
            .run(&json!({"from": "a.txt", "to": "sub/c.txt"}), &ctx)
            .await
            .unwrap();
        assert!(!d.join("a.txt").exists());
        assert_eq!(std::fs::read_to_string(d.join("sub/c.txt")).unwrap(), "A");

        // overwrite is explicit
        MoveFile
            .run(
                &json!({"from": "b.txt", "to": "sub/c.txt", "overwrite": true}),
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(d.join("sub/c.txt")).unwrap(), "B");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn write_then_read_roundtrip() {
        let d = tempdir("fs");
        let ctx = ctx_for(d.clone(), None);
        let wrote = WriteFile
            .run(&json!({"path": "sub/a.txt", "content": "x\ny"}), &ctx)
            .await
            .unwrap();
        assert!(wrote.contains("wrote 3 bytes"));
        let read = ReadFile
            .run(&json!({"path": "sub/a.txt"}), &ctx)
            .await
            .unwrap();
        assert!(read.contains("1: x"));
        assert!(read.contains("2: y"));
        let list = ListDir.run(&json!({}), &ctx).await.unwrap();
        assert!(list.contains("sub/"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn sandbox_blocks_outside_paths() {
        let outer = tempdir("outer");
        let inside = outer.join("work");
        std::fs::create_dir_all(&inside).unwrap();
        let ctx = ctx_for(inside.clone(), Some(inside.clone()));
        let err = ReadFile
            .run(&json!({"path": "../secret.txt"}), &ctx)
            .await
            .unwrap_err();
        assert!(err.0.contains("outside the sandbox"));
        let _ = std::fs::remove_dir_all(&outer);
    }

    #[tokio::test]
    async fn paging_with_offset_limit() {
        let d = tempdir("page");
        let ctx = ctx_for(d.clone(), None);
        let big: String = (1..=30).map(|i| format!("line{i}\n")).collect();
        WriteFile
            .run(&json!({"path": "big.txt", "content": big}), &ctx)
            .await
            .unwrap();
        let page = ReadFile
            .run(&json!({"path": "big.txt", "offset": 25, "limit": 3}), &ctx)
            .await
            .unwrap();
        assert!(page.contains("25: line25"));
        assert!(page.contains("27: line27"));
        assert!(page.contains("continue"));
        // reading to the end must NOT ask to continue
        let tail = ReadFile
            .run(&json!({"path": "big.txt", "offset": 28}), &ctx)
            .await
            .unwrap();
        assert!(tail.contains("30: line30"));
        assert!(!tail.contains("continue"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
