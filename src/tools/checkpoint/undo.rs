//! Confirmation for global or explicitly selected file restoration. This code never replays a
//! conversation boundary or grants access to archived receipt undo.
use super::*;
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Selection {
    Latest(usize),
    Recovery(u64),
    Current(usize),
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
    pub(crate) fn preview_current(&self, tasks: usize) -> io::Result<UndoPreview> {
        let _guard = self
            .store
            .write_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.inspect_undo(Selection::Current(tasks))
    }

    fn recoveries(&self) -> Checkpoints {
        Checkpoints::new(self.store.root.join("recovery"))
    }

    pub(crate) fn preview_recovery(&self) -> io::Result<UndoPreview> {
        let store = self.recoveries();
        let id = store
            .pending_epochs()
            .into_iter()
            .find(|&id| {
                store
                    .epoch_meta(id)
                    .is_some_and(|m| m.session == self.session_label())
            })
            .ok_or_else(|| io::Error::other("No file recovery for this chat."))?;
        self.inspect_undo(Selection::Recovery(id))
    }

    // Recovery snapshots are never part of normal /undo selection or pruning.
    fn backup_targets(&self, preview: &UndoPreview) -> io::Result<()> {
        use std::fs;
        let store = self.recoveries();
        let mut seen = HashSet::new();
        let targets: Vec<_> = preview
            .epochs
            .iter()
            .flat_map(|e| &e.entries)
            .filter(|e| seen.insert(path_key(e.target())))
            .collect();
        if targets.is_empty() {
            return Ok(());
        }
        fs::create_dir_all(&store.root)?;
        let mut id = store.latest_epoch().unwrap_or(0) + 1;
        loop {
            match fs::create_dir(store.epoch_dir(id)) {
                Ok(()) => break,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => id += 1,
                Err(e) => return Err(e),
            }
        }
        let dir = store.epoch_dir(id);
        let mut manifest = fs::File::create(dir.join("manifest.jsonl"))?;
        let mut originals = Vec::new();
        for (index, entry) in targets.iter().enumerate() {
            let target =
                resolved_file_path(&entry.path).ok_or_else(|| io::Error::other("File moved"))?;
            let state = read_task_file(&target, 0)?.0;
            let existed = state != FileState::Missing;
            let backup = if existed {
                let rel = PathBuf::from(index.to_string());
                let copy = dir.join(&rel);
                fs::copy(&target, &copy)?;
                fs::File::options().write(true).open(&copy)?.sync_all()?;
                if read_task_file(&copy, 0)?.0 != state {
                    return Err(io::Error::other("File backup verification failed"));
                }
                Some(rel)
            } else {
                None
            };
            originals.push((entry.path.clone(), state));
            let row = Entry {
                path: entry.path.clone(),
                receipt_path: Some(target),
                existed,
                backup,
            };
            writeln!(manifest, "{}", serde_json::to_string(&row)?)?;
        }
        manifest.sync_all()?;
        let mut checks = fs::File::create(dir.join("original.json"))?;
        checks.write_all(&serde_json::to_vec(&originals)?)?;
        checks.sync_all()?;
        let meta = EpochMeta {
            task: format!("Before file restore #{id}"),
            boundary: 0,
            head_dropped: 0,
            time: now_secs(),
            session: self.session_label(),
            launch: self.launch,
        };
        let mut marker = fs::File::create(dir.join(META_FILE))?;
        marker.write_all(&serde_json::to_vec(&meta)?)?;
        marker.sync_all()
    }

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
        let recovery = self.recoveries();
        let store = if matches!(selection, Selection::Recovery(_)) {
            &recovery
        } else {
            &self.store
        };
        let ids = match &selection {
            Selection::Recovery(id) => vec![*id],
            Selection::Current(tasks) => self
                .store
                .pending_epochs()
                .into_iter()
                .filter(|id| {
                    session.is_some()
                        && self
                            .store
                            .epoch_meta(*id)
                            .is_some_and(|m| m.session == session)
                })
                .take(*tasks)
                .collect(),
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
            let path = store.epoch_dir(epoch);
            let meta = store.epoch_meta(epoch);
            let same_session =
                session.is_some() && meta.as_ref().is_some_and(|m| m.session == session);
            if history || matches!(selection, Selection::Current(_) | Selection::Recovery(_)) {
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
            let entries = store.history_entries(epoch)?;
            let files = entries
                .iter()
                .map(|entry| FileCheck::inspect(&dir, entry))
                .collect::<io::Result<_>>()?;
            epochs.push(UndoEpoch {
                epoch,
                same_launch: meta.as_ref().is_some_and(|m| m.launch == self.launch),
                same_session,
                diffs: Vec::new(),
                meta,
                paths: entries.iter().map(|entry| entry.path.clone()).collect(),
                entries,
                files,
            });
        }
        if history || matches!(selection, Selection::Current(_)) {
            let selected = epochs.iter().map(|item| item.epoch).collect::<Vec<_>>();
            self.store.protect_later_edits(&selected, None)?;
            for entry in epochs.iter().flat_map(|e| &e.entries) {
                super::shared::protect_writer(entry.target(), &selected)?;
            }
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
        let mut budget = MAX_RECEIPT_TEXT_BYTES;
        let mut finished = HashMap::new();
        for item in &mut epochs {
            let dir = store.epoch_dir(item.epoch);
            if let Ok(data) = std::fs::read(dir.join("after.json")) {
                for (path, state) in serde_json::from_slice::<Vec<(PathBuf, FileState)>>(&data)? {
                    finished.entry(path).or_insert(state);
                }
            }
            if matches!(selection, Selection::Recovery(_)) {
                let saved: Vec<(PathBuf, FileState)> =
                    serde_json::from_slice(&std::fs::read(dir.join("original.json"))?)?;
                if saved.len() != item.files.len()
                    || saved.iter().any(|(path, state)| {
                        !item
                            .entries
                            .iter()
                            .zip(&item.files)
                            .any(|(e, f)| e.path == *path && f.backup == *state)
                    })
                {
                    return Err(io::Error::other("Damaged recovery backup."));
                }
            }
            for entry in &item.entries {
                let (before, old) = read_task_file(entry.target(), budget)?;
                let (after, new) = if let Some(rel) = &entry.backup {
                    read_task_file(&dir.join(rel), budget)?
                } else {
                    (FileState::Missing, Some(String::new()))
                };
                let label = match finished.get(&entry.path) {
                    Some(expected) if *expected != before => "Later edit will be overwritten",
                    Some(_) => "Current file → restored file",
                    None => "Review current contents · later edits may be overwritten",
                };
                let diff = if let Some((old, new)) = old.zip(new) {
                    budget = budget.saturating_sub(old.len() + new.len());
                    crate::diff::unified(&old, &new, &entry.path.display().to_string(), 3)
                        .map(|d| d.text)
                        .unwrap_or_default()
                } else {
                    format!(
                        "Binary or large file · {} → {}",
                        before.description(),
                        after.description()
                    )
                };
                item.diffs.push(format!("{label}\n{diff}"));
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
        let reservation = super::shared::Reservation::take(
            preview
                .epochs
                .iter()
                .flat_map(|e| e.entries.iter().map(Entry::target)),
        )
        .map_err(io::Error::other)?;
        let history = matches!(preview.selection, Selection::History(_));
        if self.inspect_undo(preview.selection.clone())? != *preview {
            return Err(io::Error::other(if history {
                "The checkpoints or files changed. Select the question again."
            } else {
                "The checkpoints or files changed. Run /undo again to review them."
            }));
        }
        self.backup_targets(preview)
            .map_err(|e| io::Error::other(format!("Backup failed · no files changed · {e}")))?;
        if self.inspect_undo(preview.selection.clone())? != *preview {
            return Err(io::Error::other(
                "Files changed during backup. Review again.",
            ));
        }
        let recovery = self.recoveries();
        let store = if matches!(preview.selection, Selection::Recovery(_)) {
            &recovery
        } else {
            &self.store
        };
        let mut replayed = Vec::new();
        for item in &preview.epochs {
            let done = store.replay_entries(item.epoch, &item.entries);
            let failed = !done.failed.is_empty();
            replayed.push((item.epoch, done));
            if failed {
                let completed: Vec<_> = replayed
                    .iter()
                    .flat_map(|(_, d)| d.restored.iter().chain(&d.removed))
                    .collect();
                let remaining: Vec<_> = preview
                    .epochs
                    .iter()
                    .flat_map(|e| &e.paths)
                    .filter(|path| !completed.contains(path))
                    .collect();
                return Err(io::Error::other(format!(
                    "Completed {completed:?} · Failed or pending {remaining:?} · /undo restore"
                )));
            }
        }
        for item in &preview.epochs {
            std::fs::write(store.epoch_dir(item.epoch).join(UNDONE_MARKER), b"").map_err(|e| {
                io::Error::other(format!(
                    "Files restored, checkpoint {} marker failed · {e} · /undo restore",
                    item.epoch
                ))
            })?;
        }
        reservation.forget();
        Ok(replayed)
    }
}
