//! Inline file references use the same selection, Escape and mouse path as commands.
//! Only scan the active local directory. A stale scan can never change a new draft.
use super::{runtime::BackgroundEvent, Input};
use std::path::{Component, Path};
use tokio::sync::mpsc::UnboundedSender;

#[derive(Default)]
pub(super) struct Mentions {
    generation: u64,
    directory: Option<String>,
    entries: Vec<String>,
    token: String,
    matches: Vec<String>,
}

fn token(input: &Input) -> Option<&str> {
    if !input.text.contains('@') || input.is_command() {
        return None;
    }
    let pos = input.byte_of(input.cursor);
    if input.text[pos..].starts_with(|c: char| !c.is_whitespace()) {
        return None;
    }
    let head = &input.text[..pos];
    let raw = &head[head.trim_end_matches(|c: char| !c.is_whitespace()).len()..];
    let path = raw.strip_prefix('@')?;
    if !Path::new(path)
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return None;
    }
    Some(raw)
}

fn directory(raw: &str) -> &str {
    let path = &raw[1..];
    &path[..path.rfind(std::path::is_separator).map_or(0, |i| i + 1)]
}

fn entries(cwd: &str, dir: &str) -> Vec<String> {
    let Ok(root) = Path::new(cwd).canonicalize() else {
        return Vec::new();
    };
    let Ok(base) = root.join(dir).canonicalize() else {
        return Vec::new();
    };
    if !base.starts_with(root) {
        return Vec::new();
    }
    let Ok(files) = base.read_dir() else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for entry in files.take(8192).flatten() {
        let Ok(mut name) = entry.file_name().into_string() else {
            continue;
        };
        // Attachments use whitespace-delimited tokens.
        if name.contains(char::is_whitespace) || name.contains(char::is_control) {
            continue;
        }
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            name.push(std::path::MAIN_SEPARATOR);
        }
        names.push(name);
    }
    names.sort_by_cached_key(|name| name.to_lowercase());
    names
}

impl Mentions {
    #[cfg(test)]
    pub(super) fn sample(&mut self, input: &Input, files: &[&str]) {
        let raw = token(input).expect("active file reference");
        self.directory = Some(directory(raw).to_owned());
        self.token = raw.to_owned();
        self.finish(
            self.generation,
            files.iter().map(|name| name.to_string()).collect(),
        );
    }

    pub(super) fn refresh(
        &mut self,
        cwd: &str,
        input: &Input,
        tx: &UnboundedSender<BackgroundEvent>,
    ) {
        let Some(raw) = token(input) else {
            if self.directory.take().is_some() {
                self.entries.clear();
                self.matches.clear();
                self.token.clear();
                self.generation += 1;
            }
            return;
        };
        if self.token == raw {
            return;
        }
        self.token = raw.into();
        let dir = directory(raw);
        if self.directory.as_deref() != Some(dir) {
            self.directory = Some(dir.into());
            self.generation += 1;
            self.entries.clear();
            self.matches.clear();
            let id = self.generation;
            let dir = dir.to_owned();
            let cwd = cwd.to_owned();
            let tx = tx.clone();
            tokio::task::spawn_blocking(move || {
                let _ = tx.send(BackgroundEvent::DirectoryRead(id, entries(&cwd, &dir)));
            });
        } else {
            self.filter();
        }
    }

    pub(super) fn finish(&mut self, id: u64, entries: Vec<String>) {
        if self.generation == id && self.directory.is_some() {
            self.entries = entries;
            self.filter();
        }
    }

    fn filter(&mut self) {
        let dir = directory(&self.token);
        let prefix = &self.token[1 + dir.len()..];
        self.matches.clear();
        let needle = prefix.to_lowercase();
        for name in &self.entries {
            if name == prefix {
                self.matches.clear();
                return;
            }
            if self.matches.len() < 50
                && (!name.starts_with('.') || prefix.starts_with('.'))
                && name.to_lowercase().starts_with(&needle)
            {
                self.matches.push(format!("@{dir}{name}"));
            }
        }
    }

    pub(super) fn choices(&self, input: &Input) -> Option<&[String]> {
        (!self.matches.is_empty() && token(input)? == self.token).then_some(&self.matches)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tui::tests::test_screen;

    #[tokio::test]
    async fn reference_selection_is_inline_and_preserves_unicode_drafts() {
        let mut s = test_screen();
        s.cwd = std::env::current_dir().unwrap().display().to_string();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        s.input.set_text("检查　@ca now".into());
        s.input.cursor -= 4;
        s.mentions.refresh(&s.cwd, &s.input, &tx);
        let Some(BackgroundEvent::DirectoryRead(id, names)) = rx.recv().await else {
            panic!()
        };
        s.mentions.finish(id, names);
        s.mentions.finish(id - 1, vec!["stale".into()]);
        assert!(s
            .command_hints()
            .iter()
            .any(|(path, _)| path == "@Cargo.toml"));
        assert!(s.dismiss_completion());
        assert!(!s.accept_suggestion());
        s.hints_hidden = false;
        s.fill_command("@Cargo.toml");
        assert_eq!(s.input.text, "检查　@Cargo.toml now");
        assert_eq!(&s.input.text[s.input.byte_of(s.input.cursor)..], "now");
        s.input.undo();
        assert_eq!(s.input.text, "检查　@ca now");
        assert_eq!(s.input.cursor, 6);
        s.input.set_text("read @Cargo.toml".into());
        s.mentions.refresh(&s.cwd, &s.input, &tx);
        assert!(s.command_hints().is_empty());
    }

    #[test]
    fn automatic_preview_only_for_local_references() {
        let mut input = Input::default();
        for text in ["a@b", "a @../secret", "a @/tmp", "/model @m", "a @m "] {
            input.set_text(text.into());
            assert!(token(&input).is_none(), "{text}");
        }
        input.set_text("@src".into());
        input.insert_mention("@src/");
        assert_eq!(input.text, "@src/");
        input.insert_mention("@src/lib.rs");
        assert_eq!(input.text, "@src/lib.rs ");
    }
}
