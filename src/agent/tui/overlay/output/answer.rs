//! Answer navigation uses the unformatted document's offsets. Decorations,
//! wrapping and table layout never become part of the clipboard payload.
use super::*;
use crate::agent::tui::theme::ThemeName;

fn line_starts(text: &str) -> impl Iterator<Item = usize> + '_ {
    std::iter::once(0).chain(text.match_indices('\n').map(|(i, _)| i + 1))
}

#[test]
fn full_table_keeps_theme_and_search_ranges_separate_from_copy() {
    let raw = "类型 | 时长\r\n---|---:\r\n甲 | 12s\r\n乙 | 3s";
    for name in ThemeName::ALL {
        let theme = Theme::for_name(name);
        let mut answer = OutputView::document("Answer".into(), raw.into(), Kind::Answer);
        let Action::Code(mut view) = answer.key_in_theme(KeyCode::Char('t').into(), theme) else {
            panic!("expected a table");
        };
        assert_eq!(view.raw(), raw);
        assert!(view.text().contains(theme.glyph("╪", "+")));
        assert!(view.table_styles.iter().any(|(range, style)| {
            &view.text()[range.clone()] == "类型" && *style == theme.markdown_header()
        }));
        view.search("12s").unwrap();
        assert_eq!(&view.text()[view.find.hits[0].clone()], "12s");
        let Action::Copy(copied) = view.key(KeyCode::Char('c').into()) else {
            panic!("expected original Markdown");
        };
        assert_eq!(copied, raw);
    }
}

pub(super) fn headings(text: &str) -> Vec<usize> {
    let mut offsets = Vec::new();
    let mut fence = None;
    for (start, line) in line_starts(text).zip(text.lines()) {
        let trimmed = line.trim();
        if let Some(marker) = fence {
            if markdown::is_fence_close(trimmed, marker) {
                fence = None;
            }
        } else if let Some((marker, _)) = markdown::fence_parts(trimmed) {
            fence = Some(marker);
        } else if markdown::heading(trimmed).is_some() {
            offsets.push(start);
        }
    }
    offsets
}

#[derive(Clone, Debug)]
pub(super) struct Rendered {
    pub(super) scroll_row: Option<usize>,
    theme: ThemeName,
    ascii: bool,
    lines: Vec<Line<'static>>,
    blocks: Vec<usize>,
    // Exact source ranges and terminal columns for search highlighting.
    runs: Vec<Vec<(Range<usize>, usize)>>,
}

/// Consecutive source lines in a plain paragraph can be joined by the
/// renderer. Keep matching either side of a soft break independently.
fn map_span(
    text: &str,
    mut part: &str,
    mut col: usize,
    cursor: &mut usize,
    end: usize,
    runs: &mut Vec<(Range<usize>, usize)>,
) {
    while !part.is_empty() {
        let mut limit = end.min(*cursor + part.len() + 128);
        while !text.is_char_boundary(limit) {
            limit -= 1;
        }
        let source = &text[*cursor..limit];
        let (at, len) = if let Some(at) = source.find(part) {
            (at, part.len())
        } else {
            let Some(at) = source.find(part.chars().next().unwrap()) else {
                break;
            };
            let prefix = source[at..]
                .split('\n')
                .next()
                .unwrap_or_default()
                .trim_end();
            if !part.starts_with(prefix) || prefix.is_empty() {
                break;
            }
            (at, prefix.len())
        };
        let start = *cursor + at;
        *cursor = start + len;
        runs.push((start..*cursor, col));
        let rest = part[len..].trim_start();
        col += part[..part.len() - rest.len()].width();
        part = rest;
    }
}

impl Layout {
    pub(super) fn render_answer(&mut self, text: &str, width: usize, theme: Theme) {
        let ascii = theme.glyphs.prompt == ">";
        if self.width == width
            && self
                .rich
                .as_ref()
                .is_some_and(|r| r.theme == theme.name && r.ascii == ascii)
        {
            return;
        }
        let (lines, starts) = markdown::render_full(text, theme, width);
        let source: Vec<_> = line_starts(text).collect();
        self.width = width;
        self.wrap = false;
        self.rows.clear();
        let mut blocks = Vec::new();
        let mut runs = Vec::with_capacity(lines.len());
        let mut block = 0;
        let mut cursor = 0;
        let mut end = 0;
        // A paragraph can span many screens. Resolve its wrapped rows against
        // the source in order, resetting at the next parser-supplied boundary.
        // Restrict lookahead so generated padding never scans an entire log.
        for (i, line) in lines.iter().enumerate() {
            let new_block = starts.get(block).is_some_and(|&(_, first)| first == i);
            if new_block {
                cursor = source[starts[block].0];
                blocks.push(cursor);
                block += 1;
                end = starts
                    .get(block)
                    .map_or(text.len(), |&(next, _)| source[next]);
            }
            let mut row_runs = Vec::new();
            let before = cursor;
            let mut col = 0;
            for span in &line.spans {
                let part = span.content.trim();
                if !part.is_empty() {
                    let pad = span.content[..span.content.len() - span.content.trim_start().len()]
                        .width();
                    map_span(text, part, col + pad, &mut cursor, end, &mut row_runs);
                }
                col += span.width();
            }
            let start = if new_block {
                before
            } else {
                row_runs.first().map_or(before, |(range, _)| range.start)
            };
            runs.push(row_runs);
            self.rows.push(Row {
                bytes: start..cursor,
                line_start: start,
                number: i + 1,
            });
        }
        self.rich = Some(Rendered {
            scroll_row: None,
            theme: theme.name,
            ascii,
            lines,
            blocks,
            runs,
        });
    }
}

impl OutputView {
    pub(in crate::agent::tui) fn code_in(
        text: &str,
        lang: &str,
        code: &str,
        index: usize,
        total: usize,
    ) -> Self {
        let mut view = Self::code(lang, code, index, total);
        let start = code.as_ptr() as usize - text.as_ptr() as usize;
        let opener = text[..start].lines().next_back().unwrap_or_default().trim();
        if let Some((_, info)) = markdown::fence_parts(opener) {
            if let Some(filename) = info
                .strip_prefix(lang)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                view = view.subtitle(filename);
            }
        }
        view
    }

    fn open_table(&self, theme: Theme) -> Action {
        let tables = markdown::table_blocks(&self.raw);
        if tables.is_empty() {
            return Action::Feedback("No tables in this answer".into());
        }
        let starts = markdown::table_blocks(self.text());
        let index = starts
            .partition_point(|table| {
                table.as_ptr() as usize - self.text().as_ptr() as usize <= self.offset
            })
            .saturating_sub(1)
            .min(tables.len() - 1);
        let raw = tables[index];
        let mut view = Self::document("Table".into(), raw.to_owned(), Kind::Table)
            .subtitle(&format!("{}/{}", index + 1, tables.len()));
        // render_wide_table sanitizes its input. Keep one display string for
        // horizontal scrolling and search, and leave raw Markdown for copy.
        let mut rendered = String::new();
        for (index, row) in markdown::render_wide_table(raw, theme)
            .into_iter()
            .enumerate()
        {
            if index > 0 {
                rendered.push('\n');
            }
            view.columns = view.columns.max(row.width());
            for span in row.spans {
                let start = rendered.len();
                rendered.push_str(&span.content);
                if rendered.len() > start {
                    view.table_styles
                        .push((start..rendered.len(), row.style.patch(span.style)));
                }
            }
        }
        view.display = Some(rendered);
        view.column = Some(0);
        let _ = view.search(&self.find.query);
        Action::Code(Box::new(view))
    }

    pub(super) fn answer_key(&mut self, ch: char, theme: Theme) -> Action {
        match ch {
            'm' => {
                self.source_mode = !self.source_mode;
                self.layout.get_mut().width = 0;
            }
            'i' if self.hunks.is_empty() => {
                return Action::Feedback("No headings in this answer".into())
            }
            'i' => {
                self.toc = Some(
                    self.hunks
                        .partition_point(|&start| start <= self.offset)
                        .saturating_sub(1),
                )
            }
            't' => return self.open_table(theme),
            'p' | 'j' | 'k' => {
                let text = self.text();
                let mut fallback = Layout::default();
                let layout = self.layout.borrow();
                let rendered = layout.rich.as_ref().unwrap_or_else(|| {
                    fallback.render_answer(text, layout.width.max(40), Theme::default());
                    fallback.rich.as_ref().unwrap()
                });
                let starts = &rendered.blocks;
                if starts.is_empty() {
                    return Action::Handled;
                }
                let current = starts
                    .partition_point(|&start| start <= self.offset)
                    .saturating_sub(1);
                if ch == 'p' {
                    let first = text[..starts[current]]
                        .bytes()
                        .filter(|&b| b == b'\n')
                        .count();
                    let end = starts.get(current + 1).copied().unwrap_or(text.len());
                    let count = text[starts[current]..end].split_inclusive('\n').count();
                    let raw = self
                        .raw
                        .split_inclusive('\n')
                        .skip(first)
                        .take(count)
                        .collect::<String>();
                    return Action::Copy(raw.trim_end_matches(['\r', '\n']).to_string());
                }
                let next = if ch == 'j' {
                    (current + 1).min(starts.len() - 1)
                } else {
                    current.saturating_sub(1)
                };
                self.offset = starts[next];
                self.jump_target = Some(self.offset);
            }
            _ => return Action::Pass,
        }
        Action::Handled
    }

    pub(super) fn index_key(&mut self, code: KeyCode) -> Action {
        let current = self.toc.unwrap_or_default();
        let last = self.hunks.len() - 1;
        let page = self.layout.borrow().height.max(1);
        self.toc = match code {
            KeyCode::Esc | KeyCode::Char('i' | 'q') => None,
            KeyCode::Enter => {
                self.offset = self.hunks[current];
                self.jump_target = Some(self.offset);
                None
            }
            KeyCode::Home => Some(0),
            KeyCode::End => Some(last),
            KeyCode::Up => Some(current.saturating_sub(1)),
            KeyCode::Down => Some((current + 1).min(last)),
            KeyCode::PageUp => Some(current.saturating_sub(page)),
            KeyCode::PageDown => Some((current + page).min(last)),
            _ => Some(current),
        };
        Action::Handled
    }

    pub(super) fn draw_index(&self, f: &mut Frame, body: Rect, theme: Theme, selected: usize) {
        let height = body.height as usize;
        let top = selected
            .saturating_sub(height / 2)
            .min(self.hunks.len().saturating_sub(height));
        for (i, &start) in self.hunks.iter().enumerate().skip(top).take(height) {
            let raw = self.text()[start..].lines().next().unwrap_or_default();
            let (level, title) = markdown::heading(raw.trim()).unwrap_or((1, raw));
            let style = if selected == i {
                theme.selection()
            } else {
                theme.body()
            };
            let label = format!(" {:>2}  {}{}", i + 1, "  ".repeat(level - 1), title);
            f.render_widget(Line::styled(label, style), ui::row(body, (i - top) as u16));
        }
    }

    pub(super) fn draw_answer(
        &self,
        f: &mut Frame,
        body: Rect,
        theme: Theme,
        layout: &Layout,
        top: usize,
    ) {
        let rich = layout.rich.as_ref().unwrap();
        let target = self.jump_target.map(|offset| {
            layout
                .rows
                .partition_point(|row| row.bytes.start <= offset)
                .saturating_sub(1)
        });
        for (index, line) in rich
            .lines
            .iter()
            .enumerate()
            .skip(top)
            .take(body.height as usize)
        {
            let mut rect = ui::row(body, (index - top) as u16);
            if target == Some(index) {
                f.render_widget(Span::styled(theme.glyphs.prompt, theme.key_style()), rect);
            }
            rect.x = rect.x.saturating_add(1);
            rect.width = rect.width.saturating_sub(1);
            f.render_widget(line, rect);
            for (range, col) in &rich.runs[index] {
                let first = self.find.hits.partition_point(|hit| hit.end <= range.start);
                for (i, hit) in self
                    .find
                    .hits
                    .iter()
                    .enumerate()
                    .skip(first)
                    .take_while(|(_, hit)| hit.start < range.end)
                {
                    let start = hit.start.max(range.start);
                    let x = col + self.text()[range.start..start].width();
                    let width = self.text()[start..range.end.min(hit.end)].width();
                    let area = Rect::new(rect.x.saturating_add(x as u16), rect.y, width as u16, 1)
                        .intersection(rect);
                    let style = if i == self.find.current {
                        theme.selection().add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().add_modifier(Modifier::UNDERLINED)
                    };
                    f.buffer_mut().set_style(area, style);
                }
            }
        }
    }
}
