use super::*;
use std::fs;
use std::process::Command;

const FILE: &str = "src/中文 name.txt";

struct Repo(PathBuf);
impl Repo {
    fn new() -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = crate::agent::tests::scratch()
            .join(format!("review-{}", NEXT.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir_all(path.join("src")).unwrap();
        let repo = Repo(path);
        repo.git(&["init", "-q"]);
        repo.git(&["config", "core.autocrlf", "false"]);
        repo.write("first\r\nbefore\r\nlast");
        repo.git(&["add", "--", FILE]);
        repo.git(&["commit", "-qm", "first"]);
        repo.git(&["branch", "review-base"]);
        repo
    }
    fn write(&self, text: &str) {
        fs::write(self.0.join(FILE), text).unwrap();
    }
    fn git(&self, args: &[&str]) -> String {
        let output = Command::new("git")
            .current_dir(&self.0)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_COMMON_DIR")
            .env_remove("GIT_OBJECT_DIRECTORY")
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@localhost",
                "-c",
                "core.hooksPath=",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }
}
impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn contains(s: &Snapshot, token: &str) -> bool {
    s.lines.iter().any(|r| r.text.contains(token))
}

#[test]
fn stages_are_separate_and_fixes_only_prepare_a_verified_working_copy_change() {
    let repo = Repo::new();
    assert!(snapshot(&repo.0, "staged")
        .unwrap_err()
        .contains("No changes"));
    fs::write(repo.0.join("private"), "SECRET").unwrap();
    repo.write("first\r\nstaged\r\nlast");
    repo.git(&["add", "--", FILE]);
    let index = repo.git(&["ls-files", "--stage"]);
    let before = "first\r\nstaged\r\nDEBUG";
    repo.write(before);
    let s = snapshot(&repo.0.join("src"), "staged").unwrap();
    assert!(contains(&s, "+staged") && !contains(&s, "DEBUG"));
    let u = snapshot(&repo.0, "unstaged").unwrap();
    assert!(contains(&u, "+DEBUG") && !contains(&u, "-before"));
    let both = snapshot(&repo.0, "worktree").unwrap();
    assert!(contains(&both, "=== Staged") && contains(&both, "=== Unstaged"));
    assert!(!contains(&both, "SECRET"));
    let n = s.lines.iter().position(|r| r.text == "+staged").unwrap();
    assert_eq!(s.lines[n].path, FILE);
    assert_eq!(s.lines[n].number, Some(2));
    assert_eq!(s.lines[n - 1].number, None);
    assert!(replacement(&s, n, "wrong", "fixed").is_err());
    assert!(replacement(&s, n, "staged", "x\ny").is_err());
    assert!(replacement(&s, n - 1, "before", "x").is_err());
    let (path, current, next) = replacement(&s, n, "staged", "fixed").unwrap();
    assert_eq!(current, before);
    assert_eq!(next, "first\r\nfixed\r\nDEBUG");
    assert_eq!(fs::read_to_string(&path).unwrap(), before);
    repo.write(&next);
    assert_eq!(read_current(&s, n, &next).unwrap(), "fixed");
    assert!(read_current(&s, n, before).is_err());
    assert_eq!(repo.git(&["ls-files", "--stage"]), index);
    assert!(fresh(&s).is_ok());
    assert!(fresh(&u).is_err() && fresh(&both).is_err());
    assert!(replacement(&s, n, "staged", "overwrite").is_err());
    repo.git(&["add", "--", FILE]);
    assert!(fresh(&s).is_err());
}

#[test]
fn committed_ranges_pin_revisions_and_never_include_uncommitted_edits() {
    let repo = Repo::new();
    let root = snapshot(&repo.0, "commit HEAD").unwrap();
    assert!(contains(&root, "+before"));
    repo.write("committed\n");
    repo.git(&["commit", "-qam", "next"]);
    let sha = repo.git(&["rev-parse", "HEAD"]);
    repo.write("uncommitted\n");
    for target in ["base review-base".into(), format!("commit {}", sha.trim())] {
        let s = snapshot(&repo.0, &target).unwrap();
        assert!(contains(&s, "+committed"));
        assert!(!contains(&s, "uncommitted"));
    }
    assert!(fresh(&root).is_err());
    for invalid in [
        "base does-not-exist",
        "commit --help",
        "pr -R",
        "pr https://example.com/x/y/pull/8",
        "worktree extra",
    ] {
        assert!(snapshot(&repo.0, invalid).is_err());
    }
}

#[test]
fn patch_counts_real_hunk_rows_handles_quoted_paths_and_rejects_truncation() {
    let body = concat!(
        "diff --git a/name b/name\n",
        "--- a/name\n",
        "+++ \"b/\\344\\270\\255 name\"\n",
        "@@ -2,2 +2,3 @@ fn\n",
        " ctx\n--- a/not-a-header\n+++ b/not-a-header\n+\n",
        "@@ -90,0 +92 @@\n+tail\n\\ No newline at end of file\n"
    );
    let mut rows = Vec::new();
    assert_eq!(patch::parse(body, &mut rows).unwrap(), (1, 3, 1));
    assert!(rows.iter().all(|r| r.path == "中 name"));
    assert_eq!(rows[5].number, None);
    assert_eq!(rows[6].number, Some(3));
    assert_eq!(rows[9].number, Some(92));
    assert!(patch::parse(body.split("+tail").next().unwrap(), &mut vec![]).is_err());
    assert!(patch::parse(&"+x\n".repeat(LINE_LIMIT + 1), &mut vec![]).is_err());
    assert!(valid_pr("13") && valid_pr("https://github.com/a-b/c.d/pull/43"));
    assert!(!valid_pr("0") && !valid_pr("https://github.com/a/b/pull/1?x=secret"));
}

#[test]
fn post_fix_location_refuses_git_metadata_traversal_and_replaced_paths() {
    let repo = Repo::new();
    let mut s = snapshot(&repo.0, "commit HEAD").unwrap();
    let i = s.lines.iter().position(|r| r.text == "+before").unwrap();
    let original = "first\r\nbefore\r\nlast";
    assert_eq!(read_current(&s, i, original).unwrap(), "before");
    for bad in [
        ".git/HEAD",
        "../outside.txt",
        "/etc/passwd",
        "C:/outside.txt",
    ] {
        s.lines[i].path = bad.into();
        assert!(read_current(&s, i, original)
            .unwrap_err()
            .contains("regular project file"));
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(FILE, repo.0.join("linked")).unwrap();
        s.lines[i].path = "linked".into();
        assert!(read_current(&s, i, original).is_err());
    }
}
