//! Creating a project is explicit. Closing a session never removes its files.
use std::path::{Path, PathBuf};
use std::process::Command;

pub(super) fn create(
    source: &Path,
    target: &Path,
    sandbox: Option<&str>,
) -> Result<PathBuf, String> {
    let source = std::path::absolute(source).map_err(|e| e.to_string())?;
    let target = source.join(target);
    if !target.is_absolute()
        || target.file_name().is_none()
        || target
            .components()
            .any(|c| c.as_os_str().eq_ignore_ascii_case(".git"))
    {
        return Err("Choose a new worktree directory outside Git metadata.".into());
    }
    match std::fs::symlink_metadata(&target) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Ok(_) => {
            return Err(format!(
                "Worktree destination already exists · {}",
                target.display()
            ))
        }
        Err(e) => return Err(format!("Cannot inspect worktree destination · {e}")),
    }
    if let Some(root) = sandbox.map(Path::new).filter(|root| root.is_absolute()) {
        crate::tools::file::ensure_sandbox(Some(root), &target).map_err(|e| e.0)?;
    }
    // Use the selected repository's HEAD. No branch names, shell expansion,
    // force flags or untracked files from the original checkout are involved.
    let result = Command::new("git")
        .current_dir(&source)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .args(["-c", "core.hooksPath=", "worktree", "add", "--detach", "--"])
        .arg(&target)
        .arg("HEAD")
        .output()
        .map_err(|e| format!("Cannot launch Git · {e}"))?;
    if !result.status.success() {
        let reason = String::from_utf8_lossy(&result.stderr);
        return Err(format!(
            "Cannot create worktree · {} · {}",
            target.display(),
            super::theme::sanitize_terminal(reason.trim())
        ));
    }
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_a_detached_checkout_without_copying_or_cleaning_local_edits() {
        let base = std::env::temp_dir().join(format!(
            "kazi-worktree-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let repo = base.join("source");
        let dest = base.join("linked checkout");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            Command::new("git")
                .current_dir(dir)
                .args(args)
                .output()
                .unwrap()
        };
        assert!(git(&repo, &["init", "-q"]).status.success());
        std::fs::write(repo.join("file"), "original").unwrap();
        assert!(git(&repo, &["add", "file"]).status.success());
        assert!(git(
            &repo,
            &[
                "-c",
                "user.name=Kazi",
                "-c",
                "user.email=test@localhost",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "base"
            ]
        )
        .status
        .success());
        std::fs::write(repo.join("file"), "local edit").unwrap();
        assert!(create(&repo, &dest, repo.to_str()).is_err());
        assert!(!dest.exists());
        let linked = create(&repo, &dest, base.to_str()).unwrap();
        assert_eq!(
            std::fs::read_to_string(linked.join("file")).unwrap(),
            "original"
        );
        assert!(!git(&linked, &["symbolic-ref", "-q", "HEAD"])
            .status
            .success());
        std::fs::write(dest.join("file"), "independent edit").unwrap();
        assert!(create(&repo, &dest, None).is_err());
        assert_eq!(
            std::fs::read_to_string(dest.join("file")).unwrap(),
            "independent edit"
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("file")).unwrap(),
            "local edit"
        );
        std::fs::remove_dir_all(base).unwrap();
    }
}
