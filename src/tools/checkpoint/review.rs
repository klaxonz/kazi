//! A review owns the exact inputs to a file operation, including both ends
//! of a move. No filesystem changes are made until this batch is submitted.
use super::{read_task_file, Checkpointing, FileState, MAX_DIFF_BYTES};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewBase {
    from: Option<PathBuf>,
    source: Option<FileState>,
    target: Option<FileState>,
    tree: BTreeMap<PathBuf, FileState>,
    overwrite: bool,
}

#[derive(Debug, Clone, Default)]
pub struct StagedChange {
    pub tool: String,
    /// The destination of a move or the single path of any other operation.
    pub path: PathBuf,
    pub before: Option<String>,
    pub after: String,
    pub base: ReviewBase,
    pub shared_conflict: bool,
}

fn inspect(path: &Path, allow_directory: bool) -> Result<(FileState, Option<String>), String> {
    for ancestor in path.ancestors().filter(|p| !p.as_os_str().is_empty()) {
        match fs::symlink_metadata(ancestor) {
            Ok(meta) if meta.is_symlink() => {
                return Err(format!("{} traverses a symbolic link", path.display()))
            }
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(format!("cannot check {}: {e}", path.display())),
        }
    }
    match read_task_file(path, MAX_DIFF_BYTES as usize) {
        Ok((FileState::Missing, _)) => Ok((FileState::Missing, None)),
        Ok((FileState::Other(kind), _)) if kind != "directory" || !allow_directory => {
            Err(format!("cannot review {kind} at {}", path.display()))
        }
        Ok(snapshot) => Ok(snapshot),
        Err(e) => Err(format!("cannot check {}: {e}", path.display())),
    }
}

fn tree(root: &Path) -> Result<BTreeMap<PathBuf, FileState>, String> {
    let mut result = BTreeMap::new();
    let mut pending = vec![root.to_owned()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).map_err(|e| e.to_string())? {
            let path = entry.map_err(|e| e.to_string())?.path();
            let (state, _) = inspect(&path, true)?;
            if matches!(state, FileState::Other(_)) {
                pending.push(path.clone());
            }
            result.insert(path.strip_prefix(root).unwrap().to_owned(), state);
        }
    }
    Ok(result)
}

impl StagedChange {
    pub(crate) fn plan(
        tool: &str,
        path: PathBuf,
        after: String,
        from: Option<PathBuf>,
        overwrite: bool,
    ) -> Result<Self, String> {
        let mut item = Self {
            tool: tool.to_owned(),
            path,
            after,
            base: ReviewBase {
                from,
                overwrite,
                ..Default::default()
            },
            ..Default::default()
        };
        item.refresh()?;
        Ok(item)
    }

    pub(crate) fn source(&self) -> Option<&Path> {
        self.base.from.as_deref()
    }

    pub(crate) fn is_text_edit(&self) -> bool {
        matches!(self.tool.as_str(), "write_file" | "apply_patch")
    }

    pub(crate) fn refresh(&mut self) -> Result<bool, String> {
        let (target, before) = inspect(&self.path, false)?;
        if self.is_text_edit() {
            if target != FileState::Missing && before.is_none() {
                return Err(format!(
                    "cannot review {} as UTF-8 text within the file size limit",
                    self.path.display()
                ));
            }
            let changed = before != self.before;
            self.before = before;
            return Ok(changed);
        }
        let mut base = ReviewBase {
            target: Some(target.clone()),
            from: self.base.from.clone(),
            overwrite: self.base.overwrite,
            ..Default::default()
        };
        match self.tool.as_str() {
            "delete_file" if target == FileState::Missing => {
                return Err(format!("{} no longer exists", self.path.display()))
            }
            "delete_file" => (),
            "move_file" => {
                let from = self.source().ok_or("move source missing")?;
                if target != FileState::Missing && !base.overwrite {
                    return Err(format!(
                        "{} already exists. Overwrite was not requested.",
                        self.path.display()
                    ));
                }
                if self.path.starts_with(from) || from.starts_with(&self.path) {
                    return Err("The two move paths overlap.".into());
                }
                let (source, text) = inspect(from, true)?;
                if source == FileState::Missing {
                    return Err(format!("{} no longer exists", from.display()));
                }
                if let FileState::Other(_) = source {
                    if target != FileState::Missing {
                        return Err("A directory move requires an unused destination.".into());
                    }
                    base.tree = tree(from)?;
                }
                base.source = Some(source);
                self.after = text.unwrap_or_default();
            }
            _ => return Err("Unknown file operation.".into()),
        }
        let changed = base != self.base;
        self.before = before;
        self.base = base;
        Ok(changed)
    }

    pub(crate) fn verify_base(&self) -> Result<(), String> {
        if self.clone().refresh()? {
            return Err(format!("{} changed during review", self.path.display()));
        }
        Ok(())
    }

    pub(crate) fn kind(&self) -> &'static str {
        match self.tool.as_str() {
            "delete_file" => "Delete",
            "move_file" if self.base.target != Some(FileState::Missing) => "Move + overwrite",
            "move_file" if self.source().and_then(Path::parent) == self.path.parent() => "Rename",
            "move_file" => "Move",
            _ if self.before.is_none() => "Create",
            "apply_patch" => "Modify",
            _ => "Overwrite",
        }
    }

    pub fn display_path(&self, cwd: &Path) -> String {
        let label = |path: &Path| path.strip_prefix(cwd).unwrap_or(path).display().to_string();
        if let Some(from) = self.source() {
            format!("{} -> {}", label(from), label(&self.path))
        } else {
            label(&self.path)
        }
    }

    pub fn diff(&self, _cwd: &Path) -> Option<crate::diff::UnifiedDiff> {
        let mut diff =
            crate::diff::review_diff(self.before.as_deref().unwrap_or_default(), &self.after);
        if !self.is_text_edit() {
            let summary = if let Some(source) = &self.base.source {
                let old = self.base.target.as_ref()?.description();
                if matches!(source, FileState::Other(_)) {
                    let mut lines = vec![format!(
                        "Move directory with {} entries. Undo covers files only.",
                        self.base.tree.len()
                    )];
                    lines.extend(self.base.tree.keys().map(|p| p.display().to_string()));
                    lines.join("\n")
                } else {
                    format!(
                        "Remove source after moving {}. Destination before move: {old}.",
                        source.description()
                    )
                }
            } else {
                format!("Delete {}.", self.base.target.as_ref()?.description())
            };
            let d = diff.get_or_insert_with(|| crate::diff::UnifiedDiff {
                text: String::new(),
                added: 0,
                removed: 0,
            });
            d.text = format!("{summary}\n{}", d.text);
        }
        diff
    }

    pub fn counts(&self, cwd: &Path) -> (usize, usize) {
        self.diff(cwd)
            .map(|d| (d.added, d.removed))
            .unwrap_or_default()
    }

    pub(crate) fn apply(&self, cp: Option<&Checkpointing>, hunks: &[bool]) -> Result<(), String> {
        let selected = if hunks.is_empty() {
            None
        } else {
            if !self.is_text_edit() {
                return Err("Move and delete require whole-file decisions.".into());
            }
            Some(crate::diff::selected_text(
                self.before.as_deref().unwrap_or_default(),
                &self.after,
                hunks,
            )?)
        };
        self.verify_base()?;
        if let Some(parent) = self.path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent).map_err(|e| format!("cannot create parent dirs: {e}"))?;
        }
        if let Some(cp) = cp {
            if let Some(from) = self.source() {
                if matches!(self.base.source, Some(FileState::Other(_))) {
                    for (rel, state) in &self.base.tree {
                        if matches!(state, FileState::File { .. }) {
                            cp.snapshot(&from.join(rel));
                            cp.snapshot(&self.path.join(rel));
                        }
                    }
                } else {
                    cp.snapshot(from);
                    cp.snapshot(&self.path);
                }
            } else {
                cp.snapshot(&self.path);
            }
        }
        self.verify_base()?;
        let result = if let Some(from) = self.source() {
            fs::rename(from, &self.path)
        } else if self.tool == "delete_file" {
            fs::remove_file(&self.path)
        } else {
            use io::Write;
            let text = selected.as_deref().unwrap_or(&self.after);
            fs::OpenOptions::new()
                .write(true)
                .create_new(self.before.is_none())
                .truncate(self.before.is_some())
                .open(&self.path)
                .and_then(|mut f| f.write_all(text.as_bytes()))
        };
        result.map_err(|e| format!("cannot apply {} to {}: {e}", self.tool, self.path.display()))
    }
}
