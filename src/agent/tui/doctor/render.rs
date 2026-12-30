//! Terminal checks are read-only. The preview uses the exact report buffer,
//! never a reconstruction of the visible input or diagnostic controls.
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::super::{theme::Theme, transcript::wrap_plain, ui};
use super::{Panel, Row, View};

type Rows = Vec<Line<'static>>;

fn paragraph(rows: &mut Rows, text: &str, style: Style, width: usize, indent: usize) {
    let pad = vec![Span::raw(" ".repeat(indent))];
    rows.extend(wrap_plain(text, style, width, pad.clone(), pad));
}

fn check(row: &Row, t: Theme) -> Vec<Span<'static>> {
    let (mark, color) = match row.status {
        "OK" => (t.glyphs.ok, t.ok),
        "Limited" => (t.glyphs.warn_tri, t.warn),
        "Manual" => (t.glyphs.open_circle, t.accent_alt),
        _ => ("?", t.dim),
    };
    let title = Span::styled(
        format!("{:<11}", row.title),
        t.body().add_modifier(Modifier::BOLD),
    );
    let state = Span::styled(format!("{mark} {:<8}", row.status), t.body().fg(color));
    vec![title, state, Span::raw(" ")]
}

fn overview(rows: &mut Rows, checks: &[Row], width: usize, height: usize, t: Theme) {
    // On a narrow split prioritise the results. A long failure explanation
    // must not push the rest of the checks off the first screen.
    let stacked = width < 60;
    if stacked {
        for row in checks {
            let mut spans = check(row, t);
            let action = match row.title {
                "Terminal" => "Test keys",
                "Keys" => "/keys",
                "Input" => "i Input",
                "Clipboard" => "Test paste",
                "Display" => "Check widths",
                _ => "",
            };
            if width < 21 {
                rows.extend(spans.into_iter().take(2).map(Line::from));
                continue;
            }
            if width >= 22 + action.width() {
                spans.push(Span::styled(action, t.body().fg(t.dim)));
            }
            rows.push(Line::from(spans));
        }
        rows.push(Line::default());
        rows.push(Line::styled("Details", t.heading_style()));
    }
    let mut sections = Vec::new();
    for row in checks {
        let prefix = if stacked {
            vec![Span::styled(
                format!("{}  ", row.title),
                t.body().add_modifier(Modifier::BOLD),
            )]
        } else {
            check(row, t)
        };
        let indent = if stacked {
            2
        } else {
            prefix.iter().map(Span::width).sum()
        };
        let detail = row.detail.replace(" · ", t.separator());
        sections.push(wrap_plain(
            &detail,
            t.body(),
            width,
            prefix,
            vec![Span::raw(" ".repeat(indent))],
        ));
    }
    let mut display = vec![Line::styled("Display samples", t.heading_style())];
    samples(&mut display, width, t);
    let count: usize = sections.iter().map(Vec::len).sum();
    let roomy = rows.len() + count + display.len() + sections.len() <= height;
    for part in sections {
        rows.extend(part);
        if roomy {
            rows.push(Line::default());
        }
    }
    if !roomy {
        rows.push(Line::default());
    }
    rows.extend(display);
}

/// Both strings occupy exactly eight terminal cells. Put the right edge
/// immediately after the sample so an incorrect glyph width is obvious.
fn samples(rows: &mut Rows, width: usize, t: Theme) {
    let border = t.body().fg(t.border_active);
    let side = t.glyphs.vbar;
    let edge = t.glyphs.hbar.repeat(10);
    let frame = [
        format!("{}{}{}", t.glyphs.rail_top, edge, t.glyph("╮", "+")),
        format!("{side} 中文对齐 {side}"),
        format!("{side} 12345678 {side}"),
        format!("{}{}{}", t.glyphs.block_end, edge, t.glyph("╯", "+")),
    ];
    let mut legend = Line::default();
    for (mark, label, color) in [
        (t.glyphs.ok, "OK", t.ok),
        (t.glyphs.warn_tri, "Warn", t.warn),
        (t.glyphs.err, "Error", t.err),
    ] {
        if legend.width() > 0 {
            legend.push_span("  ");
        }
        legend.push_span(Span::styled(
            format!("{mark} {label}"),
            t.body().fg(color).add_modifier(Modifier::BOLD),
        ));
    }
    let colors = Line::from(vec![
        Span::styled("Accent", t.heading_style()),
        Span::styled("  Text", t.body()),
        Span::styled("  Dim", t.body().fg(t.dim)),
    ]);
    let tips = [
        legend,
        colors,
        Line::styled("Compare right edges", t.body()),
        Line::styled(
            if t.ascii() {
                "ASCII fallback active"
            } else {
                "Try KAZI_ASCII=1"
            },
            t.body().fg(t.dim),
        ),
    ];
    let inline = width >= 14 + tips.iter().map(Line::width).max().unwrap_or(0);
    for (i, text) in frame.into_iter().enumerate() {
        let mut line = Line::styled(text, if i == 1 || i == 2 { t.body() } else { border });
        if inline {
            line.push_span("  ");
            line.spans.extend(tips[i].spans.clone());
        }
        rows.push(line);
    }
    if !inline {
        rows.extend(tips);
    }
}

fn input(rows: &mut Rows, width: usize, t: Theme, events: &[String]) {
    paragraph(
        rows,
        "Ctrl+C safe. Enter never sends.",
        t.body().fg(t.dim),
        width,
        0,
    );
    let mut recent = events.iter().rev();
    let event = recent.next().map_or("Waiting for input", String::as_str);
    rows.push(Line::styled("Latest event", t.heading_style()));
    paragraph(
        rows,
        &event.replace(" · ", t.separator()),
        t.body().add_modifier(Modifier::BOLD),
        width,
        0,
    );
    rows.push(Line::default());
    for text in [
        "Backspace erases. Ctrl+J adds a line.",
        "Confirm Chinese in your IME. Only committed text may arrive.",
        "Paste KAZI-CLIP-TEST, then try a multiline paste.",
        "No event? Check terminal settings or try /keys for another shortcut.",
    ] {
        paragraph(rows, text, t.body(), width, 0);
    }
    if events.len() > 1 {
        rows.push(Line::default());
        rows.push(Line::styled("Earlier events", t.heading_style()));
        for event in recent {
            paragraph(
                rows,
                &event.replace(" · ", t.separator()),
                t.body().fg(t.dim),
                width,
                0,
            );
        }
    }
}

impl Panel {
    fn lines(&self, t: Theme, width: usize, height: usize) -> (Rows, usize) {
        let mut rows = Vec::new();
        let mut report_start = usize::MAX;
        if !self.notice.is_empty() {
            paragraph(
                &mut rows,
                &self.notice.replace(" · ", t.separator()),
                t.heading_style(),
                width,
                0,
            );
        }
        match self.view {
            View::Overview => overview(&mut rows, &self.rows, width, height, t),
            View::Input => input(&mut rows, width, t, &self.events),
            View::Preview => {
                paragraph(
                    &mut rows,
                    "Copy replaces the clipboard with the report below.",
                    t.body().fg(t.dim),
                    width,
                    0,
                );
                rows.push(Line::default());
                report_start = rows.len();
                paragraph(&mut rows, &self.report, t.body(), width, 0);
            }
        }
        (rows, report_start)
    }

    pub(in crate::agent::tui) fn draw(&self, f: &mut Frame, area: Rect, t: Theme) {
        let mut hits = self.hits.borrow_mut();
        hits.clear();
        self.preview_shown.set(false);
        if area.is_empty() {
            return;
        }
        ui::surface(f, area, t, ui::Role::Base);
        let area = ui::measure(area, 112);
        let area = ui::inset(area, if area.width >= 52 { 2 } else { 1 });
        if area.width < 12 || area.height < 4 {
            f.render_widget(Line::styled("Esc", t.key_style()), ui::row(area, 0));
            return;
        }
        let width = usize::from(area.width);
        let gap = if width >= 60 {
            4
        } else if width >= 40 {
            2
        } else {
            1
        };
        let mut lines = vec![Vec::new()];
        let mut used = 0;
        for entry in self.keys().split(" · ") {
            let (key, label) = entry.split_once(' ').unwrap_or((entry, ""));
            let code = if key == "Esc" {
                KeyCode::Esc
            } else if let Some(c) = key.chars().next() {
                KeyCode::Char(c)
            } else {
                continue;
            };
            if used > 0 && used + entry.width() > width {
                lines.push(Vec::new());
                used = 0;
            }
            lines.last_mut().unwrap().push((key, label, code));
            used += entry.width() + gap;
        }
        let footer = ui::bottom(area, (lines.len() as u16).min(area.height - 2));
        let rules = area.height >= 12;
        let start = 1 + u16::from(rules);
        let body = ui::band(
            area,
            start,
            area.height
                .saturating_sub(start + footer.height + u16::from(rules)),
        );
        if rules {
            ui::rule(f, ui::row(area, 1), t);
            ui::rule(f, ui::row(area, start + body.height), t);
        }
        let height = usize::from(body.height);
        let (rows, report_start) = self.lines(t, width, height);
        let limit = rows.len().saturating_sub(height);
        let top = self.offset.get().min(limit);
        self.limit.set(limit);
        self.page.set(height.saturating_sub(1).max(1));
        self.offset.set(top);
        let title = match self.view {
            View::Overview => "Terminal diagnostics",
            View::Input => "Input test",
            View::Preview => "Report preview",
        };
        let mut bar = ui::ActionRow::new(f, ui::row(area, 0), t, &mut hits);
        bar.gap(1);
        if limit > 0 {
            let range = format!("{}-{}/{}", top + 1, top + height, rows.len());
            for (label, code, enabled) in [
                (t.glyph("↓", "v"), KeyCode::PageDown, top < limit),
                (range.as_str(), KeyCode::Null, false),
                (t.glyph("↑", "^"), KeyCode::PageUp, top > 0),
            ] {
                bar.place(
                    Line::styled(
                        label,
                        if enabled {
                            t.key_style()
                        } else {
                            t.body().fg(t.dim)
                        },
                    ),
                    enabled.then_some(code),
                    true,
                );
            }
        }
        bar.place(
            Line::styled(t.clip(title, bar.room(false)), t.heading_style()),
            None,
            false,
        );
        for (index, line) in rows.into_iter().skip(top).take(height).enumerate() {
            if top + index >= report_start && line.width() > 0 {
                self.preview_shown.set(true);
            }
            f.render_widget(line, ui::row(body, index as u16));
        }
        for (i, line) in lines.into_iter().enumerate() {
            let mut bar = ui::ActionRow::new(f, ui::row(footer, i as u16), t, &mut hits);
            bar.gap(gap as u16);
            for (key, label, code) in line {
                if code == KeyCode::Char('c') && !self.preview_shown.get() {
                    continue;
                }
                bar.shortcut(key, label, code, false);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{keymap::Keymap, tests::frame_rows, theme::ThemeName};
    use super::*;
    use ratatui::{backend::TestBackend, layout::Position, Terminal};

    #[test]
    fn sample_columns_match_with_and_without_color() {
        for name in ThemeName::ALL {
            let t = Theme::for_name(name);
            let mut rows = Vec::new();
            samples(&mut rows, 38, t);
            assert_eq!(rows.len(), 4);
            assert!(rows.iter().all(|row| row.width() <= 38));
            for row in &rows {
                assert_eq!(row.spans[0].width(), 12);
            }
            let line = rows[0].to_string();
            if t.ascii() {
                assert!(
                    line.contains("+----------+  + OK  ^ Warn  x Error"),
                    "{line}"
                );
            } else {
                assert!(
                    line.contains("╭──────────╮  ✓ OK  ▲ Warn  ✗ Error"),
                    "{line}"
                );
            }
            for (label, ink) in [("OK", t.ok), ("Warn", t.warn), ("Error", t.err)] {
                assert!(rows[0]
                    .spans
                    .iter()
                    .any(|span| span.content.ends_with(label) && span.style.fg == Some(ink)));
            }
        }
    }

    #[test]
    fn narrow_screen_keeps_all_checks_and_only_visible_actions_clickable() {
        let t = Theme::default();
        let map = Keymap::default();
        let mut p = Panel::new(&map, t);
        let draw = |panel: &Panel, width, height| {
            let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
            term.draw(|f| panel.draw(f, f.area(), t)).unwrap();
            frame_rows(&term)
        };
        let frame = draw(&p, 40, 16);
        let text = frame.join("\n");
        for title in ["Terminal", "Keys", "Input", "Clipboard", "Display"] {
            assert!(text.contains(title), "{text}");
        }
        for (key, label) in [('i', "Input"), ('r', "Retest"), ('p', "Preview")] {
            let col = frame[15].find(label).unwrap() as u16;
            assert_eq!(
                p.hits.borrow().at(Position::new(col, 15)),
                Some(KeyCode::Char(key))
            );
        }
        assert!(p.limit.get() > 0);
        p.scroll(isize::MAX);
        let end = draw(&p, 40, 16).join("\n");
        assert!(end.contains("中文对齐") && end.contains("12345678"));
        p.open(View::Preview);
        let small = draw(&p, 22, 5).join("\n");
        assert!(!p.preview_shown.get() && !small.contains("Copy report"));
        let large = draw(&p, 80, 24).join("\n");
        assert!(p.preview_shown.get() && large.contains("Copy report"));
        draw(&p, 10, 3);
        assert!(!p.preview_shown.get() && p.hits.borrow().regions().next().is_none());
    }
}
