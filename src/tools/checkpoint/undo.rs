//! Confirmation for global or explicitly selected file restoration. This code never replays a
//! conversation boundary or grants access to archived receipt undo.
use super::*;
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Selection {
    Latest(usize),
    History(Vec<u64>),
}

fn path_key(path: &Path) -> PathBuf {
    #[cfg(windows)]
    if let Some(text) = path.to_str() {
        return PathBuf::from(text.to_lowercase());
    }
    path.to_owned()
}

impl Checkpoints {
    fn history_entries(&self, epoch: u64) -> io::Result<Vec<Entry>> {
        let entries = self.undo_entries(epoch)?;
        // A genuine read-only epoch has only metadata. A snapshot directory
        // with no manifest could conceal an overlapping write.
        if entries.is_empty() && self.epoch_dir(epoch).join("files").try_exists()? {
            return Err(io::Error::other(format!(
                "Checkpoint {epoch} is missing its file list."
            )));
        }
        Ok(entries)
    }

    /// An intervening checkpoint can share the same file even if a newer
    /// selected task edited it again. Check against the oldest selected
    /// snapshot of each path, not just the most recent edit.
    pub(super) fn protect_later_edits(
        &self,
        selected: &[u64],
        only: Option<&HashSet<u64>>,
    ) -> io::Result<()> {
        let Some(&oldest) = selected.last() else {
            return Ok(());
        };
        let mut touched = HashMap::new();
        for &epoch in selected {
            for entry in self.history_entries(epoch)? {
                let path =
                    resolved_file_path(&entry.path).unwrap_or_else(|| entry.target().to_owned());
                touched.insert(path_key(&path), epoch);
            }
        }
        if touched.is_empty() {
            return Ok(());
        }
        for row in std::fs::read_dir(&self.root)? {
            let row = row?;
            let Ok(epoch) = row.file_name().to_string_lossy().parse::<u64>() else {
                continue;
            };
            if epoch <= oldest
                || selected.contains(&epoch)
                || only.is_some_and(|ids| !ids.contains(&epoch))
                || row.path().join(UNDONE_MARKER).try_exists()?
            {
                continue;
            }
            for entry in self.history_entries(epoch)? {
                let resolved = resolved_file_path(&entry.path);
                if [Some(entry.target()), resolved.as_deref()]
                    .into_iter()
                    .flatten()
                    .any(|path| touched.get(&path_key(path)).is_some_and(|&id| id < epoch))
                {
                    return Err(io::Error::other(format!(
                        "Checkpoint {epoch} also changed {} later. Review /undo first.",
                        entry.path.display()
                    )));
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FileCheck {
    target: PathBuf,
    current: FileState,
    backup: FileState,
}

impl FileCheck {
    fn inspect(dir: &Path, entry: &Entry) -> io::Result<Self> {
        let unsafe_path = || {
            io::Error::other(format!(
                "Cannot safely restore {}. Check the file and its backup.",
                entry.path.display()
            ))
        };
        let target = resolved_file_path(&entry.path).ok_or_else(unsafe_path)?;
        if entry
            .receipt_path
            .as_ref()
            .is_some_and(|old| old != &target)
        {
            return Err(unsafe_path());
        }
        // A zero text budget streams the digest and retains no file payload.
        let (current, _) = read_task_file(&target, 0)?;
        if matches!(current, FileState::Other(_)) {
            return Err(unsafe_path());
        }
        let backup = match (&entry.backup, entry.existed) {
            (None, false) => FileState::Missing,
            (Some(relative), true) => {
                let path = dir.join(relative);
                if !relative
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_)))
                    || !resolved_file_path(&path).is_some_and(|p| p.starts_with(dir))
                {
                    return Err(unsafe_path());
                }
                let (state, _) = read_task_file(&path, 0)?;
                if !matches!(state, FileState::File { .. }) {
                    return Err(unsafe_path());
                }
                state
            }
            _ => return Err(unsafe_path()),
        };
        Ok(Self {
            target,
            current,
            backup,
        })
    }
}

impl Checkpointing {
    /// Preview exactly the global selection used by rewind, including empty
    /// epochs and legacy records with no conversation metadata.
    pub(crate) fn preview_undo(&self, tasks: usize) -> io::Result<UndoPreview> {
        let _serialized = self
            .store
            .write_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.inspect_undo(Selection::Latest(tasks.max(1)))
    }

    /// File restoration for an explicitly selected suffix of the named
    /// conversation. Epoch numbers come from task receipts, not a count.
    /// This does not authorize using an old launch's history boundaries.
    pub(crate) fn preview_history_undo(&self, epochs: &[u64]) -> io::Result<UndoPreview> {
        let _serialized = self
            .store
            .write_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.inspect_undo(Selection::History(epochs.to_vec()))
    }

    /// The UI calls this only once the conversation cut has succeeded.
    /// Do not write .undone: the user chose to keep the file changes.
    pub(crate) fn exclude_from_rewind(&self, epochs: &[u64]) {
        let mut detached = self
            .store
            .detached
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        detached.extend(epochs.iter().copied().filter(|&id| self.owns_epoch(id)));
    }

    fn inspect_undo(&self, selection: Selection) -> io::Result<UndoPreview> {
        let session = self.session_label();
        let history = matches!(selection, Selection::History(_));
        let ids = match &selection {
            Selection::Latest(tasks) => self
                .store
                .pending_epochs()
                .into_iter()
                .take(*tasks)
                .collect(),
            Selection::History(ids) => {
                if session.as_deref().is_none_or(str::is_empty) {
                    return Err(io::Error::other("Select a saved conversation first."));
                }
                if ids.contains(&0) || ids.windows(2).any(|pair| pair[0] <= pair[1]) {
                    return Err(io::Error::other(
                        "Invalid checkpoint order. Select the question again.",
                    ));
                }
                let detached = self
                    .store
                    .detached
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if ids.iter().any(|id| detached.contains(id)) {
                    return Err(io::Error::other(
                        "A selected task has already been removed from this conversation.",
                    ));
                }
                ids.clone()
            }
        };
        let mut epochs = Vec::new();
        for epoch in ids {
            let path = self.store.epoch_dir(epoch);
            let meta = self.store.epoch_meta(epoch);
            let same_session =
                session.is_some() && meta.as_ref().is_some_and(|m| m.session == session);
            if history {
                if !same_session || !std::fs::symlink_metadata(&path)?.is_dir() {
                    return Err(io::Error::other(format!(
                        "Checkpoint {epoch} is missing or belongs to a different conversation."
                    )));
                }
                if path.join(UNDONE_MARKER).try_exists()? {
                    continue;
                }
            }
            let dir = path.canonicalize()?;
            let entries = if history {
                self.store.history_entries(epoch)?
            } else {
                self.store.undo_entries(epoch)?
            };
            let files = entries
                .iter()
                .map(|entry| FileCheck::inspect(&dir, entry))
                .collect::<io::Result<_>>()?;
            epochs.push(UndoEpoch {
                epoch,
                same_launch: meta.as_ref().is_some_and(|m| m.launch == self.launch),
                same_session,
                meta,
                paths: entries.iter().map(|entry| entry.path.clone()).collect(),
                entries,
                files,
            });
        }
        if history {
            let selected = epochs.iter().map(|item| item.epoch).collect::<Vec<_>>();
            self.store.protect_later_edits(&selected, None)?;
            // One final write per file. Preserve all FileChecks privately so
            // the confirmation still detects changes to invisible snapshots.
            let mut seen = HashSet::new();
            for item in epochs.iter_mut().rev() {
                let mut checks = item.files.iter();
                item.entries.retain(|_| {
                    let file = checks.next().expect("one check per entry");
                    seen.insert(path_key(&file.target)) && file.current != file.backup
                });
                item.paths = item
                    .entries
                    .iter()
                    .map(|entry| entry.path.clone())
                    .collect();
            }
        }
        Ok(UndoPreview {
            epochs,
            selection,
            session,
            launch: self.launch,
        })
    }

    /// Validate the entire selection before the first write. Replay these
    /// entries directly, never a freshly selected set of newest checkpoints.
    pub(crate) fn apply_undo(&self, preview: &UndoPreview) -> io::Result<Vec<(u64, Undone)>> {
        let _serialized = self
            .store
            .write_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let history = matches!(preview.selection, Selection::History(_));
        if self.inspect_undo(preview.selection.clone())? != *preview {
            return Err(io::Error::other(if history {
                "The checkpoints or files changed. Select the question again."
            } else {
                "The checkpoints or files changed. Run /undo again to review them."
            }));
        }
        let mut replayed = Vec::new();
        for item in &preview.epochs {
            let done = self.store.replay_entries(item.epoch, &item.entries);
            let failed = !done.failed.is_empty();
            replayed.push((item.epoch, done));
            // Do not roll an older task back past a failed newer one. Its
            // retry could otherwise put newer contents back on disk.
            if failed {
                if history {
                    return Err(io::Error::other(format!(
                        "Checkpoint {} could not be restored completely. Review the files before retrying.",
                        item.epoch
                    )));
                }
                break;
            }
            if !history {
                std::fs::write(self.store.epoch_dir(item.epoch).join(UNDONE_MARKER), b"")?;
            }
        }
        // Intermediate snapshots were folded away. Only mark these tasks
        // complete after every final write succeeded.
        if history {
            for item in &preview.epochs {
                std::fs::write(self.store.epoch_dir(item.epoch).join(UNDONE_MARKER), b"")?;
            }
        }
        Ok(replayed)
    }
}
