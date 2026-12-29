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
//! them. Undo replays entries in reverse to restore the first snapshot
//! per file and is best-effort per file: one failure does not abort the rest.
//! A replayed epoch gets an `.undone` marker so `/undo` cannot apply the
//! same backup again over changes the user made in between.

use std::collections::{hash_map::DefaultHasher, HashSet};
use std::hash::Hasher;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

/// How many epochs to keep on disk.
const KEEP_EPOCHS: usize = 20;

/// Marker file inside a replayed epoch dir.
const UNDONE_MARKER: &str = ".undone";
/// Per-epoch metadata written when the task opened (`/rewind` reads it).
const META_FILE: &str = "meta.json";
/// The same per-file text budget used by the tool diff viewer.
const MAX_DIFF_BYTES: u64 = 4 * 1024 * 1024;
/// Receipts can stay in the transcript, so share a smaller cap across files.
const MAX_RECEIPT_TEXT_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    /// Absolute path that was (about to be) written.
    path: PathBuf,
    /// Copy of the original content, relative to the epoch dir. `None` when
    /// the file did not exist yet.
    backup: Option<PathBuf>,
    existed: bool,
    /// Resolved parent plus file name when the snapshot is of a regular
    /// file or a missing path. Receipt undo requires it to still resolve here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    receipt_path: Option<PathBuf>,
}

impl Entry {
    fn target(&self) -> &Path {
        self.receipt_path.as_deref().unwrap_or(&self.path)
    }
}

/// What one epoch belongs to, written to `meta.json` when the task opened.
/// `/rewind` trusts it twice over: only epochs of THIS conversation (session
/// name + launch id) may cut the history back, and the recorded boundary
/// stays translatable even after later context trims shifted the indexes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

mod undo;

/// Read-only selection for file-only undo. The private fields bind this
/// confirmation to its original handle, session and complete file states.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UndoPreview {
    pub epochs: Vec<UndoEpoch>,
    selection: undo::Selection,
    session: Option<String>,
    launch: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UndoEpoch {
    pub epoch: u64,
    pub meta: Option<EpochMeta>,
    pub same_launch: bool,
    pub same_session: bool,
    pub paths: Vec<PathBuf>,
    pub diffs: Vec<String>,
    entries: Vec<Entry>,
    files: Vec<undo::FileCheck>,
}

impl UndoEpoch {
    /// Whether the corresponding path was absent before this task.
    pub(crate) fn removes(&self, index: usize) -> bool {
        self.entries.get(index).is_some_and(|entry| !entry.existed)
    }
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

/// The net checkpointed changes captured when one task finished. Text is
/// frozen with the receipt so a later edit cannot change the diff it shows.
#[derive(Debug, Serialize, Deserialize)]
pub struct TaskChanges {
    pub epoch: u64,
    pub files: Vec<TaskFileChange>,
    #[serde(skip)]
    launch: u64,
}

impl TaskChanges {
    pub(crate) fn historical(&self) -> bool {
        self.launch == 0
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TaskFileChange {
    pub path: PathBuf,
    #[serde(skip)]
    target: Option<PathBuf>,
    #[serde(skip)]
    backup: Option<PathBuf>,
    before: FileState,
    after: FileState,
    diff: TaskDiff,
    /// Derived from the frozen text once, even across repeated TUI reflows.
    #[serde(skip)]
    counts: std::sync::OnceLock<(usize, usize)>,
}

#[derive(Debug, Serialize, Deserialize)]
enum TaskDiff {
    Text(String, String),
    Metadata(std::borrow::Cow<'static, str>),
}

impl TaskFileChange {
    pub(crate) fn line_counts(&self) -> Option<(usize, usize)> {
        let TaskDiff::Text(old, new) = &self.diff else {
            return None;
        };
        Some(*self.counts.get_or_init(|| {
            crate::diff::unified(old, new, &self.path.to_string_lossy(), 3)
                .map(|diff| (diff.added, diff.removed))
                .unwrap_or_default()
        }))
    }

    pub fn unified_diff(&self) -> String {
        let path = self.path.to_string_lossy();
        let old_path = if self.before == FileState::Missing {
            "/dev/null"
        } else {
            &path
        };
        let new_path = if self.after == FileState::Missing {
            "/dev/null"
        } else {
            &path
        };
        let mut out = format!("--- {old_path}\n+++ {new_path}\n");
        match &self.diff {
            TaskDiff::Text(old, new) => {
                if let Some(diff) = crate::diff::unified(old, new, &path, 3) {
                    let _ = self.counts.set((diff.added, diff.removed));
                    if diff.text.is_empty() {
                        out.push_str("Line endings changed.\n");
                    } else {
                        out.push_str(&diff.text);
                        out.push('\n');
                    }
                } else if self.before == FileState::Missing {
                    out.push_str("Empty file added.\n");
                } else if self.after == FileState::Missing {
                    out.push_str("Empty file removed.\n");
                }
            }
            TaskDiff::Metadata(reason) => out.push_str(&format!(
                "{reason} ({} → {}).\n",
                self.before.description(),
                self.after.description()
            )),
        }
        if let (FileState::File { mode: before, .. }, FileState::File { mode: after, .. }) =
            (&self.before, &self.after)
        {
            if before != after {
                out.push_str("File permissions changed.\n");
            }
        }
        if out.len() > MAX_DIFF_BYTES as usize {
            const TRUNCATED: &str = "\n[Diff truncated]\n";
            let limit = MAX_DIFF_BYTES as usize - TRUNCATED.len();
            let end = out.as_bytes()[..limit]
                .iter()
                .rposition(|&b| b == b'\n')
                .unwrap_or(0);
            out.truncate(end);
            out.push_str(TRUNCATED);
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum FileState {
    Missing,
    File { len: u64, mode: u32, digest: u64 },
    Other(std::borrow::Cow<'static, str>),
}

impl FileState {
    fn len(&self) -> u64 {
        match self {
            Self::File { len, .. } => *len,
            _ => 0,
        }
    }

    fn description(&self) -> String {
        match self {
            Self::Missing => "absent".into(),
            Self::File { len, .. } => format!("{len} bytes"),
            Self::Other(kind) => kind.to_string(),
        }
    }
}

/// Low-level store: epoch allocation, snapshots, undo.
pub struct Checkpoints {
    root: PathBuf,
    /// Held across snapshot index allocation + manifest append: parallel tool
    /// calls in one round used to read the same line count and claim the same
    /// `files/<idx>` slot, so `/undo` restored one file's bytes into another.
    write_lock: Mutex<()>,
    // Detached chat turns remain valid global file checkpoints. Old launches
    // are already excluded from conversation rewinds by their launch ID.
    detached: Mutex<HashSet<u64>>,
}

impl Checkpoints {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            write_lock: Mutex::new(()),
            detached: Mutex::new(HashSet::new()),
        }
    }

    /// Allocate the next epoch (`max-on-disk + 1`) and prune old ones.
    pub fn begin_epoch(&self) -> u64 {
        let _serialized = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut n = self.latest_epoch().unwrap_or(0) + 1;
        let _ = std::fs::create_dir_all(&self.root);
        // Two windows share this store. Claim the directory atomically so
        // their manifests and conversation metadata cannot share a number.
        while let Err(e) = std::fs::create_dir(self.epoch_dir(n)) {
            if e.kind() != io::ErrorKind::AlreadyExists {
                break;
            }
            n += 1;
        }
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

        let receipt_path = match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.is_file() => resolved_file_path(path),
            Err(e) if e.kind() == io::ErrorKind::NotFound => resolved_file_path(path),
            _ => None,
        }
        .filter(|path| path.to_str().is_some());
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
            receipt_path,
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
        let _serialized = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut replayed = Vec::new();
        for epoch in self.pending_epochs().into_iter().take(tasks.max(1)) {
            let undone = self.undo(epoch)?;
            if undone.failed.is_empty() {
                std::fs::write(self.epoch_dir(epoch).join(UNDONE_MARKER), b"")?;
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
        let _serialized = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let detached = self.detached.lock().unwrap_or_else(|e| e.into_inner());
        let selected: Vec<_> = self
            .pending_epochs()
            .into_iter()
            .filter(|epoch| !detached.contains(epoch))
            .filter_map(|epoch| self.epoch_meta(epoch).map(|meta| (epoch, meta)))
            .filter(|(_, meta)| meta.session.as_deref() == session && meta.launch == launch)
            .take(tasks.max(1))
            .collect();
        if !detached.is_empty() && !selected.is_empty() {
            let ids = selected.iter().map(|(id, _)| *id).collect::<Vec<_>>();
            self.protect_later_edits(&ids, Some(&detached))?;
        }
        let mut replayed = Vec::new();
        for (epoch, meta) in selected {
            let undone = self.undo(epoch)?;
            let failed = !undone.failed.is_empty();
            replayed.push((epoch, meta, undone));
            if failed {
                break;
            }
            std::fs::write(self.epoch_dir(epoch).join(UNDONE_MARKER), b"")?;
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
        let _serialized = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let Some(epoch) = self.latest_epoch() else {
            return Ok(UndoOutcome::Nothing);
        };
        if self.epoch_dir(epoch).join(UNDONE_MARKER).exists() {
            return Ok(UndoOutcome::AlreadyUndone);
        }
        let undone = self.undo(epoch)?;
        if undone.failed.is_empty() {
            std::fs::write(self.epoch_dir(epoch).join(UNDONE_MARKER), b"")?;
        }
        Ok(UndoOutcome::Replayed(undone))
    }

    /// Resolve the whole manifest before writing anything. Silently skipping
    /// a damaged line would mark a partially restored epoch as complete.
    pub fn undo(&self, epoch: u64) -> std::io::Result<Undone> {
        let entries = self.undo_entries(epoch)?;
        Ok(self.replay_entries(epoch, &entries))
    }

    fn undo_entries(&self, epoch: u64) -> io::Result<Vec<Entry>> {
        let mut entries = self.receipt_entries(epoch)?;
        // Intermediate snapshots of the same file are not undo targets.
        // The first snapshot holds its state before this task started.
        let mut seen = HashSet::new();
        entries.retain(|entry| seen.insert(entry.target().to_owned()));
        entries.reverse();
        Ok(entries)
    }

    fn replay_entries(&self, epoch: u64, entries: &[Entry]) -> Undone {
        let dir = self.epoch_dir(epoch);
        let mut done = Undone::default();
        for entry in entries {
            replay_file(
                &dir,
                &entry.path,
                entry.backup.as_deref(),
                entry.existed,
                &mut done,
            );
        }
        done
    }

    fn read_manifest(&self, epoch: u64) -> io::Result<String> {
        match std::fs::read_to_string(self.epoch_dir(epoch).join("manifest.jsonl")) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
            result => result,
        }
    }

    fn receipt_entries(&self, epoch: u64) -> io::Result<Vec<Entry>> {
        self.read_manifest(epoch)?
            .lines()
            .map(|line| serde_json::from_str(line).map_err(io::Error::other))
            .collect()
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

fn replay_file(dir: &Path, path: &Path, backup: Option<&Path>, existed: bool, done: &mut Undone) {
    match (backup, existed) {
        (Some(rel), true) => match std::fs::copy(dir.join(rel), path) {
            Ok(_) => done.restored.push(path.to_path_buf()),
            Err(_) => done.failed.push(path.to_path_buf()),
        },
        (None, false) => {
            if !path.exists() || std::fs::remove_file(path).is_ok() {
                done.removed.push(path.to_path_buf());
            } else {
                done.failed.push(path.to_path_buf());
            }
        }
        (Some(_), false) => {} // inconsistent manifest: skip
        (None, true) => done.failed.push(path.to_path_buf()),
    }
}

fn resolved_file_path(path: &Path) -> Option<PathBuf> {
    let parent = path.parent()?;
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    Some(parent.canonicalize().ok()?.join(path.file_name()?))
}

fn read_task_file(path: &Path, text_budget: usize) -> io::Result<(FileState, Option<String>)> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok((FileState::Missing, Some(String::new())));
        }
        Err(e) => return Err(e),
    };
    if !metadata.is_file() {
        let kind = if metadata.is_dir() {
            "directory"
        } else if metadata.is_symlink() {
            "symbolic link"
        } else {
            "non-regular file"
        };
        return Ok((FileState::Other(kind.into()), None));
    }
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o7777
    };
    #[cfg(not(unix))]
    let mode = u32::from(metadata.permissions().readonly());

    let mut file = std::fs::File::open(path)?;
    let mut hasher = DefaultHasher::new();
    let len = metadata.len();
    let mut text = (len <= text_budget as u64).then(|| Vec::with_capacity(len as usize));
    let mut buf = [0; 8192];
    let mut remaining = len;
    while remaining > 0 {
        let count = remaining.min(buf.len() as u64) as usize;
        let bytes = &mut buf[..count];
        file.read_exact(bytes)?;
        hasher.write(bytes);
        remaining -= count as u64;
        if text.is_some() && bytes.contains(&0) {
            text = None;
        } else if let Some(text) = &mut text {
            text.extend_from_slice(bytes);
        }
    }
    if file.read(&mut buf[..1])? != 0
        || file.metadata()?.modified().ok() != metadata.modified().ok()
    {
        return Err(io::Error::other(format!(
            "{} changed while being read",
            path.display()
        )));
    }
    Ok((
        FileState::File {
            len,
            mode,
            digest: hasher.finish(),
        },
        text.and_then(|bytes| String::from_utf8(bytes).ok()),
    ))
}

/// Task-scoped handle held by [`super::ToolCtx`]: remembers which epoch the
/// current run is writing into, so tools can snapshot without arguments.
pub struct Checkpointing {
    store: Checkpoints,
    epoch: Mutex<Option<u64>>,
    /// Completed tasks whose manifests hold snapshots but whose receipts had
    /// no net changes. Legacy undo and rewind continue to replay them.
    empty_receipts: Mutex<HashSet<u64>>,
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
            empty_receipts: Mutex::new(HashSet::new()),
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

    pub(crate) fn was_undone(&self, epoch: u64) -> bool {
        self.store.epoch_dir(epoch).join(UNDONE_MARKER).exists()
    }

    /// Capture the epoch just returned by the task runner, while this handle
    /// has no running task and the final file contents are still on disk.
    /// A read-only task or one that reverted its edits has no receipt.
    pub fn task_changes(&self, epoch: u64) -> io::Result<Option<TaskChanges>> {
        let _serialized = self
            .store
            .write_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.current_epoch() != Some(epoch) || !self.owns_epoch(epoch) {
            return Ok(None);
        }
        let dir = self.store.epoch_dir(epoch);
        if dir.join(UNDONE_MARKER).exists() {
            return Ok(None);
        }
        if self
            .empty_receipts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&epoch)
        {
            return Ok(None);
        }
        let entries = self.store.receipt_entries(epoch)?;
        if entries.is_empty() {
            return Ok(None);
        }
        let mut paths: HashSet<_> = entries.iter().map(Entry::target).collect();
        if let Some(newer) = self.newer_applicable_epoch(epoch, &paths)? {
            return Err(io::Error::other(format!(
                "task {newer} checkpointed later changes"
            )));
        }
        let mut files = Vec::new();
        let mut text_budget = MAX_RECEIPT_TEXT_BYTES;
        for entry in &entries {
            if !paths.remove(entry.target()) {
                continue;
            }
            let (before, old) = match (&entry.backup, entry.existed) {
                (Some(backup), true) => {
                    let (state, old) = read_task_file(&dir.join(backup), text_budget)?;
                    if !matches!(state, FileState::File { .. }) {
                        return Err(io::Error::other(format!(
                            "missing backup for {}",
                            entry.path.display()
                        )));
                    }
                    (state, old)
                }
                (None, false) => (FileState::Missing, Some(String::new())),
                _ => return Err(io::Error::other("inconsistent checkpoint entry")),
            };
            let after_budget = old.as_ref().map_or(0, |old| text_budget - old.len());
            let (after, new) = read_task_file(entry.target(), after_budget)?;
            if before != after {
                let diff = if entry.receipt_path.is_none() || matches!(after, FileState::Other(_)) {
                    TaskDiff::Metadata("Checkpoint cannot restore this path type".into())
                } else if before.len().max(after.len()) > MAX_DIFF_BYTES {
                    TaskDiff::Metadata("File exceeds the text diff limit".into())
                } else if before.len().saturating_add(after.len()) > text_budget as u64 {
                    TaskDiff::Metadata("Text diff omitted by the task receipt size limit".into())
                } else if let Some((old, new)) = old.zip(new) {
                    if old == new {
                        TaskDiff::Text(String::new(), String::new())
                    } else {
                        text_budget -= old.len() + new.len();
                        TaskDiff::Text(old, new)
                    }
                } else {
                    TaskDiff::Metadata("Binary file".into())
                };
                files.push(TaskFileChange {
                    path: entry.path.clone(),
                    target: entry.receipt_path.clone(),
                    backup: entry.backup.clone(),
                    before,
                    after,
                    diff,
                    counts: Default::default(),
                });
            }
        }
        // Retain completion fingerprints across launches so undo can distinguish
        // a later manual edit from the original task output.
        let after: Vec<_> = files.iter().map(|file| (&file.path, &file.after)).collect();
        std::fs::write(dir.join("after.json"), serde_json::to_vec(&after)?)?;
        if files.is_empty() {
            let mut empty = self
                .empty_receipts
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            empty.retain(|n| *n > epoch.saturating_sub(KEEP_EPOCHS as u64));
            empty.insert(epoch);
            return Ok(None);
        }
        Ok(Some(TaskChanges {
            epoch,
            files,
            launch: self.launch,
        }))
    }

    /// Restore only the net changes recorded in this receipt. Preflight all
    /// changed paths before touching any of them. The TUI only calls this
    /// with the agent parked, so its tools cannot race with the replay.
    pub fn undo_task_changes(&self, changes: &TaskChanges) -> Result<Undone, String> {
        let _serialized = self
            .store
            .write_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let epoch = changes.epoch;
        if changes.launch != self.launch || !self.owns_epoch(epoch) {
            return Err(format!(
                "task {epoch} has no checkpoint in this conversation"
            ));
        }
        let dir = self.store.epoch_dir(epoch);
        let marker = dir.join(UNDONE_MARKER);
        if marker.exists() {
            return Err(format!("task {epoch} was already undone"));
        }
        if changes.files.is_empty() {
            return Err(format!("task {epoch} has no checkpointed changes"));
        }
        let paths = changes
            .files
            .iter()
            .map(|file| file.target.as_deref().unwrap_or(&file.path))
            .collect();
        if let Some(newer) = self
            .newer_applicable_epoch(epoch, &paths)
            .map_err(|e| e.to_string())?
        {
            return Err(format!("task {newer} has newer checkpointed changes"));
        }
        for file in &changes.files {
            let name = file.path.display();
            if file.target.is_none() || matches!(file.after, FileState::Other(_)) {
                return Err(format!("the checkpoint cannot safely restore {name}"));
            }
            if file.target != resolved_file_path(&file.path) {
                return Err(format!("{name} resolves to a different path"));
            }
            let (current, _) =
                read_task_file(&file.path, 0).map_err(|e| format!("cannot check {name}: {e}"))?;
            if current != file.after {
                return Err(format!("{name} changed after task {epoch}"));
            }
            if let Some(backup) = &file.backup {
                let (original, _) = read_task_file(&dir.join(backup), 0)
                    .map_err(|e| format!("cannot check backup for {name}: {e}"))?;
                if original != file.before {
                    return Err(format!("the backup for {name} has changed or is missing"));
                }
            }
        }
        let mut done = Undone::default();
        for file in changes.files.iter().rev() {
            replay_file(
                &dir,
                &file.path,
                file.backup.as_deref(),
                file.before != FileState::Missing,
                &mut done,
            );
        }
        if done.failed.is_empty() {
            std::fs::write(marker, b"").map_err(|e| {
                format!("task {epoch} was restored but could not be marked undone: {e}")
            })?;
        }
        Ok(done)
    }

    fn owns_epoch(&self, epoch: u64) -> bool {
        self.store
            .epoch_meta(epoch)
            .is_some_and(|meta| meta.launch == self.launch && meta.session == self.session_label())
    }

    fn newer_applicable_epoch(
        &self,
        epoch: u64,
        paths: &HashSet<&Path>,
    ) -> io::Result<Option<u64>> {
        let empty = self
            .empty_receipts
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for newer in self
            .store
            .pending_epochs()
            .into_iter()
            .take_while(|n| *n > epoch)
        {
            if empty.contains(&newer) {
                continue;
            }
            let entries = self.store.receipt_entries(newer)?;
            if !entries.is_empty()
                && (self.owns_epoch(newer)
                    || entries.iter().any(|entry| {
                        paths.contains(entry.target()) || paths.contains(entry.path.as_path())
                    }))
            {
                return Ok(Some(newer));
            }
        }
        Ok(None)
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
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > MAX_DIFF_BYTES {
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
    /// Missing is distinct from empty. Never refresh an unreadable, binary or
    /// redirected path into an apparently safe new file.
    pub(crate) fn disk_text(&self) -> Result<Option<String>, String> {
        let name = self.path.display();
        for ancestor in self.path.ancestors().filter(|p| !p.as_os_str().is_empty()) {
            match std::fs::symlink_metadata(ancestor) {
                Ok(meta) if meta.is_symlink() => {
                    return Err(format!("{name} traverses a symbolic link"))
                }
                Ok(_) => (),
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(format!("cannot check {name}: {e}")),
            }
        }
        match read_task_file(&self.path, MAX_DIFF_BYTES as usize) {
            Ok((FileState::Missing, _)) => Ok(None),
            Ok((FileState::File { .. }, Some(text))) => Ok(Some(text)),
            Ok(_) => Err(format!(
                "cannot review {name} as UTF-8 text within the file size limit"
            )),
            Err(e) => Err(format!("cannot check {name}: {e}")),
        }
    }

    pub(crate) fn verify_base(&self) -> Result<(), String> {
        if self.disk_text()? != self.before {
            return Err(format!("{} changed during review", self.path.display()));
        }
        Ok(())
    }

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
    fn undo_preview_matches_global_order_and_keeps_empty_tasks() {
        let root = tempdir("undo-preview");
        let store = root.join("store");
        let cp = Checkpointing::new(store.clone());
        cp.identify("current");
        assert!(cp.preview_undo(1).unwrap().epochs.is_empty());
        let earlier = Checkpointing::new(store);
        earlier.identify("current");
        let file = root.join("note");
        std::fs::write(&file, "initial").unwrap();
        let old = earlier.open_task_epoch("before restart", 3, 0);
        earlier.snapshot(&file);
        std::fs::write(&file, "intermediate").unwrap();
        earlier.snapshot(&file);
        std::fs::write(&file, "latest").unwrap();
        cp.identify("other");
        let other = cp.open_task_epoch("other session", 5, 0);
        let added = root.join("new");
        cp.snapshot(&added);
        std::fs::write(&added, "created").unwrap();
        cp.identify("current");
        let empty = cp.begin_epoch();
        let one = cp.preview_undo(0).unwrap();
        assert_eq!(one.epochs.len(), 1);
        assert_eq!(one.epochs[0].epoch, empty);
        assert!(one.epochs[0].paths.is_empty());
        assert!(one.epochs[0].meta.is_none());
        let all = cp.preview_undo(5).unwrap();
        let epochs = &all.epochs;
        assert_eq!(epochs.len(), 3);
        assert_eq!(epochs[1].epoch, other);
        assert!(epochs[1].same_launch && !epochs[1].same_session);
        assert!(epochs[1].removes(0));
        assert_eq!(epochs[2].epoch, old);
        assert!(epochs[2].same_session && !epochs[2].same_launch);
        assert!(!epochs[2].removes(0));
        assert_eq!(epochs[2].meta.as_ref().unwrap().task, "before restart");
        assert_eq!(epochs[2].paths, std::slice::from_ref(&file));
        assert!(added.exists() && !cp.was_undone(empty));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "latest");
        assert!(cp.rewind_conversation(5).unwrap().is_empty());
        let done = cp.apply_undo(&all).unwrap();
        assert_eq!(done.len(), 3);
        assert_eq!(done[1].1.removed, [added]);
        assert_eq!(done[2].1.restored, std::slice::from_ref(&file));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "initial");
        assert!(cp.apply_undo(&all).is_err());
        assert!(cp.preview_undo(1).unwrap().epochs.is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn undo_confirmation_preflights_the_whole_batch_and_never_retargets() {
        let root = tempdir("undo-stale");
        let cp = Checkpointing::new(root.join("store"));
        cp.identify("current");
        let file = root.join("original");
        std::fs::write(&file, "first").unwrap();
        let old = cp.open_task_epoch("edit", 0, 0);
        cp.snapshot(&file);
        std::fs::write(&file, "later").unwrap();
        let added = root.join("newer");
        let latest = cp.open_task_epoch("add", 2, 0);
        cp.snapshot(&added);
        std::fs::write(&added, "keep").unwrap();
        let preview = cp.preview_undo(2).unwrap();
        std::fs::write(&file, "other").unwrap();
        assert!(cp.apply_undo(&preview).is_err());
        std::fs::write(&file, "later").unwrap();
        let backup = cp.store.epoch_dir(old).join("files/0");
        std::fs::write(&backup, "wrong").unwrap();
        assert!(cp.apply_undo(&preview).is_err());
        std::fs::write(&backup, "first").unwrap();
        cp.identify("different");
        assert!(cp.apply_undo(&preview).is_err());
        cp.identify("current");
        let mut meta = cp.epoch_meta(latest).unwrap();
        meta.task = "different label".into();
        cp.store.write_meta(latest, &meta);
        assert!(cp.apply_undo(&preview).is_err());
        let refreshed = cp.preview_undo(2).unwrap();
        let window = Checkpointing::new(root.join("store"));
        window.begin_epoch();
        assert!(cp.apply_undo(&refreshed).is_err());
        assert!(added.exists() && !cp.was_undone(latest) && !cp.was_undone(old));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "later");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn damaged_manifests_never_count_as_successful_replays() {
        let root = tempdir("undo-invalid");
        let cp = Checkpointing::new(root.join("store"));
        let file = root.join("new");
        let epoch = cp.begin_epoch();
        cp.snapshot(&file);
        std::fs::write(&file, "keep").unwrap();
        let preview = cp.preview_undo(1).unwrap();
        let manifest = cp.store.epoch_dir(epoch).join("manifest.jsonl");
        let mut text = std::fs::read_to_string(&manifest).unwrap();
        text.push_str("{broken");
        std::fs::write(manifest, text).unwrap();
        assert!(cp.apply_undo(&preview).is_err());
        assert!(cp.rewind(1).is_err());
        assert!(!cp.was_undone(epoch) && file.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn history_undo_crosses_restarts_but_only_restores_exact_selected_changes() {
        let root = tempdir("history-exact");
        let store = root.join("store");
        let earlier = Checkpointing::new(store.clone());
        earlier.identify("mine");
        let file = root.join("mine.txt");
        let other = root.join("theirs.txt");
        let unchanged = root.join("reverted.txt");
        let keep = earlier.open_task_epoch("keep", 0, 0);
        earlier.snapshot(&file);
        std::fs::write(&file, "keep").unwrap();
        let first = earlier.open_task_epoch("edit", 2, 0);
        earlier.snapshot(&file);
        earlier.snapshot(&unchanged);
        std::fs::write(&file, "intermediate").unwrap();
        std::fs::write(&unchanged, "temporary").unwrap();
        earlier.identify("theirs");
        let foreign = earlier.open_task_epoch("another session", 0, 0);
        earlier.snapshot(&other);
        std::fs::write(&other, "leave alone").unwrap();
        let cp = Checkpointing::new(store);
        cp.identify("mine");
        let last = cp.open_task_epoch("again", 4, 0);
        cp.snapshot(&file);
        cp.snapshot(&unchanged);
        std::fs::write(&file, "latest").unwrap();
        std::fs::remove_file(&unchanged).unwrap();
        let preview = cp.preview_history_undo(&[last, first]).unwrap();
        assert_eq!(preview.epochs.len(), 2);
        assert!(preview.epochs[0].paths.is_empty());
        assert!(preview.epochs[1].same_session && !preview.epochs[1].same_launch);
        assert_eq!(preview.epochs[1].paths, std::slice::from_ref(&file));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "latest");

        let newer = earlier.open_task_epoch("unrelated", 2, 0);
        earlier.snapshot(&other);
        std::fs::write(&other, "new foreign content").unwrap();
        let applied = cp.apply_undo(&preview).unwrap();
        assert_eq!(applied.len(), 2);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "keep");
        assert!(!unchanged.exists());
        assert_eq!(
            std::fs::read_to_string(&other).unwrap(),
            "new foreign content"
        );
        assert!(cp.was_undone(first) && cp.was_undone(last));
        assert!(!cp.was_undone(keep) && !cp.was_undone(foreign) && !cp.was_undone(newer));
        assert!(cp
            .preview_history_undo(&[last, first])
            .unwrap()
            .epochs
            .is_empty());
        assert!(cp.rewind_conversation(10).unwrap().is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn history_undo_rejects_stale_incomplete_or_foreign_selections_before_writes() {
        let root = tempdir("history-guard");
        let store = root.join("store");
        let cp = Checkpointing::new(store.clone());
        let foreign = Checkpointing::new(store);
        cp.identify("mine");
        foreign.identify("theirs");
        let shared = root.join("shared.txt");
        let mine = cp.open_task_epoch("mine", 0, 0);
        cp.snapshot(&shared);
        std::fs::write(&shared, "mine").unwrap();
        let preview = cp.preview_history_undo(&[mine]).unwrap();
        let theirs = foreign.open_task_epoch("theirs", 0, 0);
        foreign.snapshot(&shared);
        // Identical bytes still belong to a later pending task.
        assert!(cp.apply_undo(&preview).is_err());
        std::fs::write(&shared, "theirs").unwrap();
        let last = cp.open_task_epoch("later", 2, 0);
        cp.snapshot(&shared);
        std::fs::write(&shared, "later").unwrap();
        for ids in [
            vec![mine],
            vec![theirs],
            vec![last, mine],
            vec![mine, last],
            vec![last, last],
            vec![last + 1, last],
        ] {
            assert!(cp.preview_history_undo(&ids).is_err(), "{ids:?}");
        }
        let latest = cp.preview_history_undo(&[last]).unwrap();
        std::fs::remove_file(cp.store.epoch_dir(last).join("manifest.jsonl")).unwrap();
        assert!(cp.apply_undo(&latest).is_err());
        assert_eq!(std::fs::read_to_string(&shared).unwrap(), "later");
        assert!(!cp.was_undone(mine) && !cp.was_undone(theirs) && !cp.was_undone(last));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn chat_only_cuts_detach_epochs_from_rewind_but_leave_global_undo_intact() {
        let root = tempdir("history-detached");
        let cp = Checkpointing::new(root.join("store"));
        cp.identify("chat");
        let file = root.join("note");
        let old = cp.open_task_epoch("create", 0, 0);
        cp.snapshot(&file);
        std::fs::write(&file, "initial").unwrap();
        let detached = cp.open_task_epoch("edit", 2, 0);
        cp.snapshot(&file);
        std::fs::write(&file, "kept").unwrap();
        let stale = cp.preview_history_undo(&[detached]).unwrap();
        cp.exclude_from_rewind(&[detached]);
        assert!(cp.apply_undo(&stale).is_err());
        let next = cp.open_task_epoch("later", 2, 0);
        assert_eq!(cp.rewind_conversation(1).unwrap()[0].0, next);
        assert!(cp.rewind_conversation(1).is_err());
        assert!(!cp.was_undone(detached) && !cp.was_undone(old));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "kept");
        let preview = cp.preview_undo(1).unwrap();
        assert_eq!(preview.epochs[0].epoch, detached);
        cp.apply_undo(&preview).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "initial");
        assert_eq!(cp.rewind_conversation(1).unwrap()[0].0, old);
        assert!(!file.exists());
        std::fs::remove_dir_all(root).unwrap();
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

    #[test]
    fn task_changes_freezes_net_edits_and_leaves_reverted_paths_alone() {
        let root = tempdir("receipt-net");
        let cp = Checkpointing::new(root.join("store"));
        cp.identify("chat");
        let edited = root.join("edited.txt");
        let reverted = root.join("reverted.txt");
        let added = root.join("added.txt");
        let removed = root.join("removed.txt");
        std::fs::write(&edited, "original\n").unwrap();
        std::fs::write(&reverted, "keep\n").unwrap();
        std::fs::write(&removed, "deleted\n").unwrap();

        let epoch = cp.open_task_epoch("make changes", 0, 0);
        cp.snapshot(&edited);
        std::fs::write(&edited, "intermediate\n").unwrap();
        cp.snapshot(&edited);
        std::fs::write(&edited, "final\n").unwrap();
        cp.snapshot(&reverted);
        std::fs::write(&reverted, "temporary\n").unwrap();
        cp.snapshot(&reverted);
        std::fs::write(&reverted, "keep\n").unwrap();
        cp.snapshot(&added);
        std::fs::write(&added, "").unwrap();
        cp.snapshot(&removed);
        std::fs::remove_file(&removed).unwrap();

        let receipt = cp.task_changes(epoch).unwrap().unwrap();
        assert_eq!(
            receipt
                .files
                .iter()
                .map(|file| &file.path)
                .collect::<Vec<_>>(),
            vec![&edited, &added, &removed]
        );
        let diff = receipt.files[0].unified_diff();
        assert!(
            diff.contains("-original") && diff.contains("+final"),
            "{diff}"
        );
        assert!(!diff.contains("intermediate"), "{diff}");
        assert!(receipt.files[1].unified_diff().contains("Empty file added"));
        assert!(receipt.files[2].unified_diff().contains("-deleted"));
        assert_eq!(receipt.files[0].line_counts(), Some((1, 1)));
        assert_eq!(receipt.files[1].line_counts(), Some((0, 0)));
        assert_eq!(receipt.files[2].line_counts(), Some((0, 1)));

        std::fs::write(&edited, "local edit\n").unwrap();
        assert_eq!(receipt.files[0].unified_diff(), diff);
        std::fs::write(&edited, "final\n").unwrap();
        std::fs::write(&reverted, "local edit\n").unwrap();
        let done = cp.undo_task_changes(&receipt).unwrap();
        assert!(done.failed.is_empty());
        assert_eq!(std::fs::read_to_string(&edited).unwrap(), "original\n");
        assert_eq!(std::fs::read_to_string(&reverted).unwrap(), "local edit\n");
        assert_eq!(std::fs::read_to_string(&removed).unwrap(), "deleted\n");
        assert!(!added.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn task_changes_undo_targets_the_latest_applicable_epoch_in_its_conversation() {
        let root = tempdir("receipt-epochs");
        let store = root.join("store");
        let cp = Checkpointing::new(store.clone());
        cp.identify("chat");
        let first = root.join("first.txt");
        let second = root.join("second.txt");
        std::fs::write(&first, "original").unwrap();

        let first_epoch = cp.open_task_epoch("first edit", 0, 0);
        cp.snapshot(&first);
        std::fs::write(&first, "first").unwrap();
        let first_receipt = cp.task_changes(first_epoch).unwrap().unwrap();
        let second_epoch = cp.open_task_epoch("second edit", 3, 0);
        cp.snapshot(&second);
        std::fs::write(&second, "second").unwrap();
        let second_receipt = cp.task_changes(second_epoch).unwrap().unwrap();
        assert!(cp.task_changes(first_epoch).unwrap().is_none());
        assert!(cp.undo_task_changes(&first_receipt).is_err());
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "first");

        let foreign = Checkpointing::new(store);
        foreign.identify("chat");
        assert!(foreign.undo_task_changes(&second_receipt).is_err());
        cp.identify("other-chat");
        assert!(cp.undo_task_changes(&second_receipt).is_err());
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "second");
        cp.identify("chat");

        let empty_epoch = cp.open_task_epoch("read only", 6, 0);
        assert!(cp.task_changes(empty_epoch).unwrap().is_none());
        let noop_epoch = cp.open_task_epoch("write the same bytes", 9, 0);
        cp.snapshot(&second);
        std::fs::write(&second, "second").unwrap();
        assert!(cp.task_changes(noop_epoch).unwrap().is_none());
        assert_eq!(
            cp.undo_task_changes(&second_receipt).unwrap().removed,
            vec![second.clone()]
        );
        assert!(!second.exists());
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "first");
        assert!(cp.undo_task_changes(&second_receipt).is_err());
        cp.undo_task_changes(&first_receipt).unwrap();
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "original");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn task_changes_preflights_every_file_before_undoing_same_size_binary_edits() {
        let root = tempdir("receipt-conflict");
        let cp = Checkpointing::new(root.join("store"));
        let binary = root.join("binary");
        let text = root.join("text.txt");
        std::fs::write(&binary, [0, 1]).unwrap();
        std::fs::write(&text, "original").unwrap();
        let epoch = cp.open_task_epoch("replace both files", 0, 0);
        cp.snapshot(&binary);
        std::fs::write(&binary, [0, 2]).unwrap();
        cp.snapshot(&text);
        std::fs::write(&text, "changed").unwrap();
        let receipt = cp.task_changes(epoch).unwrap().unwrap();
        let diff = receipt.files[0].unified_diff();
        assert!(diff.contains("Binary file (2 bytes → 2 bytes)"), "{diff}");

        std::fs::write(&binary, [0, 3]).unwrap();
        let conflict = cp.undo_task_changes(&receipt).unwrap_err();
        assert!(
            conflict.contains("binary") && conflict.contains("changed after task"),
            "{conflict}"
        );
        assert_eq!(std::fs::read(&binary).unwrap(), [0, 3]);
        assert_eq!(std::fs::read_to_string(&text).unwrap(), "changed");

        std::fs::write(&binary, [0, 2]).unwrap();
        cp.undo_task_changes(&receipt).unwrap();
        assert_eq!(std::fs::read(&binary).unwrap(), [0, 1]);
        assert_eq!(std::fs::read_to_string(&text).unwrap(), "original");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn task_changes_shows_sizes_for_large_files() {
        let root = tempdir("receipt-large");
        let cp = Checkpointing::new(root.join("store"));
        let large = root.join("large.txt");
        let epoch = cp.open_task_epoch("create a large file", 0, 0);
        cp.snapshot(&large);
        std::fs::write(&large, vec![b'a'; (MAX_DIFF_BYTES + 1) as usize]).unwrap();
        let receipt = cp.task_changes(epoch).unwrap().unwrap();
        let diff = receipt.files[0].unified_diff();
        assert!(diff.contains("File exceeds the text diff limit"), "{diff}");
        assert_eq!(receipt.files[0].line_counts(), None);
        assert!(
            diff.contains(&format!("absent → {} bytes", MAX_DIFF_BYTES + 1)),
            "{diff}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn task_changes_checks_files_whose_text_exceeded_the_receipt_budget() {
        let root = tempdir("receipt-budget");
        let cp = Checkpointing::new(root.join("store"));
        let first = root.join("first.txt");
        let second = root.join("second.txt");
        let epoch = cp.open_task_epoch("create two files", 0, 0);
        cp.snapshot(&first);
        std::fs::write(&first, vec![b'a'; MAX_RECEIPT_TEXT_BYTES]).unwrap();
        cp.snapshot(&second);
        std::fs::write(&second, "task").unwrap();
        let receipt = cp.task_changes(epoch).unwrap().unwrap();
        let diff = receipt.files[1].unified_diff();
        assert!(
            diff.contains("Text diff omitted by the task receipt size limit"),
            "{diff}"
        );
        assert!(diff.contains("absent → 4 bytes"), "{diff}");

        std::fs::write(&second, "user").unwrap();
        assert!(cp.undo_task_changes(&receipt).is_err());
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "user");
        assert!(first.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn legacy_manifest_without_receipt_path_still_rewinds() {
        let root = tempdir("receipt-legacy");
        let cp = Checkpointing::new(root.join("store"));
        cp.identify("chat");
        let file = root.join("file.txt");
        std::fs::write(&file, "changed").unwrap();
        let epoch = cp.open_task_epoch("old edit", 0, 0);
        let dir = cp.store.epoch_dir(epoch);
        std::fs::write(dir.join("backup"), "original").unwrap();
        std::fs::write(
            dir.join("manifest.jsonl"),
            serde_json::json!({ "path": &file, "backup": "backup", "existed": true }).to_string(),
        )
        .unwrap();

        let undone = cp.rewind_conversation(1).unwrap();
        assert_eq!(undone[0].0, epoch);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "original");
        let _ = std::fs::remove_dir_all(&root);
    }
}
