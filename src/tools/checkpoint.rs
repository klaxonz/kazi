//! Write-ahead file checkpoints: every file a write tool is about to touch is
//! copied aside first, grouped per task run ("epoch"). `/undo` restores the
//! newest epoch — an edit-safety net for agent-driven changes.
//!
//! Layout (under the platform data dir, `kazi/checkpoints/`):
//! ```text
//! <root>/<epoch>/manifest.jsonl   one JSON entry per snapshot, append order
//! <root>/<epoch>/meta.json        what the task was + conversation boundary
//! <root>/<epoch>/files/<idx>      the pre-write copy of each file
//! ```
//! Entries record `existed: false` for to-be-created files, so undo deletes
//! them. Undo replays entries in reverse (last snapshot wins per file) and is
//! best-effort per file: one failure does not abort the rest. A replayed epoch
//! gets a `.undone` marker, so `/undo` can never apply the same backup twice
//! over whatever the user edited in between.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

/// How many epochs to keep on disk.
const KEEP_EPOCHS: usize = 20;

/// Marker file inside a replayed epoch dir.
const UNDONE_MARKER: &str = ".undone";
/// Per-epoch metadata written when the task opened (`/rewind` reads it).
const META_FILE: &str = "meta.json";

#[derive(Debug, Serialize, Deserialize)]
struct Entry {
    /// Absolute path that was (about to be) written.
    path: PathBuf,
    /// Copy of the original content, relative to the epoch dir. `None` when
    /// the file did not exist yet.
    backup: Option<PathBuf>,
    existed: bool,
}

/// What one epoch belongs to, written to `meta.json` when the task opened.
/// `/rewind` trusts it twice over: only epochs of THIS conversation (session
/// name + launch id) may cut the history back, and the recorded boundary
/// stays translatable even after later context trims shifted the indexes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EpochMeta {
    /// The task that opened this epoch (first line, capped).
    pub task: String,
    /// Conversation length BEFORE the task's user message — `/rewind` cuts
    /// the history back to here.
    pub boundary: usize,
    /// [`crate::agent::context::History::head_dropped`] when the epoch
    /// opened: trims since then shift the index space, so the cut
    /// subtracts the delta.
    pub head_dropped: usize,
    /// Unix seconds when the epoch opened.
    pub time: u64,
    /// Session name the task ran in (`None` outside the TUI, where no
    /// conversation backs the epochs).
    pub session: Option<String>,
    /// Per-launch id. Epochs from an earlier process may share the session
    /// name (restart + `/resume`), but their boundaries live in that
    /// process's index space — a cut by them is refused, never guessed.
    pub launch: u64,
}

/// Paths a replay touched, split by what happened to them.
#[derive(Debug, Default)]
pub struct Undone {
    /// Files whose pre-write content was put back.
    pub restored: Vec<PathBuf>,
    /// Files that did not exist before the task and were deleted again.
    pub removed: Vec<PathBuf>,
    /// Files that could not be touched (locked, missing, permissions).
    pub failed: Vec<PathBuf>,
}

/// What `/undo` found for the newest checkpoint.
#[derive(Debug)]
pub enum UndoOutcome {
    /// No checkpointed task exists yet.
    Nothing,
    /// The newest checkpoint was already replayed before.
    AlreadyUndone,
    /// A checkpoint was replayed; [`Undone`] says what happened per file.
    Replayed(Undone),
}

/// Low-level store: epoch allocation, snapshots, undo.
pub struct Checkpoints {
    root: PathBuf,
    /// Held across snapshot index allocation + manifest append: parallel tool
    /// calls in one round used to read the same line count and claim the same
    /// `files/<idx>` slot, so `/undo` restored one file's bytes into another.
    write_lock: Mutex<()>,
}

impl Checkpoints {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            write_lock: Mutex::new(()),
        }
    }

    /// Allocate the next epoch (`max-on-disk + 1`) and prune old ones.
    pub fn begin_epoch(&self) -> u64 {
        let n = self.latest_epoch().unwrap_or(0) + 1;
        let _ = std::fs::create_dir_all(self.root.join(n.to_string()));
        self.prune();
        n
    }

    /// Highest epoch present on disk, if any.
    pub fn latest_epoch(&self) -> Option<u64> {
        let mut best: Option<u64> = None;
        for e in std::fs::read_dir(&self.root).ok()?.flatten() {
            if let Ok(n) = e.file_name().to_string_lossy().parse::<u64>() {
                best = Some(best.map_or(n, |b: u64| b.max(n)));
            }
        }
        best
    }

    fn epoch_dir(&self, epoch: u64) -> PathBuf {
        self.root.join(epoch.to_string())
    }

    /// Copy `path` aside before it is modified. Best-effort: failures are
    /// swallowed (an un-undoable write is worse than no safety net, but must
    /// never block the write itself).
    pub fn snapshot(&self, epoch: u64, path: &Path) {
        let _serialized = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let dir = self.epoch_dir(epoch);
        let files = dir.join("files");
        if std::fs::create_dir_all(&files).is_err() {
            return;
        }
        let manifest = dir.join("manifest.jsonl");
        let idx = std::fs::read_to_string(&manifest)
            .map(|s| s.lines().count())
            .unwrap_or(0);

        let (backup, existed) = if path.exists() {
            let rel = PathBuf::from("files").join(idx.to_string());
            if std::fs::copy(path, dir.join(&rel)).is_err() {
                return;
            }
            (Some(rel), true)
        } else {
            (None, false)
        };

        let entry = Entry {
            path: path.to_path_buf(),
            backup,
            existed,
        };
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&manifest)
        {
            let _ = writeln!(f, "{}", serde_json::to_string(&entry).unwrap_or_default());
        }
    }

    /// Epochs that still have something to replay, newest first. An epoch
    /// already replayed is skipped: replaying it again would put its pre-write
    /// bytes back over whatever happened since.
    pub fn pending_epochs(&self) -> Vec<u64> {
        let Ok(entries) = std::fs::read_dir(&self.root) else {
            return Vec::new();
        };
        let mut epochs: Vec<u64> = entries
            .flatten()
            .filter_map(|e| e.file_name().to_string_lossy().parse::<u64>().ok())
            .filter(|n| !self.epoch_dir(*n).join(UNDONE_MARKER).exists())
            .collect();
        epochs.sort_unstable_by(|a, b| b.cmp(a));
        epochs
    }

    /// Replay the newest `tasks` pending epochs, newest first. Replaying
    /// epoch k, then k-1, … restores the state *before* the oldest one: each
    /// manifest holds what a file looked like before that task wrote to it, so
    /// "go back three tasks" is exactly three replays in order.
    pub fn rewind(&self, tasks: usize) -> std::io::Result<Vec<(u64, Undone)>> {
        let mut replayed = Vec::new();
        for epoch in self.pending_epochs().into_iter().take(tasks.max(1)) {
            let undone = self.undo(epoch)?;
            if undone.failed.is_empty() {
                let _ = std::fs::write(self.epoch_dir(epoch).join(UNDONE_MARKER), b"");
            }
            replayed.push((epoch, undone));
        }
        Ok(replayed)
    }

    /// `/rewind`: replay the newest `tasks` pending epochs whose recorded
    /// meta belongs to THIS conversation (session + launch), newest first,
    /// and hand each epoch's meta back so the caller can cut its history to
    /// the oldest boundary. Epochs of another conversation — or recorded
    /// before meta existed — are skipped: replaying them would be fine for
    /// the disk, but cutting by their boundary would corrupt this window's
    /// history, so they stay reachable through `/undo` instead.
    pub fn rewind_conversation(
        &self,
        tasks: usize,
        session: Option<&str>,
        launch: u64,
    ) -> std::io::Result<Vec<(u64, EpochMeta, Undone)>> {
        let mut replayed = Vec::new();
        for epoch in self.pending_epochs() {
            if replayed.len() >= tasks.max(1) {
                break;
            }
            let Some(meta) = self.epoch_meta(epoch) else {
                continue;
            };
            if meta.session.as_deref() != session || meta.launch != launch {
                continue;
            }
            let undone = self.undo(epoch)?;
            if undone.failed.is_empty() {
                let _ = std::fs::write(self.epoch_dir(epoch).join(UNDONE_MARKER), b"");
            }
            replayed.push((epoch, meta, undone));
        }
        Ok(replayed)
    }

    /// Record what an epoch belongs to. Best-effort, like every other write
    /// here: a missing meta only costs `/rewind` that epoch, never the
    /// checkpoint itself.
    pub fn write_meta(&self, epoch: u64, meta: &EpochMeta) {
        let json = serde_json::to_string(meta).unwrap_or_default();
        let _ = std::fs::write(self.epoch_dir(epoch).join(META_FILE), json);
    }

    /// The meta a task recorded when its epoch opened, if any.
    pub fn epoch_meta(&self, epoch: u64) -> Option<EpochMeta> {
        let text = std::fs::read_to_string(self.epoch_dir(epoch).join(META_FILE)).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// Restore the newest epoch unless it was already replayed. An epoch with
    /// failures stays replayable so a locked file can be retried.
    pub fn undo_latest(&self) -> std::io::Result<UndoOutcome> {
        let Some(epoch) = self.latest_epoch() else {
            return Ok(UndoOutcome::Nothing);
        };
        if self.epoch_dir(epoch).join(UNDONE_MARKER).exists() {
            return Ok(UndoOutcome::AlreadyUndone);
        }
        let undone = self.undo(epoch)?;
        if undone.failed.is_empty() {
            let _ = std::fs::write(self.epoch_dir(epoch).join(UNDONE_MARKER), b"");
        }
        Ok(UndoOutcome::Replayed(undone))
    }

    /// Replay one epoch: entries last-first so the newest snapshot of a
    /// repeatedly-written file wins. Best-effort per file — a failure lands in
    /// [`Undone::failed`] and does not abort the rest. An epoch whose manifest
    /// is absent means the task changed nothing (the dir is created up front).
    pub fn undo(&self, epoch: u64) -> std::io::Result<Undone> {
        let dir = self.epoch_dir(epoch);
        let manifest = dir.join("manifest.jsonl");
        let text = match std::fs::read_to_string(&manifest) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e),
        };
        let entries: Vec<Entry> = text
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect();

        let mut done = Undone::default();
        for entry in entries.iter().rev() {
            match (&entry.backup, entry.existed) {
                (Some(rel), true) => match std::fs::copy(dir.join(rel), &entry.path) {
                    Ok(_) => done.restored.push(entry.path.clone()),
                    Err(_) => done.failed.push(entry.path.clone()),
                },
                (None, false) => {
                    if !entry.path.exists() || std::fs::remove_file(&entry.path).is_ok() {
                        done.removed.push(entry.path.clone());
                    } else {
                        done.failed.push(entry.path.clone());
                    }
                }
                (Some(_), false) => {} // inconsistent manifest: skip
                (None, true) => done.failed.push(entry.path.clone()),
            }
        }
        Ok(done)
    }

    fn prune(&self) {
        let Ok(entries) = std::fs::read_dir(&self.root) else {
            return;
        };
        let mut epochs: Vec<(u64, PathBuf)> = entries
            .flatten()
            .filter_map(|e| {
                e.file_name()
                    .to_string_lossy()
                    .parse::<u64>()
                    .ok()
                    .map(|n| (n, e.path()))
            })
            .collect();
        if epochs.len() <= KEEP_EPOCHS {
            return;
        }
        epochs.sort_by_key(|(n, _)| *n);
        for (_, path) in epochs.iter().take(epochs.len() - KEEP_EPOCHS) {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

/// Task-scoped handle held by [`super::ToolCtx`]: remembers which epoch the
/// current run is writing into, so tools can snapshot without arguments.
pub struct Checkpointing {
    store: Checkpoints,
    epoch: Mutex<Option<u64>>,
    /// Session name (the TUI's autosave key) stamped into every epoch's
    /// meta, so `/rewind` only replays epochs whose history lives in THIS
    /// conversation window. `None` outside the TUI.
    session: Mutex<Option<String>>,
    /// Per-launch id: unique per `Checkpointing` instance, so an epoch from
    /// an earlier process (restart + `/resume`) is never mistaken for this
    /// window's. The agent's ctx clone keeps one handle across rebuilds.
    launch: u64,
}

impl Checkpointing {
    pub fn new(root: PathBuf) -> Self {
        Self {
            store: Checkpoints::new(root),
            epoch: Mutex::new(None),
            session: Mutex::new(None),
            launch: fresh_launch_id(),
        }
    }

    /// Stamp every future epoch of this handle with the conversation's
    /// autosave name. The TUI calls this at startup and whenever the name
    /// changes (`/new`, `/rename`, `/resume`).
    pub fn identify(&self, session: &str) {
        *self.session.lock().unwrap_or_else(|e| e.into_inner()) = Some(session.to_string());
    }

    fn session_label(&self) -> Option<String> {
        self.session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Open a new epoch for the task about to run, recording what the task
    /// was and where the conversation stood — `/undo` keeps working without
    /// it, `/rewind` needs it.
    pub fn open_task_epoch(&self, task: &str, boundary: usize, head_dropped: usize) -> u64 {
        let n = self.begin_epoch();
        self.store.write_meta(
            n,
            &EpochMeta {
                task: task.to_string(),
                boundary,
                head_dropped,
                time: now_secs(),
                session: self.session_label(),
                launch: self.launch,
            },
        );
        n
    }

    /// Open a new epoch with no conversation facts (tests, bare library use).
    pub fn begin_epoch(&self) -> u64 {
        let n = self.store.begin_epoch();
        *self.epoch.lock().unwrap_or_else(|e| e.into_inner()) = Some(n);
        n
    }

    /// Snapshot a path into the current epoch (no-op outside a run).
    pub fn snapshot(&self, path: &Path) {
        let epoch = *self.epoch.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(epoch) = epoch {
            self.store.snapshot(epoch, path);
        }
    }

    /// The epoch the current task is writing into, for UI labels.
    pub fn current_epoch(&self) -> Option<u64> {
        *self.epoch.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What a finished epoch's task recorded, if anything (0.28+ epochs).
    pub fn epoch_meta(&self, epoch: u64) -> Option<EpochMeta> {
        self.store.epoch_meta(epoch)
    }

    /// `/undo`: restore the newest epoch.
    pub fn undo_latest(&self) -> std::io::Result<UndoOutcome> {
        self.store.undo_latest()
    }

    /// `/undo n`: replay the newest `tasks` pending epochs.
    pub fn rewind(&self, tasks: usize) -> std::io::Result<Vec<(u64, Undone)>> {
        self.store.rewind(tasks)
    }

    /// `/rewind n`: replay the newest `tasks` pending epochs of THIS
    /// conversation, meta included.
    pub fn rewind_conversation(
        &self,
        tasks: usize,
    ) -> std::io::Result<Vec<(u64, EpochMeta, Undone)>> {
        self.store
            .rewind_conversation(tasks, self.session_label().as_deref(), self.launch)
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Unique per instance, roughly time-ordered: two `Checkpointing`s built in
/// the same process (a second window, a test's foreign handle) never share
/// one.
fn fresh_launch_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let base = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    base.wrapping_add(SEQ.fetch_add(1, Ordering::Relaxed))
}

/// Read a file as text for staging: refuses binaries and oversized files the
/// same way the edit tools do, and treats "missing" as an empty base.
pub fn read_text_lossy(path: &Path) -> Option<String> {
    const READ_CAP: u64 = 4 * 1024 * 1024;
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > READ_CAP {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.iter().take(8192).any(|b| *b == 0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// One planned file change parked in review mode.
#[derive(Debug, Clone)]
pub struct StagedChange {
    /// Tool that planned the change (`write_file` / `apply_patch`).
    pub tool: String,
    /// Absolute path the change targets.
    pub path: PathBuf,
    /// Content before the change (`None` = the file does not exist yet).
    pub before: Option<String>,
    /// Content as it will be written when accepted.
    pub after: String,
}

impl StagedChange {
    /// Displayed path: relative to `cwd` when it lives underneath it.
    pub fn display_path(&self, cwd: &Path) -> String {
        self.path
            .strip_prefix(cwd)
            .unwrap_or(&self.path)
            .display()
            .to_string()
    }

    /// Unified diff of the planned change (no change → `None`).
    pub fn diff(&self, cwd: &Path) -> Option<crate::diff::UnifiedDiff> {
        crate::diff::unified(
            self.before.as_deref().unwrap_or(""),
            &self.after,
            &self.display_path(cwd),
            3,
        )
    }

    /// `+added` / `-removed` counts, computed from the diff.
    pub fn counts(&self, cwd: &Path) -> (usize, usize) {
        self.diff(cwd)
            .map(|d| (d.added, d.removed))
            .unwrap_or((0, 0))
    }
}

/// Review-mode staging area: write tools park their planned content here
/// instead of touching the disk, and the engine turns the batch into a
/// changeset the user accepts or rejects file by file.
///
/// One entry per path (a later change to the same file replaces the earlier
/// one and `apply_patch` patches the *staged* text, not the stale disk copy),
/// in first-touch order so the review list matches the model's plan.
#[derive(Default)]
pub struct Staging {
    pending: Mutex<Vec<StagedChange>>,
}

impl Staging {
    pub fn new() -> Self {
        Self::default()
    }

    /// Current staged content for `path`, if any — what a follow-up patch in
    /// the same round must edit against.
    pub fn pending_text(&self, path: &Path) -> Option<String> {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|c| c.path == path)
            .map(|c| c.after.clone())
    }

    /// Park one change; replaces an earlier pending change for the same path
    /// while keeping the original position.
    pub fn stage(&self, change: StagedChange) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        match pending.iter_mut().find(|c| c.path == change.path) {
            Some(existing) => {
                // keep the ORIGINAL `before` so the diff stays truthful
                existing.tool = change.tool;
                existing.after = change.after;
            }
            None => pending.push(change),
        }
    }

    pub fn len(&self) -> usize {
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Drain everything staged so far (the engine owns the verdict).
    pub fn take(&self) -> Vec<StagedChange> {
        std::mem::take(&mut *self.pending.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tempdir(name: &str) -> PathBuf {
        let id = std::process::id() as u64
            + std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos() as u64;
        let d = std::env::temp_dir().join(format!("kazi-ckpt-{name}-{id}"));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn undo_restores_modified_files() {
        let root = tempdir("restore");
        let cp = Checkpointing::new(root.join("store"));
        let file = root.join("note.txt");
        std::fs::write(&file, "original").unwrap();

        let _epoch = cp.begin_epoch();
        cp.snapshot(&file);
        std::fs::write(&file, "changed by the agent").unwrap();

        let UndoOutcome::Replayed(done) = cp.undo_latest().unwrap() else {
            panic!("epoch exists");
        };
        assert_eq!(done.restored, vec![file.clone()]);
        assert!(done.failed.is_empty());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "original");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn undo_deletes_files_that_did_not_exist() {
        let root = tempdir("delete");
        let cp = Checkpointing::new(root.join("store"));
        let file = root.join("brand-new.txt");

        let _epoch = cp.begin_epoch();
        cp.snapshot(&file); // records existed: false
        std::fs::write(&file, "created").unwrap();
        assert!(file.exists());

        let UndoOutcome::Replayed(done) = cp.undo_latest().unwrap() else {
            panic!("epoch exists");
        };
        assert_eq!(done.removed, vec![file.clone()]);
        assert!(!file.exists(), "undo must remove created files");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn snapshots_are_scoped_per_epoch_and_latest_wins() {
        let root = tempdir("scoped");
        let cp = Checkpointing::new(root.join("store"));
        let file = root.join("f.txt");

        std::fs::write(&file, "v1").unwrap();
        let _e1 = cp.begin_epoch();
        cp.snapshot(&file);
        std::fs::write(&file, "v2").unwrap();

        let _e2 = cp.begin_epoch();
        cp.snapshot(&file);
        std::fs::write(&file, "v3").unwrap();

        // undo only touches the newest epoch → back to v2
        let UndoOutcome::Replayed(done) = cp.undo_latest().unwrap() else {
            panic!("epoch exists");
        };
        assert_eq!(done.restored.len(), 1);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "v2");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rewind_replays_several_epochs_newest_first() {
        let root = tempdir("rewind");
        let cp = Checkpointing::new(root.join("store"));
        let file = root.join("f.txt");

        std::fs::write(&file, "v1").unwrap();
        let _e1 = cp.begin_epoch();
        cp.snapshot(&file);
        std::fs::write(&file, "v2").unwrap();
        let _e2 = cp.begin_epoch();
        cp.snapshot(&file);
        std::fs::write(&file, "v3").unwrap();
        let _e3 = cp.begin_epoch();
        cp.snapshot(&file);
        std::fs::write(&file, "v4").unwrap();

        // two tasks back: replay 3 (→v3), then 2 (→v2)
        let replayed = cp.rewind(2).unwrap();
        assert_eq!(replayed.len(), 2);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "v2");
        // replayed epochs are spent: a further step goes to the oldest
        let replayed = cp.rewind(1).unwrap();
        assert_eq!(replayed.len(), 1);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "v1");
        assert!(cp.rewind(1).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rewind_skips_an_epoch_already_undone() {
        let root = tempdir("rewind-skip");
        let cp = Checkpointing::new(root.join("store"));
        let file = root.join("f.txt");
        std::fs::write(&file, "one").unwrap();
        let _e1 = cp.begin_epoch();
        cp.snapshot(&file);
        std::fs::write(&file, "two").unwrap();
        let _e2 = cp.begin_epoch();
        cp.snapshot(&file);
        std::fs::write(&file, "three").unwrap();

        // /undo handled the newest task; the next step must reach past it
        assert!(matches!(
            cp.undo_latest().unwrap(),
            UndoOutcome::Replayed(_)
        ));
        let replayed = cp.rewind(1).unwrap();
        assert_eq!(replayed.len(), 1);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "one");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn undo_without_epochs_is_nothing() {
        let root = tempdir("empty");
        let cp = Checkpointing::new(root.join("store"));
        assert!(matches!(cp.undo_latest().unwrap(), UndoOutcome::Nothing));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_second_undo_never_replays_the_same_epoch() {
        let root = tempdir("twice");
        let cp = Checkpointing::new(root.join("store"));
        let file = root.join("f.txt");
        std::fs::write(&file, "v1").unwrap();

        let _epoch = cp.begin_epoch();
        cp.snapshot(&file);
        std::fs::write(&file, "agent edit").unwrap();

        assert!(matches!(
            cp.undo_latest().unwrap(),
            UndoOutcome::Replayed(_)
        ));
        // the user fixes things by hand; a repeated /undo must not clobber that
        std::fs::write(&file, "hand-fixed").unwrap();
        assert!(matches!(
            cp.undo_latest().unwrap(),
            UndoOutcome::AlreadyUndone
        ));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "hand-fixed");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn undo_after_a_task_that_changed_nothing_is_empty_not_an_error() {
        let root = tempdir("nochanges");
        let cp = Checkpointing::new(root.join("store"));
        let _epoch = cp.begin_epoch(); // dir created up front, nothing snapshotted

        let UndoOutcome::Replayed(done) = cp.undo_latest().unwrap() else {
            panic!("epoch exists");
        };
        assert_eq!(
            done.restored.len() + done.removed.len() + done.failed.len(),
            0
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Parallel tool calls in one round snapshot concurrently: every file must
    /// get its own backup slot, or undo restores one file's bytes into another.
    #[test]
    fn parallel_snapshots_keep_distinct_backups() {
        let root = tempdir("parallel");
        let cp = std::sync::Arc::new(Checkpointing::new(root.join("store")));
        let _epoch = cp.begin_epoch();
        let files: Vec<PathBuf> = (0..8).map(|i| root.join(format!("f{i}.txt"))).collect();
        for (i, f) in files.iter().enumerate() {
            std::fs::write(f, format!("v{i}")).unwrap();
        }

        let handles: Vec<_> = files
            .iter()
            .cloned()
            .map(|f| {
                let cp = cp.clone();
                std::thread::spawn(move || cp.snapshot(&f))
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        for f in &files {
            std::fs::write(f, "clobbered").unwrap();
        }

        let UndoOutcome::Replayed(done) = cp.undo_latest().unwrap() else {
            panic!("epoch exists");
        };
        assert_eq!(done.restored.len(), files.len(), "one backup per file");
        for (i, f) in files.iter().enumerate() {
            assert_eq!(
                std::fs::read_to_string(f).unwrap(),
                format!("v{i}"),
                "file {i} must restore from its own backup"
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn open_task_epoch_records_what_the_task_was() {
        let root = tempdir("meta");
        let cp = Checkpointing::new(root.join("store"));
        cp.identify("fix-flaky-test");

        let epoch = cp.open_task_epoch("fix the flaky test", 12, 3);
        let meta = cp.epoch_meta(epoch).expect("meta written");
        assert_eq!(meta.task, "fix the flaky test");
        assert_eq!(meta.boundary, 12);
        assert_eq!(meta.head_dropped, 3);
        assert_eq!(meta.session.as_deref(), Some("fix-flaky-test"));
        assert_eq!(meta.launch, cp.launch);
        assert!(meta.time > 0);

        // a bare begin_epoch still opens a usable (meta-less) epoch
        let bare = cp.begin_epoch();
        assert_eq!(cp.current_epoch(), Some(bare));
        assert!(cp.epoch_meta(bare).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rewind_conversation_replays_only_this_conversation() {
        let root = tempdir("rewind-conv");
        let store = root.join("store");
        let mine = Checkpointing::new(store.clone());
        mine.identify("mine");
        let foreign = Checkpointing::new(store.clone()); // same disk, other launch
        foreign.identify("mine"); // same name even: a restart + /resume

        let file = root.join("f.txt");
        std::fs::write(&file, "v1").unwrap();
        mine.open_task_epoch("task one", 0, 0);
        mine.snapshot(&file);
        std::fs::write(&file, "v2").unwrap();
        foreign.begin_epoch();
        foreign.snapshot(&file);
        std::fs::write(&file, "foreign edit").unwrap();
        mine.open_task_epoch("task two", 5, 1);
        mine.snapshot(&file);
        std::fs::write(&file, "v3").unwrap();

        // one step back in THIS conversation: task two only, never the
        // foreign epoch wedged between them
        let replayed = mine.rewind_conversation(1).unwrap();
        assert_eq!(replayed.len(), 1);
        assert_eq!(replayed[0].1.task, "task two");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "foreign edit");

        // the next step is the oldest own task; past it, nothing is left
        let replayed = mine.rewind_conversation(5).unwrap();
        assert_eq!(replayed.len(), 1);
        assert_eq!(replayed[0].1.task, "task one");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "v1");
        assert!(mine.rewind_conversation(1).unwrap().is_empty());
        // /undo still reaches the foreign epoch: it is global by design,
        // and replaying it puts ITS pre-write state back ("v2")
        assert_eq!(foreign.rewind(1).unwrap().len(), 1);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "v2");
        let _ = std::fs::remove_dir_all(&root);
    }
}
