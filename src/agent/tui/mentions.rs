//! Inline project files share the command chooser's navigation. Index a project
//! off-thread once per active reference, then rank locally as the query changes.
use super::{overlay, runtime::BackgroundEvent, ui, Input, Overlay, Screen};
use crate::agent::attachments::{format_reference, reference_start, references, separator};
use crate::agent::console::HistoryEntry;
use std::cmp::Reverse;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use tokio::sync::mpsc::UnboundedSender;
use unicode_width::UnicodeWidthStr;

static NEXT_SCAN: AtomicU64 = AtomicU64::new(1);
const LIMIT: usize = 50;

#[derive(Clone, Debug, Default)]
pub(super) struct Mentions {
    generation: u64,
    scan: Option<Arc<()>>,
    root: String,
    entries: Vec<String>,
    recent: HashMap<String, usize>,
    token: String,
    matches: Vec<String>,
}

/// An unfinished quoted path may contain spaces. A closed quote or a range
/// means the user is done choosing the file. Leave validation to the reader.
pub(super) fn token(input: &Input) -> Option<&str> {
    if input.attachments.literal {
        return None;
    }
    if !input.text.contains('@') || input.is_command() {
        return None;
    }
    let pos = input.byte_of(input.cursor);
    if input.text[pos..].starts_with(|c: char| !separator(c)) {
        return None;
    }
    let head = &input.text[..pos];
    let start = head
        .rmatch_indices('@')
        .find(|(i, _)| *i == 0 || head[..*i].ends_with(reference_start))?
        .0;
    let raw = &head[start..];
    let path = &raw[1..];
    let path = match path.chars().next() {
        Some(quote @ ('"' | '\'' | '“' | '‘')) => {
            let closing = match quote {
                '“' => '”',
                '‘' => '’',
                _ => quote,
            };
            let quoted = &path[quote.len_utf8()..];
            if quoted.contains(closing) {
                return None;
            }
            quoted
        }
        _ if path.contains(separator) => return None,
        _ => path,
    };
    if path.starts_with(['/', '\\'])
        || path.contains(['"', ':', '：'])
        || path.contains(char::is_control)
        || path.split(['/', '\\']).any(|part| part == "..")
    {
        return None;
    }
    Some(raw)
}

fn normalized(path: &str) -> String {
    path.replace('\\', "/").trim_start_matches("./").to_owned()
}

fn searchable(entry: &ignore::DirEntry) -> bool {
    let Some(kind) = entry.file_type() else {
        return false;
    };
    if entry
        .file_name()
        .eq_ignore_ascii_case(std::ffi::OsStr::new(".git"))
        || (!kind.is_file() && !kind.is_dir())
        || !entry
            .file_name()
            .to_str()
            .is_some_and(|name| !name.contains(char::is_control))
    {
        return false;
    }
    #[cfg(windows)]
    if kind.is_dir() {
        // Junctions are directories from the walker's perspective. Never
        // descend through them to enumerate files outside this project.
        use std::os::windows::fs::MetadataExt;
        return entry
            .metadata()
            .is_ok_and(|meta| meta.file_attributes() & 0x400 == 0);
    }
    true
}

fn entries(cwd: &str, active: std::sync::Weak<()>) -> Vec<String> {
    let Ok(root) = Path::new(cwd).canonicalize() else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    let walker = ignore::WalkBuilder::new(&root)
        .require_git(false)
        .hidden(false)
        .follow_links(false)
        .filter_entry(searchable)
        .build();
    for entry in walker.flatten() {
        if active.strong_count() == 0 {
            return Vec::new();
        }
        if entry.depth() == 0 {
            continue;
        }
        let Some(path) = entry.path().strip_prefix(&root).ok().and_then(Path::to_str) else {
            continue;
        };
        let mut path = path.replace(std::path::MAIN_SEPARATOR, "/");
        if entry.file_type().is_some_and(|kind| kind.is_dir()) {
            path.push('/');
        }
        paths.push(path);
    }
    paths
}

fn history(cwd: &str, entries: &[HistoryEntry]) -> HashMap<String, usize> {
    let mut recent = HashMap::new();
    for entry in entries
        .iter()
        .rev()
        .filter(|entry| !entry.command && entry.project == cwd && entry.text.contains('@'))
        .take(64)
    {
        if let Ok(paths) = references(&entry.text) {
            for file in paths.into_iter().rev() {
                let rank = recent.len();
                recent.entry(normalized(&file.path)).or_insert(rank);
            }
        }
    }
    recent
}

fn rank(
    query: &str,
    path: &str,
    recent: &HashMap<String, usize>,
) -> Option<(u8, usize, Reverse<i32>, usize)> {
    if path.split('/').any(|part| part.starts_with('.'))
        && !query.split('/').any(|part| part.starts_with('.'))
    {
        return None;
    }
    let order = *recent.get(path).unwrap_or(&usize::MAX);
    if query.is_empty() || query.ends_with('/') {
        let lower = path.to_lowercase();
        let child = lower.strip_prefix(query)?;
        if child.is_empty() {
            return None;
        }
        let nested = child.trim_end_matches('/').contains('/');
        return Some((
            u8::from(nested && order == usize::MAX),
            order,
            Reverse(0),
            child.matches('/').count(),
        ));
    }
    let lower = path.trim_end_matches('/').to_lowercase();
    let name = lower.rsplit('/').next().unwrap_or_default();
    let (tier, score) = if name == query || lower == query {
        (0, 0)
    } else if name.starts_with(query) || lower.starts_with(query) {
        (1, 0)
    } else if name.contains(query) || lower.contains(query) {
        (2, 0)
    } else if let Some(score) = overlay::fuzzy_score(query, name) {
        (3, score)
    } else {
        (4, overlay::fuzzy_score(query, &lower)?)
    };
    Some((tier, order, Reverse(score), path.matches('/').count()))
}

impl Mentions {
    #[cfg(test)]
    pub(super) fn sample(&mut self, input: &Input, files: &[&str]) {
        let raw = token(input).expect("active file reference");
        let folder = raw[1..].rsplit_once('/').map_or("", |(dir, _)| dir);
        self.scan = Some(Arc::new(()));
        self.token = raw.to_owned();
        self.finish(
            self.generation,
            files
                .iter()
                .map(|name| {
                    if folder.is_empty() {
                        name.to_string()
                    } else {
                        format!("{folder}/{name}")
                    }
                })
                .collect(),
        );
    }

    pub(super) fn refresh(
        &mut self,
        cwd: &str,
        input: &Input,
        tx: &UnboundedSender<BackgroundEvent>,
    ) {
        self.refresh_with_history(cwd, input, &input.history, tx);
    }

    fn refresh_with_history(
        &mut self,
        cwd: &str,
        input: &Input,
        previous: &[HistoryEntry],
        tx: &UnboundedSender<BackgroundEvent>,
    ) -> bool {
        let Some(raw) = token(input) else {
            if self.scan.is_some() {
                *self = Self::default();
            }
            return false;
        };
        if self.root == cwd && self.token == raw {
            return false;
        }
        self.token = raw.into();
        if self.scan.is_none() || self.root != cwd {
            self.root = cwd.into();
            self.entries.clear();
            self.matches.clear();
            self.recent = history(cwd, previous);
            // The same channel can outlive a session or a queue editor.
            let id = NEXT_SCAN.fetch_add(1, Ordering::Relaxed);
            self.generation = id;
            let scan = Arc::new(());
            let active = Arc::downgrade(&scan);
            self.scan = Some(scan);
            let cwd = cwd.to_owned();
            let tx = tx.clone();
            tokio::task::spawn_blocking(move || {
                let paths = entries(&cwd, active.clone());
                if active.strong_count() > 0 {
                    let _ = tx.send(BackgroundEvent::DirectoryRead(id, paths));
                }
            });
        } else {
            self.filter();
        }
        true
    }

    pub(super) fn finish(&mut self, id: u64, entries: Vec<String>) {
        if self.generation == id && self.scan.is_some() {
            self.entries = entries;
            self.filter();
        }
    }

    fn filter(&mut self) {
        self.matches.clear();
        let raw = &self.token[1..];
        let quoted = raw.strip_prefix(['"', '\'', '“', '‘']);
        let path = normalized(quoted.unwrap_or(raw));
        let query = path.to_lowercase();
        let mut ranked = Vec::new();
        for name in &self.entries {
            if name == &path && !name.ends_with('/') && quoted.is_none() {
                return;
            }
            if let Some(score) = rank(&query, name, &self.recent) {
                ranked.push((score, name));
            }
        }
        if ranked.len() > LIMIT {
            ranked.select_nth_unstable(LIMIT);
            ranked.truncate(LIMIT);
        }
        ranked.sort_unstable();
        self.matches.extend(ranked.into_iter().map(|(_, name)| {
            let mut reference = format_reference(name, None);
            if name.ends_with('/') && reference.ends_with('"') {
                reference.pop(); // Keep typing inside the quoted directory.
            }
            reference
        }));
    }

    pub(super) fn choices(&self, input: &Input) -> Option<&[String]> {
        (!self.matches.is_empty() && token(input)? == self.token).then_some(&self.matches)
    }
}

impl Screen {
    pub(super) fn refresh_mentions(&mut self, tx: &UnboundedSender<BackgroundEvent>) {
        if let Some(panel) = &mut self.skill {
            panel.files.refresh(&self.cwd, &panel.input, tx);
            return;
        }
        if let Some(Overlay::Queue(panel)) = &mut self.overlay {
            if let Some(editor) = &panel.editor {
                if panel
                    .files
                    .refresh_with_history(&self.cwd, editor, &self.input.history, tx)
                {
                    panel.file_index.set(0);
                    panel.files_hidden = false;
                }
            }
            return;
        }
        self.mentions.refresh(&self.cwd, &self.input, tx);
    }

    pub(super) fn finish_mentions(&mut self, id: u64, paths: Vec<String>) {
        if let Some(panel) = &mut self.skill {
            if panel.files.generation == id {
                panel.files.finish(id, paths);
                return;
            }
        }
        if let Some(Overlay::Queue(panel)) = &mut self.overlay {
            if panel.files.generation == id {
                panel.files.finish(id, paths);
                return;
            }
        }
        self.mentions.finish(id, paths);
    }

    pub(super) fn reopen_mentions(&mut self) {
        self.hints_hidden = false;
        self.cmd_sel.set(0);
    }
}

/// Prefer a unique suffix on narrow screens, especially for same-name files
/// deep under a long shared project prefix. Never clip the insertion string.
pub(super) fn label(row: &str, rows: &[String], width: usize, ellipsis: &str) -> String {
    let path = |text: &str| text.trim_start_matches('@').trim_matches('"').to_owned();
    let full = path(row);
    if full.width() <= width {
        return full;
    }
    for (i, _) in full.match_indices('/') {
        let suffix = &full[i..];
        if ellipsis.width() + suffix.width() <= width
            && !rows
                .iter()
                .any(|other| other != row && path(other).ends_with(suffix))
        {
            return format!("{ellipsis}{suffix}");
        }
    }
    ui::clip_middle(&full, width, ellipsis)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tui::tests::test_screen;

    #[test]
    fn scan_respects_ignore_files_and_never_lists_external_links() {
        use std::fs;
        let tmp = std::env::temp_dir().join(format!(
            "kazi-files-{}-{}",
            std::process::id(),
            NEXT_SCAN.fetch_add(1, Ordering::Relaxed)
        ));
        let root = tmp.join("workspace");
        for folder in ["src", "src/测试 子目录", "generated", ".git", "excluded"] {
            fs::create_dir_all(root.join(folder)).unwrap();
            fs::write(root.join(folder).join("settings.rs"), "").unwrap();
        }
        fs::write(root.join(".gitignore"), "/generated/\n").unwrap();
        fs::write(root.join(".ignore"), "/excluded/\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&tmp, root.join("external")).unwrap();
        let active = Arc::new(());
        let files = entries(root.to_str().unwrap(), Arc::downgrade(&active));
        fs::remove_dir_all(&tmp).unwrap();
        assert!(files.iter().any(|p| p == "src/settings.rs"), "{files:?}");
        assert!(files.iter().any(|p| p == "src/测试 子目录/settings.rs"));
        assert!(!files.iter().any(|p| p.starts_with("external")
            || p.starts_with(".git/")
            || p.starts_with("excluded")
            || p.starts_with("generated")));
    }

    #[test]
    fn recent_project_files_rank_among_peers_without_cross_project_history() {
        let mut input = Input::default();
        for (project, text) in [
            ("here", r#"请看 @"测试 示例\settings.rs":3-8"#),
            ("other", "see @a/settings.rs"),
        ] {
            let mut entry = HistoryEntry::from(text);
            entry.project = project.into();
            input.remember(entry);
        }
        let mut files = Mentions {
            recent: history("here", &input.history),
            ..Mentions::default()
        };
        assert_eq!(files.recent.len(), 1);
        let paths = [
            "a/settings.rs",
            "测试 示例/settings.rs",
            "settings_backup.rs",
        ];
        for text in ["@", "@settings", "@sttngs"] {
            input.set_text(text.into());
            files.sample(&input, &paths);
            let rows = files.choices(&input).unwrap();
            assert_eq!(rows[0], r#"@"测试 示例/settings.rs""#, "{text}");
            assert!(rows.iter().any(|row| row == "@a/settings.rs"));
        }
        input.set_text(r#"看看 @"测试 示例\set 结束"#.into());
        input.cursor -= 3;
        files.token = token(&input).unwrap().into();
        files.filter();
        let choices = files.choices(&input).unwrap();
        assert_eq!(choices.len(), 1);
        input.insert_mention(&choices[0]);
        assert_eq!(input.text, r#"看看 @"测试 示例/settings.rs" 结束"#);
        assert_eq!(&input.text[input.byte_of(input.cursor)..], "结束");
        input.undo();
        assert_eq!(input.text, r#"看看 @"测试 示例\set 结束"#);
        for finished in [
            r#"@"测试 示例/settings.rs""#,
            "@sync.txt:2-3",
            "@sync.txt:2-",
            r"@src\..\secret",
        ] {
            input.set_text(finished.into());
            assert!(token(&input).is_none(), "{finished}");
        }
    }

    #[test]
    fn narrow_candidates_show_distinct_parents_without_shortening_insertions() {
        let rows =
            ["one", "two"].map(|dir| format!("@shared/very-long-prefix/{dir}/schema/settings.rs"));
        assert_eq!(label(&rows[0], &rows, 25, "…"), "…/one/schema/settings.rs");
        assert_eq!(label(&rows[1], &rows, 25, "…"), "…/two/schema/settings.rs");
        assert_eq!(label(&rows[1], &rows, 80, "…"), &rows[1][1..]);
    }

    #[tokio::test]
    async fn replacing_the_editor_makes_previous_scan_results_inert() {
        let mut screen = test_screen();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        screen.input.set_text("@foo".into());
        screen.refresh_mentions(&tx);
        let stale = screen.mentions.generation;
        screen.mentions = Mentions::default();
        screen.refresh_mentions(&tx);
        let active = screen.mentions.generation;
        screen.finish_mentions(active, vec!["foo.rs".into()]);
        screen.finish_mentions(stale, vec!["foo_old.rs".into()]);
        assert_eq!(screen.selected_suggestion().as_deref(), Some("@foo.rs"));
    }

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
