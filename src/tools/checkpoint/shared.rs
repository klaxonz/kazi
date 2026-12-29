//! Optimistic versions for the approval interval and short, exclusive path
//! reservations for commits. No mutex is held while a user or tool is awaited.
use super::{read_task_file, Checkpointing, FileState, StagedChange};
use crate::tools::{edited_path, file::ensure_sandbox, ToolCall, ToolCtx};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Weak,
};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, MutexGuard},
};

#[derive(Default)]
struct Access {
    busy: HashSet<PathBuf>,
    shell: Vec<(PathBuf, Weak<AtomicBool>)>,
    last: HashMap<PathBuf, Write>,
    version: u64,
}

struct Write {
    launch: u64,
    session: String,
    epoch: Option<u64>,
    state: FileState,
    version: u64,
}

fn access() -> MutexGuard<'static, Access> {
    static FILES: LazyLock<Mutex<Access>> = LazyLock::new(Default::default);
    FILES.lock().unwrap_or_else(|e| e.into_inner())
}

/// Canonicalise aliases even before a file or its parent directories exist.
fn key(path: &Path) -> Result<PathBuf, String> {
    let mut parent = path;
    let mut tail = Vec::new();
    loop {
        match parent.canonicalize() {
            Ok(mut resolved) => {
                for name in tail.into_iter().rev() {
                    resolved.push(name);
                }
                #[cfg(windows)]
                if let Some(text) = resolved.to_str() {
                    return Ok(PathBuf::from(text.to_lowercase()));
                }
                return Ok(resolved);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                tail.push(
                    parent
                        .file_name()
                        .ok_or_else(|| format!("Cannot resolve {}", path.display()))?,
                );
                parent = parent.parent().ok_or_else(|| e.to_string())?;
            }
            Err(e) => return Err(format!("Cannot check {}: {e}", path.display())),
        }
    }
}

fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

fn state(path: &Path) -> Result<FileState, String> {
    read_task_file(path, 0)
        .map(|(state, _)| state)
        .map_err(|e| format!("Cannot verify {}: {e}", path.display()))
}

/// A command's scan sees all disk changes under the directory. An
/// overlapping command makes attribution ambiguous, and a file claimed by
/// another tool after the scan started must never enter this command's undo.
pub(super) struct ShellWatch {
    version: u64,
    overlap: Arc<AtomicBool>,
}

impl ShellWatch {
    pub(super) fn start(root: &Path) -> Self {
        let mut files = access();
        let overlap = Arc::new(AtomicBool::new(false));
        files.shell.retain(|(other, weak)| {
            let Some(flag) = weak.upgrade() else {
                return false;
            };
            if overlaps(root, other) {
                flag.store(true, Ordering::Release);
                overlap.store(true, Ordering::Release);
            }
            true
        });
        files
            .shell
            .push((root.to_owned(), Arc::downgrade(&overlap)));
        Self {
            version: files.version,
            overlap,
        }
    }

    pub(super) fn reserve(&self, path: &Path) -> Option<Reservation> {
        let claim = Reservation::take([path]).ok()?;
        if self.overlap.load(Ordering::Acquire)
            || access()
                .last
                .get(&claim.0[0])
                .is_some_and(|w| w.version > self.version)
        {
            return None;
        }
        Some(claim)
    }
}

/// Epochs are allocated at task *start*. A slow task may be the last
/// writer even though it has a smaller epoch than the selected task.
pub(super) fn protect_writer(path: &Path, selected: &[u64]) -> std::io::Result<()> {
    let target = key(path).map_err(std::io::Error::other)?;
    if let Some(last) = access().last.get(&target) {
        if last.epoch.is_some_and(|id| !selected.contains(&id)) {
            return Err(std::io::Error::other(format!(
                "Shared file conflict · {} now belongs to session {}. Current file kept.",
                path.display(),
                last.session
            )));
        }
    }
    Ok(())
}

pub(crate) struct Reservation(Vec<PathBuf>);

impl Reservation {
    pub(crate) fn take<'a>(paths: impl IntoIterator<Item = &'a Path>) -> Result<Self, String> {
        let keys = paths.into_iter().map(key).collect::<Result<Vec<_>, _>>()?;
        let mut files = access();
        for target in &keys {
            if files.busy.iter().any(|k| overlaps(k, target)) {
                return Err(format!("Shared file conflict · {} is being changed. Nothing written. Re-read it after the other task finishes or use a separate worktree.",target.display()));
            }
        }
        files.busy.extend(keys.iter().cloned());
        Ok(Self(keys))
    }

    pub(crate) fn forget(&self) {
        let mut files = access();
        for key in &self.0 {
            files.last.remove(key);
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut files = access();
        for key in &self.0 {
            files.busy.remove(key);
        }
    }
}

impl Checkpointing {
    pub(crate) fn remember_read(&self, path: &Path, bytes: &[u8]) {
        if self.session_label().is_none() {
            return;
        }
        if let Ok(path) = key(path) {
            use std::hash::Hasher;
            let mut hash = super::DefaultHasher::new();
            for chunk in bytes.chunks(8192) {
                hash.write(chunk);
            }
            self.read_versions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(path, hash.finish());
        }
    }

    pub(crate) fn remember_write(&self, path: &Path) {
        let (Some(session), Ok(key), Ok(state)) = (self.session_label(), key(path), state(path))
        else {
            return;
        };
        self.read_versions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
        let epoch = self.current_epoch();
        let mut files = access();
        files.version += 1;
        let version = files.version;
        files.last.insert(
            key,
            Write {
                launch: self.launch,
                session,
                epoch,
                state,
                version,
            },
        );
    }

    fn conflict(&self, path: &Path, current: &FileState) -> Option<String> {
        let session = self.session_label()?;
        let previous = self
            .read_versions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(path)
            .copied();
        let files = access();
        if let Some(last) = files.last.get(path) {
            if last.launch != self.launch || last.session != session {
                return Some(format!("last written by session {}", last.session));
            }
            if last.state != *current {
                return Some("changed since this session wrote it".into());
            }
        }
        if let Some((_, other)) = files
            .last
            .iter()
            .find(|(p, w)| overlaps(p, path) && w.launch != self.launch)
        {
            return Some(format!("overlaps an edit by session {}", other.session));
        }
        if previous
            .is_some_and(|read| !matches!(current, FileState::File{digest,..} if *digest==read))
        {
            return Some("changed since this session read it".into());
        }
        None
    }

    pub(crate) fn check_ownership(&self, epoch: u64, path: &Path) -> Result<(), String> {
        let key = key(path)?;
        let now = state(path)?;
        if let Some(last) = access().last.get(&key) {
            if last.launch != self.launch || last.epoch != Some(epoch) || last.state != now {
                return Err(format!("Shared file conflict · {} changed after this task's write. Kept the current file.",path.display()));
            }
        }
        Ok(())
    }
}

struct Target {
    path: PathBuf,
    key: PathBuf,
    state: FileState,
    version: Option<u64>,
}

pub(crate) struct EditPlan {
    targets: Vec<Target>,
    pub(crate) warning: Option<String>,
}

impl EditPlan {
    pub(crate) fn prepare(ctx: &ToolCtx, call: &ToolCall) -> Result<Option<Self>, String> {
        let (Some(cp), Some(rel)) = (ctx.checkpointing.as_deref(), edited_path(call)) else {
            return Ok(None);
        };
        let direct = !ctx.reviewing()
            && cp.session_label().is_some()
            && !(call.name == "delete_file" && call.arguments["dry_run"] == true);
        let from = (call.name == "move_file")
            .then(|| call.arguments["from"].as_str())
            .flatten();
        let mut targets = Vec::new();
        let mut reasons = Vec::new();
        for rel in std::iter::once(rel).chain(from) {
            let path = ctx.cwd.join(rel);
            ensure_sandbox(ctx.sandbox_root.as_deref(), &path).map_err(|e| e.0)?;
            if !direct {
                continue;
            }
            let key = key(&path)?;
            let state = state(&path)?;
            let version = access().last.get(&key).map(|w| w.version);
            if let Some(reason) = cp.conflict(&key, &state) {
                reasons.push(format!("{} · {reason}", path.display()));
            }
            targets.push(Target {
                path,
                key,
                state,
                version,
            });
        }
        if !direct {
            return Ok(None);
        }
        let warning = (!reasons.is_empty()).then(|| {
            let excerpt = |key: &str| {
                let raw = call.arguments[key].as_str().unwrap_or_default();
                format!("{:?}",crate::tools::clip_line(raw,120))
            };
            let proposal = match call.name.as_str() {
                "write_file" => format!("\n  Replace with {}",excerpt("content")),
                "apply_patch" => format!("\n  Replace {} with {}",excerpt("find"), excerpt("replace")),
                _ => String::new(),
            };
            format!(
                "Shared file conflict · {}\n  {} · {}{proposal}\n  cwd: {}\n  Allow once to change this version, or deny and re-read.",
                reasons.join("\n  "), call.name, crate::tools::call_summary(call), ctx.cwd.display()
            )
        });
        Ok(Some(Self { targets, warning }))
    }

    pub(crate) fn acquire(&self, cp: &Checkpointing) -> Result<Reservation, String> {
        let guard = Reservation::take(self.targets.iter().map(|p| p.path.as_path()))?;
        let epoch = cp.current_epoch();
        for (target, resolved) in self.targets.iter().zip(&guard.0) {
            let now = state(&target.path)?;
            let files = access();
            let latest = files.last.get(resolved);
            // Sequential edits in a single tool round all passed preflight
            // together. An earlier edit in that round may be the new base.
            let own = latest.is_some_and(|w| {
                w.launch == cp.launch
                    && w.epoch == epoch
                    && w.state == now
                    && Some(w.version) != target.version
            });
            if resolved != &target.key
                || (!own && (target.state != now || target.version != latest.map(|w| w.version)))
            {
                return Err(format!("Shared file conflict · {} changed before execution. Nothing written. Re-read the current version and request fresh approval.",target.path.display()));
            }
        }
        Ok(guard)
    }

    pub(crate) fn committed(&self, cp: &Checkpointing) {
        for target in &self.targets {
            cp.remember_write(&target.path);
        }
    }
}

impl StagedChange {
    pub(crate) fn paths(&self) -> impl Iterator<Item = &Path> {
        std::iter::once(self.path.as_path()).chain(self.source())
    }

    pub(super) fn has_shared_conflict(&self, cp: &Checkpointing) -> bool {
        self.paths().any(|p| match (key(p), state(p)) {
            (Ok(k), Ok(s)) => cp.conflict(&k, &s).is_some(),
            _ => true,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{
        apply_reviewed, Approver, Decision, Permission, PermissionMode, ReviewOutcome, ToolRegistry,
    };
    use serde_json::json;
    use std::fs;

    struct Gate(bool);
    #[async_trait::async_trait]
    impl Approver for Gate {
        async fn decide(&self, tool: &str, summary: &str) -> Decision {
            assert_eq!(tool, "write_file");
            assert!(
                summary.contains("Shared file conflict") && summary.contains("shared.txt"),
                "{summary}"
            );
            if self.0 {
                Decision::Allow
            } else {
                Decision::Deny(None)
            }
        }
    }

    fn project() -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("kazi-shared-{}", super::super::fresh_launch_id()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("shared.txt"), "base").unwrap();
        root
    }

    fn context(root: &Path, name: &str) -> ToolCtx {
        let mut ctx = crate::tools::tests::test_ctx();
        ctx.cwd = root.to_owned();
        ctx.sandbox_root = Some(ctx.cwd.clone());
        ctx.permission = Permission::new(PermissionMode::Edit);
        ctx.approver = Arc::new(Gate(true));
        let cp = Arc::new(Checkpointing::new(root.join(".kazi/checkpoints")));
        cp.identify(name);
        cp.open_task_epoch(name, 0, 0);
        ctx.checkpointing = Some(cp);
        ctx.staged = Some(Arc::new(super::super::Staging::new()));
        ctx
    }

    fn write(content: &str) -> ToolCall {
        ToolCall {
            id: "id".into(),
            name: "write_file".into(),
            arguments: json!({"path":"./shared.txt","content":content}),
        }
    }

    async fn edit(ctx: &ToolCtx, content: &str, prompt: bool) -> crate::tools::ToolOutcome {
        let tools = ToolRegistry::builtin();
        let call = write(content);
        let mut events = Vec::new();
        let permit = ctx
            .authorize_with_intent(&tools, &call, None, |b| events.push(b))
            .await
            .unwrap();
        assert_eq!(events, if prompt { vec![true, false] } else { vec![] });
        ctx.validate(&call, &permit).unwrap();
        tools.execute_permitted(&call, ctx, &permit).await
    }

    #[tokio::test]
    async fn shared_edits_bind_approval_to_current_disk_even_when_auto_is_on() {
        let dir = project();
        let path = dir.join("shared.txt");
        let a = context(&dir, "first");
        let mut b = context(&dir, "second");
        let tools = ToolRegistry::builtin();
        let call = write("second");
        let pending = b
            .authorize_with_intent(&tools, &call, None, |_| panic!("unexpected gate"))
            .await
            .unwrap();
        assert!(!edit(&a, "first", false).await.is_error);
        let stale = tools.execute_permitted(&call, &b, &pending).await;
        assert!(stale.is_error && stale.text.contains("Shared file conflict"));
        assert_eq!(fs::read_to_string(&path).unwrap(), "first");

        b.permission.set_auto(true);
        b.approver = Arc::new(Gate(false));
        assert!(b
            .authorize_with_intent(&tools, &call, None, |_| {})
            .await
            .is_err());
        b.approver = Arc::new(Gate(true));
        let pending = b
            .authorize_with_intent(&tools, &call, None, |_| {})
            .await
            .unwrap();
        fs::write(&path, "manual").unwrap();
        let stale = tools.execute_permitted(&call, &b, &pending).await;
        assert!(stale.is_error);
        assert_eq!(fs::read_to_string(&path).unwrap(), "manual");
        assert!(!edit(&b, "second", true).await.is_error);
        assert_eq!(fs::read_to_string(&path).unwrap(), "second");
        let cp = b.checkpointing.as_deref().unwrap();
        let receipt = cp
            .task_changes(cp.current_epoch().unwrap())
            .unwrap()
            .unwrap();
        cp.undo_task_changes(&receipt).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "manual");
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn slow_earlier_epoch_cannot_be_undone_by_a_faster_task_or_shell_scan() {
        let dir = project();
        let a = context(&dir, "slow");
        let b = context(&dir, "fast");
        let scan = super::super::shell::Scan::capture(&dir).unwrap();
        assert!(!edit(&b, "fast", false).await.is_error);
        let cp = b.checkpointing.as_deref().unwrap();
        let receipt = cp
            .task_changes(cp.current_epoch().unwrap())
            .unwrap()
            .unwrap();
        let preview = cp.preview_current(1).unwrap();
        assert!(!edit(&a, "slow", true).await.is_error);
        assert!(cp.apply_undo(&preview).is_err());
        assert!(cp.preview_current(1).is_err());
        assert!(cp.undo_task_changes(&receipt).is_err());
        assert!(scan.finish(cp).contains("concurrent change"));
        assert_eq!(fs::read_to_string(dir.join("shared.txt")).unwrap(), "slow");
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn review_detects_other_writers_and_reserves_the_whole_batch() {
        let dir = project();
        let a = context(&dir, "first");
        let b = context(&dir, "review");
        let path = dir.join("shared.txt");
        let tools = ToolRegistry::builtin();
        b.permission.set(PermissionMode::Review);
        assert!(!edit(&a, "A", false).await.is_error);
        assert!(!tools.execute(&write("B"), &b).await.is_error);
        let changes = b.staged.as_ref().unwrap().take();
        assert!(changes[0].shared_conflict);
        let verdict = ReviewOutcome::accept_all(&changes);
        let guard = Reservation::take([path.as_path()]).unwrap();
        assert!(apply_reviewed(&changes, &verdict, b.checkpointing.as_deref())[0].is_err());
        drop(guard);
        assert_eq!(fs::read_to_string(&path).unwrap(), "A");
        assert!(apply_reviewed(&changes, &verdict, b.checkpointing.as_deref())[0].is_ok());
        assert_eq!(fs::read_to_string(&path).unwrap(), "B");
        assert!(!edit(&a, "A2", true).await.is_error);
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn reads_detect_manual_edits_and_independent_projects_do_not_collide() {
        let dir = project();
        let other = project();
        let a = context(&dir, "first");
        let b = context(&other, "second");
        let tools = ToolRegistry::builtin();
        let read = ToolCall {
            id: "r".into(),
            name: "read_file".into(),
            arguments: json!({"path":"shared.txt"}),
        };
        assert!(!tools.execute(&read, &a).await.is_error);
        fs::write(dir.join("shared.txt"), "hand edit").unwrap();
        assert!(!edit(&a, "one", true).await.is_error);
        assert!(!edit(&b, "two", false).await.is_error);
        assert_eq!(fs::read_to_string(dir.join("shared.txt")).unwrap(), "one");
        assert_eq!(fs::read_to_string(other.join("shared.txt")).unwrap(), "two");
        fs::remove_dir_all(dir).unwrap();
        fs::remove_dir_all(other).unwrap();
    }
}
