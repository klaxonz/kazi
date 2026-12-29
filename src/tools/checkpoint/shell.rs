//! Bounded comparison around foreground commands. Only save changed files.
//! A missing scan entry is never evidence that the file did not exist.
use super::{resolved_file_path, Checkpointing, Entry};
use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

const FILE_LIMIT: u64 = 1024 * 1024;
const BUDGET: usize = 16 * 1024 * 1024;
const MAX_ENTRIES: usize = 2048;

struct Image {
    bytes: Vec<u8>,
    permissions: fs::Permissions,
}
pub(crate) struct Scan {
    root: PathBuf,
    files: BTreeMap<PathBuf, Option<Image>>,
    complete: bool,
    watch: Option<super::shared::ShellWatch>,
}

impl Scan {
    pub(crate) fn capture(root: &Path) -> Option<Self> {
        let root = root.canonicalize().ok()?;
        let watch = super::shared::ShellWatch::start(&root);
        Some(Self::read(root, Some(watch)))
    }

    fn read(root: PathBuf, watch: Option<super::shared::ShellWatch>) -> Self {
        let mut left = BUDGET;
        let mut count = 0;
        let mut complete = true;
        let mut files = BTreeMap::new();
        let mut dirs = VecDeque::from([root.clone()]);
        'scan: while let Some(dir) = dirs.pop_front() {
            let Ok(entries) = fs::read_dir(dir) else {
                complete = false;
                continue;
            };
            for entry in entries {
                count += 1;
                if count > MAX_ENTRIES {
                    complete = false;
                    break 'scan;
                }
                let Ok(entry) = entry else {
                    complete = false;
                    continue;
                };
                let path = entry.path();
                let Ok(meta) = fs::symlink_metadata(&path) else {
                    complete = false;
                    continue;
                };
                #[cfg(windows)]
                let link = {
                    use std::os::windows::fs::MetadataExt;
                    meta.file_attributes() & 0x400 != 0
                };
                #[cfg(not(windows))]
                let link = meta.is_symlink();
                if link {
                    complete = false;
                    continue;
                }
                if meta.is_dir() {
                    if !matches!(
                        entry.file_name().to_str(),
                        Some(
                            ".git" | "target" | "node_modules" | ".venv" | ".kazi" | "__pycache__"
                        )
                    ) {
                        dirs.push_back(path);
                    }
                    continue;
                }
                let image =
                    if meta.is_file() && meta.len() <= FILE_LIMIT && meta.len() <= left as u64 {
                        let mut bytes = Vec::new();
                        fs::File::open(&path)
                            .and_then(|f| f.take(FILE_LIMIT + 1).read_to_end(&mut bytes))
                            .ok()
                            .filter(|&n| n == meta.len() as usize)
                            .map(|n| {
                                left -= n;
                                Image {
                                    bytes,
                                    permissions: meta.permissions(),
                                }
                            })
                    } else {
                        None
                    };
                files.insert(path, image);
            }
        }
        Self {
            root,
            files,
            complete,
            watch,
        }
    }

    pub(crate) fn finish(self, cp: &Checkpointing) -> String {
        if !self.root.is_dir() {
            return "Scan unavailable · shell effects untracked".into();
        }
        let after = Self::read(self.root.clone(), None);
        let mut saved = 0;
        let mut skipped = 0;
        let mut failed = 0;
        let mut ambiguous = 0;
        let mut record = |path: &Path, before: Option<&Image>| {
            let Some(_claim) = self.watch.as_ref().and_then(|watch| watch.reserve(path)) else {
                ambiguous += 1;
                return;
            };
            if cp.save_shell_image(path, before).is_ok() {
                cp.remember_write(path);
                saved += 1;
            } else {
                failed += 1;
            }
        };
        for (path, image) in &self.files {
            let Some(image) = image else {
                skipped += 1;
                continue;
            };
            match after.files.get(path) {
                Some(Some(new)) if new.bytes != image.bytes => record(path, Some(image)),
                Some(Some(_)) => {}
                None if matches!(fs::symlink_metadata(path),Err(e) if e.kind()==io::ErrorKind::NotFound) => {
                    record(path, Some(image))
                }
                _ => skipped += 1,
            }
        }
        for (path, image) in after.files {
            if !self.files.contains_key(&path) {
                if self.complete && image.is_some() {
                    record(&path, None);
                } else {
                    skipped += 1;
                }
            }
        }
        if ambiguous > 0 {
            return format!("{saved} file(s) checkpointed for /undo · partial scan · {ambiguous} concurrent change(s) excluded because ownership was unclear");
        }
        let coverage = if self.complete && after.complete && skipped + failed == 0 {
            "limited"
        } else {
            "partial"
        };
        format!("{saved} file(s) checkpointed for /undo · {coverage} scan · outside, excluded and concurrent effects not reliably tracked")
    }
}

impl Checkpointing {
    fn save_shell_image(&self, path: &Path, before: Option<&Image>) -> io::Result<()> {
        let epoch = self
            .current_epoch()
            .ok_or_else(|| io::Error::other("no active epoch"))?;
        let _lock = self
            .store
            .write_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = self.store.epoch_dir(epoch);
        fs::create_dir_all(dir.join("files"))?;
        let manifest = dir.join("manifest.jsonl");
        let idx = match fs::read_to_string(&manifest) {
            Ok(text) => text.lines().count(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
            Err(e) => return Err(e),
        };
        if resolved_file_path(path).as_deref() != Some(path) || path.to_str().is_none() {
            return Err(io::Error::other("path changed during command"));
        }
        let backup = if let Some(image) = before {
            let rel = PathBuf::from("files").join(idx.to_string());
            let mut file = fs::File::create_new(dir.join(&rel))?;
            file.write_all(&image.bytes)?;
            file.set_permissions(image.permissions.clone())?;
            Some(rel)
        } else {
            None
        };
        let entry = Entry {
            path: path.to_path_buf(),
            receipt_path: Some(path.to_path_buf()),
            existed: before.is_some(),
            backup,
        };
        let mut f = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(manifest)?;
        writeln!(f, "{}", serde_json::to_string(&entry)?)
    }
}
