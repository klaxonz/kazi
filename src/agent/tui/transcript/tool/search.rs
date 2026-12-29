//! Group the original, bounded search output without modifying the reader's source.
use std::collections::HashMap;

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::super::{receipt::RowActions, Entry, Transcript};
use super::{
    clip_spans, disclosure, excerpt, sanitize_terminal, subject, tool_heading, Theme, ToolCard,
    ToolState,
};
use crate::agent::session::catalog::Query;
use crate::agent::tui::composer::{directory_label, ComposerAction};
use crate::agent::tui::ui::clip_middle;
use crate::config::ToolDisplay;

struct Hit<'a> {
    raw: &'a str,
    line: usize,
    source: &'a str,
}

struct File<'a> {
    path: &'a str,
    hits: Vec<Hit<'a>>,
}

#[derive(Default)]
struct Results<'a> {
    files: Vec<File<'a>>,
    count: usize,
    truncated: bool,
    empty: bool,
}

// Anchor on the first valid line number, not a drive letter or a colon in the source.
fn location(row: &str) -> Option<(&str, Hit<'_>)> {
    row.match_indices(": ").find_map(|(pos, _)| {
        let (path, n) = row[..pos].rsplit_once(':')?;
        let line = n.parse().ok()?;
        (!path.is_empty() && line > 0).then_some((
            path,
            Hit {
                raw: row,
                line,
                source: &row[pos + 2..],
            },
        ))
    })
}

impl<'a> Results<'a> {
    fn parse(output: &'a str) -> Self {
        // The pattern echoed in an empty result can itself contain ":1: ".
        if output.starts_with("no matches for `") && output.contains(" under ") {
            return Self {
                empty: true,
                ..Self::default()
            };
        }
        let mut results = Self::default();
        let mut indices = HashMap::new();
        for row in output.lines().filter(|s| !s.is_empty()) {
            if let Some((path, hit)) = location(row) {
                let index = *indices.entry(path).or_insert_with(|| {
                    results.files.push(File { path, hits: vec![] });
                    results.files.len() - 1
                });
                results.files[index].hits.push(hit);
                results.count += 1;
            } else {
                // Both the search budget and event size limit can cut off results.
                // Unknown legacy formats are not evidence of an exhaustive search.
                results.truncated = true;
            }
        }
        results
    }

    fn summary(&self, theme: Theme) -> String {
        let n = self.count;
        let m = self.files.len();
        if n == 0 {
            return if self.truncated {
                "partial results"
            } else if self.empty {
                "no matches"
            } else {
                "result unavailable"
            }
            .into();
        }
        if self.truncated {
            format!("{n}+ matches in {m}+ files{}truncated", theme.separator())
        } else {
            let hits = if n == 1 { "match" } else { "matches" };
            let files = if m == 1 { "file" } else { "files" };
            format!("{n} {hits} in {m} {files}")
        }
    }
}

const FILE_PREVIEW: usize = 12;

enum Selection<'a> {
    Toggle(usize),
    Step(bool),
    Reveal(&'a Query),
}

impl Transcript {
    pub(in crate::agent::tui) fn toggle_search_file(&mut self, index: usize, file: usize) -> bool {
        self.select_search_file(index, Selection::Toggle(file))
    }

    pub(in crate::agent::tui) fn step_search_file(
        &mut self,
        index: usize,
        backwards: bool,
    ) -> bool {
        self.select_search_file(index, Selection::Step(backwards))
    }

    pub(in crate::agent::tui) fn reveal_search_match(
        &mut self,
        index: usize,
        query: &Query,
    ) -> bool {
        self.select_search_file(index, Selection::Reveal(query))
    }

    fn select_search_file(&mut self, index: usize, selection: Selection<'_>) -> bool {
        if self.tool_display() == ToolDisplay::Hidden {
            return false;
        }
        let Some(Entry::Tool(card)) = self.entries.get_mut(index) else {
            return false;
        };
        if card.name != "search_files" || card.state != ToolState::Ok {
            return false;
        }
        let results = Results::parse(&card.output);
        let count = results.files.len();
        if count == 0 {
            return false;
        }
        let current = card.search_file;
        let toggle = |file| ((current != Some(file)).then_some(file), 0);
        let (next, offset) = match selection {
            Selection::Toggle(file) if file >= count => return false,
            Selection::Toggle(file) => toggle(file),
            Selection::Step(true) => toggle((current.unwrap_or(0) + count - 1) % count),
            Selection::Step(false) => toggle(current.map_or(0, |i| (i + 1) % count)),
            Selection::Reveal(query) => {
                let Some((file, pos)) = results.files.iter().enumerate().find_map(|(i, f)| {
                    f.hits
                        .iter()
                        .position(|hit| query.matches(hit.raw))
                        .map(|pos| (i, pos))
                }) else {
                    return false;
                };
                // Keep a little context and a bounded window even far into a large file.
                let max = results.files[file].hits.len().saturating_sub(FILE_PREVIEW);
                (Some(file), pos.saturating_sub(2).min(max))
            }
        };
        if current == next && offset == card.search_offset {
            return false;
        }
        card.search_file = next;
        card.search_offset = offset;
        self.stamps[index] = self.alloc_stamp();
        self.bump();
        true
    }
}

pub(super) fn target(card: &ToolCard, fallback: &str, room: usize, theme: Theme) -> String {
    let args = &card.arguments;
    let Some(pattern) = args["pattern"].as_str() else {
        return subject(card, fallback, room, theme);
    };
    let pattern = sanitize_terminal(pattern).replace('\n', " ");
    let mut scope = sanitize_terminal(args["path"].as_str().unwrap_or(".")).replace('\n', " ");
    if let Some(glob) = args["glob"].as_str().filter(|s| !s.is_empty()) {
        scope.push_str(&format!(
            " ({})",
            sanitize_terminal(glob).replace('\n', " ")
        ));
    }
    let budget = if card.intent.is_some() && room >= 18 {
        room - room / 3 - theme.separator().width()
    } else {
        room
    };
    let available = budget.saturating_sub(6);
    let pattern = excerpt(
        &pattern,
        available.saturating_sub(scope.width().min(available / 2)),
        theme.glyphs.ellipsis,
    );
    let scope = clip_middle(
        &scope,
        available.saturating_sub(pattern.width()),
        theme.glyphs.ellipsis,
    );
    subject(card, &format!("\"{pattern}\" in {scope}"), room, theme)
}

fn hit_spans(
    spans: &mut Vec<Span<'static>>,
    source: &str,
    pattern: &str,
    query: Option<&Query>,
    theme: Theme,
    room: usize,
) {
    let dim = Style::default().fg(theme.dim);
    let text = sanitize_terminal(source);
    let text = text.trim_start();
    let found = if let Some(query) = query {
        query.ranges(text).next()
    } else if pattern.is_empty() {
        None
    } else {
        text.find(pattern).map(|i| i..i + pattern.len())
    };
    let Some(std::ops::Range { start, end }) = found else {
        spans.push(Span::styled(
            excerpt(text, room, theme.glyphs.ellipsis),
            dim,
        ));
        return;
    };
    let prefix = &text[..start];
    let prefix = if text[..end].width() > room {
        directory_label(
            prefix,
            room.saturating_sub(text[start..end].width()).min(room / 3),
            theme.ascii(),
        )
    } else {
        prefix.to_string()
    };
    let room = room.saturating_sub(prefix.width());
    let highlighted = excerpt(&text[start..end], room, theme.glyphs.ellipsis);
    let suffix = excerpt(
        &text[end..],
        room.saturating_sub(highlighted.width()),
        theme.glyphs.ellipsis,
    );
    spans.push(Span::styled(prefix, dim));
    spans.push(Span::styled(
        highlighted,
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    ));
    spans.push(Span::styled(suffix, dim));
}

pub(in crate::agent::tui::transcript) fn render(
    card: &ToolCard,
    index: usize,
    theme: Theme,
    width: usize,
    mode: ToolDisplay,
    indent: usize,
    out: &mut Vec<Line<'static>>,
) -> Vec<RowActions> {
    let results = Results::parse(&card.output);
    let details = mode == ToolDisplay::Detailed;
    out.push(tool_heading(
        card,
        theme,
        (width, indent),
        None,
        details,
        Some(results.summary(theme)),
    ));
    if details && !card.arguments.is_null() {
        let args = sanitize_terminal(&card.arguments.to_string());
        let summary = excerpt(
            &args,
            width.saturating_sub(indent + 2),
            theme.glyphs.ellipsis,
        );
        out.push(Line::styled(
            format!("{}{summary}", " ".repeat(indent + 2)),
            Style::default().fg(theme.dim),
        ));
    }
    let mut actions = vec![];
    if mode == ToolDisplay::Compact && !card.expanded && card.search_file.is_none() {
        return actions;
    }
    if results.files.is_empty() && results.empty && !card.expanded {
        return actions;
    }

    // One representative per file. Follow keyboard selection beyond the preview.
    let limit = if card.expanded {
        12
    } else if details {
        8
    } else {
        3
    };
    let start = (card.search_file.unwrap_or(0) + 1)
        .min(results.files.len())
        .saturating_sub(limit);
    let files = &results.files[start..(start + limit).min(results.files.len())];
    let left = indent + 2;
    let digits = files
        .iter()
        .flat_map(|file| file.hits.iter())
        .map(|hit| hit.line)
        .max()
        .unwrap_or(1)
        .to_string()
        .len();
    let budget = width.saturating_sub(left + digits + 5) / 2;
    let mut labels: Vec<_> = files
        .iter()
        .map(|file| clip_middle(&sanitize_terminal(file.path), budget, theme.glyphs.ellipsis))
        .collect();
    // Identical tails after truncation still need distinct, stable targets.
    let dupes: Vec<_> = labels
        .iter()
        .map(|name| labels.iter().filter(|s| *s == name).count() > 1)
        .collect();
    for (j, label) in labels.iter_mut().enumerate() {
        if dupes[j] {
            let prefix = format!("#{} ", start + j + 1);
            *label = format!(
                "{prefix}{}",
                clip_middle(
                    &sanitize_terminal(files[j].path),
                    budget.saturating_sub(prefix.width()),
                    theme.glyphs.ellipsis
                )
            );
        }
    }
    let path_width = labels.iter().map(|s| s.width()).max().unwrap_or(0);
    let pattern = card.arguments["pattern"].as_str().unwrap_or_default();
    let sensitive = card.arguments["case_sensitive"].as_bool().unwrap_or(false);
    let query = if sensitive || pattern.is_empty() {
        None
    } else {
        Query::new(pattern, false).ok()
    };
    let mut shown = 0;
    let dim = Style::default().fg(theme.dim);
    for (j, file) in files.iter().enumerate() {
        let file_index = start + j;
        let open = card.search_file == Some(file_index);
        let name = &labels[j];
        let skip = if open { card.search_offset } else { 0 };
        for (i, hit) in file
            .hits
            .iter()
            .skip(skip)
            .take(if open { FILE_PREVIEW } else { 1 })
            .enumerate()
        {
            let mut spans = vec![Span::raw(" ".repeat(left))];
            if i == 0 {
                spans.push(Span::styled(format!("{} ", disclosure(!open, theme)), dim));
                spans.push(Span::styled(
                    format!("{name}:"),
                    Style::default().fg(theme.accent_alt),
                ));
            } else {
                spans.push(Span::raw(" ".repeat(name.width() + 3)));
            }
            let line_width = path_width - name.width() + digits;
            spans.push(Span::styled(format!("{:>line_width$}  ", hit.line), dim));
            hit_spans(
                &mut spans,
                hit.source,
                pattern,
                query.as_ref(),
                theme,
                width.saturating_sub(left + path_width + digits + 5),
            );
            let line = Line::from(clip_spans(spans, width));
            actions.push(RowActions {
                row: out.len(),
                hits: vec![(
                    left as u16,
                    line.width().saturating_sub(left) as u16,
                    ComposerAction::SearchFile(index, file_index),
                )],
            });
            out.push(line);
            shown += 1;
        }
    }
    let more = results.count - shown;
    let mut footer = Line::from(Span::raw(" ".repeat(left)));
    if more > 0 {
        let noun = if more == 1 { "match" } else { "matches" };
        footer.push_span(Span::styled(format!("{more} more {noun}  "), dim));
    }
    let link = excerpt(
        "Full output",
        width.saturating_sub(footer.width()),
        theme.glyphs.ellipsis,
    );
    if !link.is_empty() {
        actions.push(RowActions {
            row: out.len(),
            hits: vec![(
                footer.width() as u16,
                link.width() as u16,
                ComposerAction::Result(index),
            )],
        });
        footer.push_span(Span::styled(link, theme.key_style()));
    }
    if !files.is_empty() && footer.width() + "  Left/Right file".width() <= width {
        footer.push_span(Span::styled("  Left/Right file", dim));
    }
    out.push(Line::from(clip_spans(footer.spans, width)));
    actions
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tui::theme::ThemeName;

    fn search(output: &str) -> Transcript {
        let mut t = Transcript::new();
        t.start_tool("s", "search_files", "timeout");
        t.describe_call(
            "s",
            None,
            serde_json::json!({"pattern":"timeout","path":"src","glob":"*.py"}),
        );
        t.finish_tool("s", "search_files", false, output, None, 25);
        t
    }

    fn screen(t: &Transcript, width: u16) -> String {
        let view = t.rendered(Theme::default(), width);
        assert!(view.lines.iter().all(|row| row.width() <= width as usize));
        view.lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn representatives_and_one_expanded_file_share_keyboard_mouse_and_raw_output() {
        let output = (0..5)
            .map(|n| format!("{n}.py:1: TIMEOUT\n{n}.py:20: timeout hidden-{n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut t = search(&output);
        let theme = Theme::default();
        for width in [80, 120] {
            let text = screen(&t, width);
            assert!(
                text.contains("Search \"timeout\" in src (*.py)  10 matches in 5 files"),
                "{text}"
            );
            assert!(text.contains("7 more matches") && text.contains("Full output"));
            assert!(text.contains("2.py") && !text.contains("3.py") && !text.contains("hidden-"));
            let viewport = t.viewport(theme, width, (0, 0), 10);
            for i in 0..3 {
                let row = &viewport.lines[i + 1];
                assert!(row
                    .spans
                    .iter()
                    .any(|s| s.content == "TIMEOUT" && s.style.fg == Some(theme.accent)));
                let hit = &viewport.actions[i];
                assert_eq!(hit.row, i + 1);
                assert!(matches!(hit.hits[0].2, ComposerAction::SearchFile(0, j) if i == j));
            }
            let link = &viewport.actions[3];
            assert!(matches!(link.hits[0].2, ComposerAction::Result(0)));
            assert_eq!(
                viewport.lines[link.row]
                    .to_string()
                    .find("Full output")
                    .unwrap(),
                link.hits[0].0 as usize
            );
        }
        assert!(!t.toggle_search_file(0, 5));
        assert!(t.toggle_search_file(0, 1));
        for width in [80, 120, 80] {
            let text = screen(&t, width);
            assert!(
                text.contains("hidden-1") && text.contains("6 more matches"),
                "{text}"
            );
            assert_eq!(text.matches("hidden-").count(), 1);
        }
        assert!(t.toggle_search_file(0, 1));
        assert!(!screen(&t, 80).contains("hidden-"));
        assert!(t.step_search_file(0, true));
        assert!(screen(&t, 80).contains("hidden-4"));
        assert!(t.step_search_file(0, false));
        assert!(screen(&t, 80).contains("hidden-0"));
        assert_eq!(t.search("hidden-4")[0].entry, 0);
        assert_eq!(t.tool_output(1).as_deref(), Some(output.as_str()));
        t.set_details(true);
        let detail = screen(&t, 120);
        assert!(detail.contains("\"glob\":\"*.py\"") && detail.contains("hidden-0"));
    }

    #[test]
    fn interleaved_hits_drive_letters_and_markers_keep_lower_bounds_honest() {
        let theme = Theme::for_name(ThemeName::Mono);
        let r = Results::parse("C:\\src\\main.rs:3: src:2: foo\nlib:6: ok\nC:\\src\\main.rs:7: bar\n...[event truncated]");
        assert_eq!(r.summary(theme), "3+ matches in 2+ files | truncated");
        assert_eq!(r.files[0].hits[0].source, "src:2: foo");
        assert_eq!(r.files[0].hits[1].line, 7);
        let mut empty = search("no matches for `n:1: test` under .");
        assert!(screen(&empty, 80).contains("no matches"));
        assert!(!empty.step_search_file(0, false));
        assert!(screen(&search(""), 80).contains("result unavailable"));
        assert!(screen(&search("unexpected"), 80).contains("partial results"));
    }

    #[test]
    fn find_reveals_deep_hidden_matches_without_losing_other_hits() {
        let output = (1..=25)
            .map(|line| format!("a.py:{line}: timeout result-{line}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut t = search(&output);
        let query = Query::new("result-24", false).unwrap();
        assert!(t.toggle_search_file(0, 0));
        assert!(!screen(&t, 80).contains("result-24"));
        assert!(t.reveal_search_match(0, &query));
        for width in [80, 120] {
            let text = screen(&t, width);
            assert!(text.contains("result-24") && text.contains("13 more matches"));
            assert!(t.match_row(Theme::default(), width, 0, &query).is_some());
        }
        assert!(t.toggle_search_file(0, 0));
        assert!(!screen(&t, 80).contains("result-24"));
        assert_eq!(t.tool_output(1).as_deref(), Some(output.as_str()));
    }

    #[test]
    fn duplicate_long_unicode_paths_remain_distinct_and_align_line_numbers() {
        let suffix = "长目录/".repeat(20);
        let t = search(&format!(
            "甲/{suffix}同名.py:7: {}TIMEOUT\n乙/{suffix}同名.py:804: timeout",
            "注释".repeat(60)
        ));
        for width in [80, 120] {
            let text = screen(&t, width);
            let rows: Vec<_> = text
                .lines()
                .filter(|line| line.contains("同名.py"))
                .collect();
            assert_eq!(rows.len(), 2, "{text}");
            assert!(rows[0].contains("甲/") && rows[1].contains("乙/"));
            assert!(rows[0].contains("TIMEOUT"), "{text}");
            assert_eq!(
                rows[0].split_once('7').unwrap().0.width(),
                rows[1].split_once('4').unwrap().0.width()
            );
        }
    }
}
