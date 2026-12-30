//! Short project names for the status line only. Keep all actions and
//! confirmations bound to the original absolute working directory.
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

#[derive(Default)]
pub(super) struct Projects {
    known: HashSet<PathBuf>,
    labels: HashMap<String, String>,
}

pub(super) fn leaf(cwd: &str) -> &str {
    Path::new(cwd)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(cwd)
}

fn project_path(cwd: &str) -> PathBuf {
    #[cfg(windows)]
    if let Some(unc) = cwd.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{unc}"));
    }
    #[cfg(windows)]
    let cwd = cwd.strip_prefix(r"\\?\").unwrap_or(cwd);
    PathBuf::from(cwd)
}

fn key(path: &Path) -> PathBuf {
    #[cfg(windows)]
    return PathBuf::from(path.to_string_lossy().to_lowercase());
    #[cfg(not(windows))]
    path.to_owned()
}

impl Projects {
    pub(super) fn remember(&mut self, cwd: &str) {
        if !cwd.is_empty() && self.known.insert(key(&project_path(cwd))) {
            self.labels.clear();
        }
    }

    pub(super) fn label(&mut self, cwd: &str) -> &str {
        self.labels.entry(cwd.to_owned()).or_insert_with(|| {
            let path = project_path(cwd);
            let id = key(&path);
            // One more component than the longest shared suffix identifies
            // this project, including across worktrees or different drives.
            let shared = self
                .known
                .iter()
                .filter(|other| **other != id)
                .map(|other| {
                    id.components()
                        .rev()
                        .zip(other.components().rev())
                        .take_while(|(a, b)| a == b)
                        .count()
                })
                .max()
                .unwrap_or_default();
            let parts: Vec<_> = path.components().collect();
            let mut start = parts.len().saturating_sub(shared + 1);
            if parts
                .get(start)
                .is_some_and(|c| matches!(c, std::path::Component::RootDir))
            {
                start = 0;
            }
            parts[start..]
                .iter()
                .collect::<PathBuf>()
                .display()
                .to_string()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reveal_only_enough_parents_to_distinguish_a_new_project() {
        let mut projects = Projects::default();
        projects.remember("/work/server/");
        projects.remember("/work/./server");
        assert_eq!(projects.label("/work/server"), "server");
        projects.remember("/branches/feature/server");
        assert_eq!(
            projects.label("/work/server"),
            Path::new("work").join("server").to_string_lossy()
        );
        projects.remember("/branches/release/feature/server");
        assert_eq!(
            projects.label("/branches/feature/server"),
            Path::new("branches")
                .join("feature")
                .join("server")
                .to_string_lossy()
        );
        assert_eq!(
            projects.label("/branches/release/feature/server"),
            Path::new("release")
                .join("feature")
                .join("server")
                .to_string_lossy()
        );
        assert_eq!(
            projects.label("/server"),
            std::path::MAIN_SEPARATOR.to_string() + "server"
        );
        assert_eq!(projects.label("/branches/tool"), "tool");
    }

    #[cfg(windows)]
    #[test]
    fn verbatim_windows_paths_match_regular_ones_and_drives_can_disambiguate() {
        let mut projects = Projects::default();
        projects.remember(r"\\?\C:\Code\Kazi");
        assert_eq!(projects.label("c:/code/kazi"), "kazi");
        projects.remember(r"D:\Code\Kazi");
        assert_eq!(projects.label(r"\\?\C:\Code\Kazi"), r"C:\Code\Kazi");
        assert_eq!(projects.label(r"C:\"), r"C:\");
    }
}
