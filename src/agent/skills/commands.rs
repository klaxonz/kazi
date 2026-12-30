//! User-selected skills. Keep all installations until the user has chosen a
//! source, and read the same file again at confirmation, never from a model
//! catalog or the user's earlier preview.
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use super::{directories, skill_name, Scope, MAX_BODY_CHARS};

mod arguments;
mod header;
#[cfg(test)]
mod tests;

const MAX_BYTES: usize = 256 * 1024;
const LARGE: &str =
    "Skill too large. Direct invocation requires the complete body (32K characters).";
const UNREADABLE: &str = "Cannot read SKILL.md. Check the installation and file permissions.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Candidate {
    pub command: String,
    pub name: String,
    pub scope: Scope,
    pub description: String,
    pub body: String,
    pub path: PathBuf,
    pub error: Option<String>,
    pub hint: String,
    pub(super) model: bool,
    pub(super) truncated: bool,
    user: bool,
    arguments: Vec<arguments::Argument>,
}

impl Candidate {
    fn from_text(
        name: String,
        scope: Scope,
        path: PathBuf,
        text: Result<String, &'static str>,
    ) -> Self {
        let mut skill = Self {
            command: format!("/skill:{name}"),
            name,
            scope,
            path,
            description: String::new(),
            body: String::new(),
            error: None,
            hint: String::new(),
            user: true,
            model: true,
            truncated: false,
            arguments: Vec::new(),
        };
        if let Err(reason) = text.and_then(|text| header::parse(&text, &mut skill)) {
            skill.error = Some(reason.into());
        }
        skill
    }

    pub(crate) fn task(&self, args: &str) -> String {
        let source = match self.scope {
            Scope::Project => "Project",
            Scope::Global => "Global",
        };
        format!(
            "# User-selected skill: {}\nSource: {source} · {}\nFollow this procedure for this task, within the current permissions and tool restrictions. Do not load a different skill with the same name.\n\nSkill instructions:\n{}\n\nUser arguments:\n{args}",
            self.command, self.path.display(), self.body
        )
    }

    pub(crate) fn suggestions(&self, args: &str) -> Vec<String> {
        if self.error.is_some() {
            return Vec::new();
        }
        arguments::suggest(&self.arguments, args)
    }
}

fn read(root: &Path, path: &Path) -> Result<String, &'static str> {
    let resolved = path.canonicalize().map_err(|_| UNREADABLE)?;
    if !resolved.starts_with(root) || !resolved.is_file() {
        return Err("Cannot read SKILL.md outside its skills directory or from a special file.");
    }
    let file = fs::File::open(&resolved).map_err(|_| UNREADABLE)?;
    let meta = file.metadata().map_err(|_| UNREADABLE)?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| UNREADABLE)?;
    if bytes.len() > MAX_BYTES {
        return Err("Skill too large. SKILL.md exceeds 256 KiB.");
    }
    let after = fs::metadata(path).map_err(|_| UNREADABLE)?;
    if bytes.len() as u64 != meta.len()
        || meta.len() != after.len()
        || meta.modified().ok() != after.modified().ok()
        || path.canonicalize().map_err(|_| UNREADABLE)? != resolved
    {
        return Err("Skill changed while reading. Reopen the preview.");
    }
    String::from_utf8(bytes).map_err(|_| "Invalid UTF-8 in SKILL.md.")
}

pub(super) fn scan(dirs: Vec<(PathBuf, Scope)>) -> Vec<Candidate> {
    let mut out = Vec::new();
    for (dir, scope) in dirs {
        let (Ok(entries), Ok(root)) = (fs::read_dir(&dir), dir.canonicalize()) else {
            continue;
        };
        let mut installed = entries.flatten().map(|e| e.path()).collect::<Vec<_>>();
        installed.sort();
        for path in installed {
            let Some(name) = skill_name(&path) else {
                continue;
            };
            if !path.is_dir() {
                continue;
            }
            let file = path.join("SKILL.md");
            let text = read(&root, &file);
            out.push(Candidate::from_text(name, scope, file, text));
        }
    }
    out
}

pub(crate) fn discover(cwd: &Path) -> Vec<Candidate> {
    qualify(scan(directories(cwd)))
}

fn qualify(mut skills: Vec<Candidate>) -> Vec<Candidate> {
    skills.retain(|s| s.user);
    // Stable sort: the scan visited global first, then outer to inner.
    skills.reverse();
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    for group in skills.chunk_by_mut(|a, b| a.name == b.name) {
        if group.len() == 1 {
            continue;
        }
        for subset in group.chunk_by_mut(|a, b| a.scope == b.scope) {
            let scope = match subset[0].scope {
                Scope::Project => "project",
                Scope::Global => "global",
            };
            let numbered = subset.len() > 1;
            for (i, skill) in subset.iter_mut().enumerate() {
                let level = if numbered {
                    format!("{}:", i + 1)
                } else {
                    String::new()
                };
                skill.command = format!("/skill:{scope}:{level}{}", skill.name);
            }
        }
    }
    skills
}

pub(crate) fn resolve(cwd: &Path, verb: &str) -> Result<Candidate, String> {
    select(discover(cwd), verb)
}

fn select(skills: Vec<Candidate>, verb: &str) -> Result<Candidate, String> {
    let verb = verb.strip_prefix('/').unwrap_or(verb).to_ascii_lowercase();
    let key = verb.strip_prefix("skill:").ok_or("Use /skill:NAME.")?;
    let mut matches = skills.into_iter().filter(|s| {
        s.command[1..] == verb
            || s.name == key
            || match s.scope {
                Scope::Project => key.strip_prefix("project:") == Some(&s.name),
                Scope::Global => key.strip_prefix("global:") == Some(&s.name),
            }
    });
    let candidate = matches.next().ok_or(
        "Skill unavailable. Reopen the skill list and choose an installed user-invocable skill.",
    )?;
    if let Some(other) = matches.next() {
        let choices = [candidate, other]
            .into_iter()
            .chain(matches)
            .map(|s| s.command)
            .collect::<Vec<_>>()
            .join(" or ");
        return Err(format!("Ambiguous skill. Choose {choices}."));
    }
    if let Some(error) = &candidate.error {
        return Err(format!(
            "Skill unavailable · {}: {error}",
            candidate.command
        ));
    }
    Ok(candidate)
}

#[cfg(test)]
pub(crate) fn fixture(name: &str, text: &str, scope: Scope) -> Candidate {
    Candidate::from_text(
        name.into(),
        scope,
        Path::new("skills").join(name).join("SKILL.md"),
        Ok(text.into()),
    )
}
