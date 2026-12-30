//! A review owns the exact rows it showed. No fetching, checkout, index
//! updates, remote comments or shell interpolation, including on refresh.
use std::path::{Path, PathBuf};

mod command;
mod fix;
mod patch;
#[cfg(test)]
mod tests;

use command::{git, run};
pub(super) use fix::{read_current, replacement};

const BYTE_LIMIT: usize = 256 * 1024;
const LINE_LIMIT: usize = 4000;
const TOO_LARGE: &str = "Review too large (256 KiB or 4000 lines). Choose a smaller range.";
const CHANGED: &str = "Snapshot changed or unavailable. Reopen /review to relocate findings.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Snapshot {
    pub root: PathBuf,
    pub target: String,
    pub comparison: String,
    pub lines: Vec<Row>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Row {
    pub path: String,
    pub number: Option<usize>,
    pub text: String,
}

fn oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn resolve(root: &Path, name: &str) -> Result<String, String> {
    let sha = git(
        root,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{name}^{{commit}}"),
        ],
    )?;
    let sha = sha.trim();
    if !oid(sha) {
        return Err("Git did not resolve a single commit.".into());
    }
    Ok(sha.to_string())
}

fn diff(root: &Path, revisions: &[&str]) -> Result<String, String> {
    let mut args = vec!["diff"];
    args.extend_from_slice(revisions);
    args.extend([
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        "--no-color",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "--no-relative",
        "--unified=3",
        "--ignore-submodules=none",
        "--submodule=short",
        "--",
    ]);
    git(root, &args)
}

fn section(name: &str, text: &str, rows: &mut Vec<Row>) -> Result<(), String> {
    rows.push(Row {
        path: String::new(),
        number: None,
        text: format!(
            "=== {name}{} ===",
            if text.is_empty() {
                " · no changes"
            } else {
                ""
            }
        ),
    });
    patch::parse(text, rows).map(|_| ())
}

pub(super) fn snapshot(cwd: &Path, target: &str) -> Result<Snapshot, String> {
    let top = git(cwd, &["rev-parse", "--show-toplevel"])
        .map_err(|_| "Git repository unavailable. Open a Git working tree.")?;
    let top = top.trim_end_matches(['\r', '\n']);
    if top.is_empty() || top.contains(char::is_control) {
        return Err("Cannot identify the Git working tree.".into());
    }
    let root = Path::new(top)
        .canonicalize()
        .map_err(|_| "Git working directory unavailable.")?;
    if !cwd.canonicalize().is_ok_and(|p| p.starts_with(&root)) {
        return Err("The project is outside the Git working tree.".into());
    }
    let fields = target.split_whitespace().collect::<Vec<_>>();
    let target = fields.join(" ");
    let mut lines = Vec::new();
    let mut plain = String::new();
    let comparison = match fields.as_slice() {
        ["staged"] => {
            plain = diff(&root, &["--cached"])?;
            "Staged · HEAD → index".to_string()
        }
        ["unstaged"] => {
            plain = diff(&root, &[])?;
            "Unstaged · index → working tree (tracked only)".to_string()
        }
        ["worktree"] => {
            let staged = diff(&root, &["--cached"])?;
            let unstaged = diff(&root, &[])?;
            if staged.len() + unstaged.len() > BYTE_LIMIT {
                return Err(TOO_LARGE.into());
            }
            // The index is shared by both comparisons. A concurrent add or
            // reset must not splice two different versions into one review.
            if diff(&root, &["--cached"])? != staged {
                return Err(CHANGED.into());
            }
            if !staged.is_empty() || !unstaged.is_empty() {
                section("Staged · HEAD → index", &staged, &mut lines)?;
                section("Unstaged · index → working tree", &unstaged, &mut lines)?;
            }
            "Worktree · staged and unstaged separately (tracked only)".to_string()
        }
        [kind @ ("base" | "commit"), name]
            if !name.starts_with('-') && !name.contains(char::is_control) =>
        {
            let id = resolve(&root, name)
                .map_err(|_| format!("Git {kind} unavailable. Check the local revision."))?;
            if *kind == "base" {
                let head = resolve(&root, "HEAD")?;
                let base = git(&root, &["merge-base", &id, &head])
                    .map_err(|_| "Base unavailable. No common ancestor with HEAD.")?;
                let base = base.trim();
                if !oid(base) {
                    return Err("Base unavailable. Invalid merge base.".into());
                }
                plain = diff(&root, &[base, &head])?;
                format!("Base {name}...HEAD · {id} · merge base {base} → {head} (committed only)")
            } else {
                let commit = git(&root, &["cat-file", "-p", &id])?;
                let parent = commit
                    .lines()
                    .take_while(|l| !l.is_empty())
                    .find_map(|l| l.strip_prefix("parent "));
                let from = match parent {
                    Some(p) if oid(p) => {
                        plain = diff(&root, &[p, &id])?;
                        p
                    }
                    Some(_) => return Err("Cannot identify the first parent.".into()),
                    None => {
                        plain = git(
                            &root,
                            &[
                                "diff-tree",
                                "--root",
                                "-r",
                                "-p",
                                "--no-commit-id",
                                "--no-ext-diff",
                                "--no-textconv",
                                "--no-renames",
                                "--no-color",
                                "--src-prefix=a/",
                                "--dst-prefix=b/",
                                &id,
                                "--",
                            ],
                        )?;
                        "empty tree"
                    }
                };
                format!("Commit · {from} → {id}")
            }
        }
        ["pr", key] if valid_pr(key) => {
            let pr = view(&root, key)?;
            plain = run(&root, "gh", &["pr", "diff", key, "--color", "never"])?;
            if pr != view(&root, key)? {
                return Err(CHANGED.into());
            }
            let totals = patch::parse(&plain, &mut lines)?;
            plain.clear();
            if totals != (pr.changed_files, pr.additions, pr.deletions) {
                return Err("PR unavailable. Incomplete diff or changed totals.".into());
            }
            pr.comparison()
        }
        _ => {
            return Err(
                "Choose staged, unstaged, worktree, base REF, commit SHA or pr NUMBER/URL.".into(),
            )
        }
    };
    patch::parse(&plain, &mut lines)?;
    if lines.is_empty() {
        return Err(format!("No changes · {comparison}"));
    }
    Ok(Snapshot {
        root,
        target,
        comparison,
        lines,
    })
}

pub(super) fn fresh(s: &Snapshot) -> Result<(), String> {
    if snapshot(&s.root, &s.target).is_ok_and(|now| now == *s) {
        Ok(())
    } else {
        Err(CHANGED.into())
    }
}

fn valid_pr(value: &str) -> bool {
    fn number(n: &str) -> bool {
        n.bytes().all(|b| b.is_ascii_digit()) && n.parse::<u64>().is_ok_and(|n| n > 0)
    }
    if number(value) {
        return true;
    }
    let Some(path) = value.strip_prefix("https://github.com/") else {
        return false;
    };
    let valid = |s: &str| {
        !matches!(s, "" | "." | "..")
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
    };
    matches!(path.trim_end_matches('/').split('/').collect::<Vec<_>>().as_slice(),
        [owner, repo, "pull", n] if valid(owner) && valid(repo) && number(n))
}

#[derive(serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct Pull {
    url: String,
    #[serde(rename = "baseRefOid")]
    base: String,
    #[serde(rename = "headRefOid")]
    head: String,
    changed_files: usize,
    additions: usize,
    deletions: usize,
}

impl Pull {
    fn comparison(&self) -> String {
        format!("PR {} · {}...{}", self.url, self.base, self.head)
    }
}

fn view(root: &Path, key: &str) -> Result<Pull, String> {
    let json = run(
        root,
        "gh",
        &[
            "pr",
            "view",
            key,
            "--json",
            "baseRefOid,headRefOid,url,changedFiles,additions,deletions",
        ],
    )?;
    let pr: Pull =
        serde_json::from_str(&json).map_err(|_| "PR unavailable. Missing comparison metadata.")?;
    let url = pr.url.trim_end_matches('/');
    if !oid(&pr.head)
        || !oid(&pr.base)
        || !url.starts_with("https://")
        || !valid_pr(url)
        || !(url.eq_ignore_ascii_case(key.trim_end_matches('/'))
            || url.rsplit('/').next() == Some(key))
    {
        return Err("PR unavailable. Unexpected comparison metadata.".into());
    }
    Ok(pr)
}
