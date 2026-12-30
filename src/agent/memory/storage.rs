//! One private document allows a scope change to be a single atomic rename.
//! A read never creates files, directories or lock files.
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{duplicate, validate, Entry, Scope};

const CORRUPT: &str = "Personal memory is unreadable or has an unsupported format. File preserved.";
const UNSAFE: &str = "Memory requires a private state directory outside the project.";
const CHANGED: &str = "Preference changed in another session. Reopen /memory before saving.";
const MAX_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    project: Option<String>,
    entry: Entry,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Book {
    version: u32,
    entries: Vec<Record>,
}

pub(super) struct Store {
    dir: PathBuf,
    project: String,
    protected: Option<PathBuf>,
}

fn metadata(path: &Path) -> Result<Option<fs::Metadata>, String> {
    match fs::symlink_metadata(path) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err("Cannot inspect personal memory location.".into()),
    }
}

fn link(m: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        m.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    m.is_symlink()
}

fn regular(path: &Path) -> Result<bool, String> {
    let Some(m) = metadata(path)? else {
        return Ok(false);
    };
    if !m.is_file() || link(&m) {
        return Err(UNSAFE.into());
    }
    Ok(true)
}

impl Store {
    pub(super) fn new(cwd: &Path) -> Result<Self, String> {
        let dir = crate::config::state_dir().ok_or("No local state directory.")?;
        Self::at(cwd, &dir)
    }

    pub(super) fn at(cwd: &Path, state: &Path) -> Result<Self, String> {
        if !state.is_absolute() || state.components().any(|c| c == Component::ParentDir) {
            return Err(UNSAFE.into());
        }
        let cwd = cwd
            .canonicalize()
            .map_err(|_| "Cannot identify the current project.")?;
        if !cwd.is_dir() {
            return Err("Cannot identify the current project.".into());
        }
        let mut git = None;
        for dir in cwd.ancestors() {
            // Worktrees and submodules have a .git file rather than a directory.
            if metadata(&dir.join(".git"))?.is_some() {
                git = Some(dir);
                break;
            }
        }
        let root = git.unwrap_or(&cwd);
        let digest =
            ring::digest::digest(&ring::digest::SHA256, root.as_os_str().as_encoded_bytes());
        use base64::Engine;
        let project = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest.as_ref());
        // Starting in the user's home outside a repository is valid even
        // when the platform's default application-data folder is below it.
        let home = git.is_none()
            && dirs::home_dir()
                .and_then(|p| p.canonicalize().ok())
                .as_deref()
                == Some(root);
        Ok(Self {
            dir: state.join("personal"),
            project,
            protected: (!home).then(|| root.to_path_buf()),
        })
    }

    fn check_dir(&self) -> Result<(), String> {
        // Check the nearest existing parent before creating ANY directory.
        // Canonicalizing that ancestor also catches symlinked state roots.
        for dir in self.dir.ancestors() {
            let Some(m) = metadata(dir)? else { continue };
            if dir == self.dir && (!m.is_dir() || link(&m)) {
                return Err(UNSAFE.into());
            }
            let resolved = dir.canonicalize().map_err(|_| UNSAFE)?;
            if self
                .protected
                .as_ref()
                .is_some_and(|root| resolved.starts_with(root))
            {
                return Err(UNSAFE.into());
            }
            return Ok(());
        }
        Err(UNSAFE.into())
    }

    fn read(&self) -> Result<Book, String> {
        let path = self.dir.join("memory.json");
        if !regular(&path)? {
            return Ok(Book {
                version: 1,
                entries: vec![],
            });
        }
        self.check_dir()?;
        let mut bytes = Vec::new();
        fs::File::open(&path)
            .map_err(|_| CORRUPT)?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| CORRUPT)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(CORRUPT.into());
        }
        let book: Book = serde_json::from_slice(&bytes).map_err(|_| CORRUPT)?;
        let mut ids = std::collections::HashSet::new();
        if book.version != 1
            || book.entries.iter().any(|r| {
                !ids.insert(r.entry.id)
                    || validate(&r.entry).is_err()
                    || match (&r.entry.scope, &r.project) {
                        (Scope::Project, Some(p)) => p.len() != 43,
                        (Scope::Global, None) => false,
                        _ => true,
                    }
            })
        {
            return Err(CORRUPT.into());
        }
        Ok(book)
    }

    fn visible(&self, record: &Record) -> bool {
        record.project.as_ref().is_none_or(|id| id == &self.project)
    }

    pub(super) fn load(&self) -> Result<Vec<Entry>, String> {
        self.check_dir()?;
        Ok(self
            .read()?
            .entries
            .into_iter()
            .filter(|r| self.visible(r))
            .map(|r| r.entry)
            .collect())
    }

    fn lock(&self) -> Result<fs::File, String> {
        self.check_dir()?;
        let mut dir = fs::DirBuilder::new();
        let mut file = fs::OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
            dir.mode(0o700);
            file.mode(0o600);
        }
        dir.recursive(true)
            .create(&self.dir)
            .map_err(|_| "Cannot create the private memory directory.")?;
        self.check_dir()?;
        let path = self.dir.join("memory.lock");
        regular(&path)?;
        let lock = file
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(|_| "Cannot open the personal memory lock.")?;
        fs2::FileExt::lock_exclusive(&lock).map_err(|_| "Cannot lock personal memory.")?;
        Ok(lock)
    }

    pub(super) fn change(
        &self,
        previous: Option<&Entry>,
        next: Option<Entry>,
    ) -> Result<(), String> {
        if let Some(entry) = &next {
            validate(entry)?;
        }
        let _guard = self.lock()?;
        let mut book = self.read()?;
        let position = if let Some(old) = previous {
            let index = book
                .entries
                .iter()
                .position(|r| self.visible(r) && r.entry == *old)
                .ok_or(CHANGED)?;
            if next.as_ref().is_some_and(|next| next.id != old.id) {
                return Err(CHANGED.into());
            }
            book.entries.remove(index);
            index
        } else {
            book.entries.len()
        };
        if let Some(entry) = next {
            if book.entries.iter().any(|r| r.entry.id == entry.id) {
                return Err(CHANGED.into());
            }
            if book
                .entries
                .iter()
                .filter(|r| self.visible(r))
                .any(|r| duplicate(std::slice::from_ref(&r.entry), &entry).is_some())
            {
                return Err("A matching preference already exists. Review the original in /memory before updating.".into());
            }
            let project = (entry.scope == Scope::Project).then(|| self.project.clone());
            book.entries.insert(position, Record { project, entry });
        }
        let bytes =
            serde_json::to_vec_pretty(&book).map_err(|_| "Cannot encode personal memory.")?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err("Personal memory exceeds the 4 MiB storage limit.".into());
        }
        self.check_dir()?;
        crate::agent::session::replace_file(&self.dir.join("memory.json"), &bytes)
            .map_err(|_| "Cannot save personal memory. Original file preserved.".into())
    }
}
