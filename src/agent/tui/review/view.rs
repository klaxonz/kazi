use super::super::{
    split_rows,
    theme::{sanitize_terminal, Theme},
    ui,
};
use super::{Page, State, K, SCOPES};
use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::Line,
    widgets::Clear,
    Frame,
};
use unicode_width::UnicodeWidthStr;
impl State {
    fn actions(&self, f: &mut Frame, t: Theme, area: Rect, buttons: &[(&str, K)]) {
        let mut x = area.x;
        for (label, key) in buttons {
            let len = label.width() as u16;
            if x + len > area.right() {
                break;
            }
            let hit = Rect::new(x, area.y, len, 1);
            self.hits.borrow_mut().push((hit, super::Hit::Key(*key)));
            f.render_widget(Line::styled(*label, t.key_style()), hit);
            x += len + 3;
        }
    }
    pub(in crate::agent::tui) fn draw(&self, f: &mut Frame, t: Theme) {
        self.hits.borrow_mut().clear();
        let area = ui::inset(ui::layout::workspace(f.area()), 2);
        if area.width < 14 || area.height < 8 {
            f.render_widget(Line::raw("Resize · Esc"), area);
            return;
        }
        let w = usize::from(area.width);
        let fit = |s: &str| {
            ui::fit(
                &sanitize_terminal(s).replace('\n', " "),
                w,
                t.glyphs.ellipsis,
            )
        };
        let row = |i| ui::row(area, i);
        let bottom = area.height - 1;
        let header = |s: &str| Line::styled(fit(s), t.key_style().add_modifier(Modifier::BOLD));
        let dim = Style::default().fg(t.dim);
        let normal = t.body();
        let mut info = self.status.clone();
        match self.page {
            Page::Closed => return,
            Page::Answer => self.books[&self.key].answers[self.answer.as_ref().unwrap()].draw(f, t),
            Page::Diff => self.current().notes.draw(f, t),
            Page::Picker | Page::Target => {
                f.render_widget(
                    header("Git review   ·   Choose a scope   ·   Read only"),
                    row(0),
                );
                f.render_widget(Line::styled(fit(&self.key.0), dim), row(1));
                for (i, (_, label)) in SCOPES.iter().enumerate() {
                    let r = row(i as u16 + 3);
                    let active = i == self.scope;
                    f.render_widget(
                        Line::styled(
                            fit(&format!("{}  {label}", if active { ">" } else { " " })),
                            if active { t.selection() } else { normal },
                        ),
                        r,
                    );
                    if self.page == Page::Picker {
                        self.hits.borrow_mut().push((r, super::Hit::Scope(i)))
                    }
                }
                if self.page == Page::Target {
                    f.render_widget(
                        header(&format!("{}  {}▏", SCOPES[self.scope].0, self.field.text)),
                        row(bottom.saturating_sub(4)),
                    );
                } else if self.conflict {
                    f.render_widget(
                        Line::styled(
                            fit("Built-in /review · use /project:review for the project command"),
                            Style::default().fg(t.warn),
                        ),
                        row(bottom - 3),
                    );
                }
                self.actions(
                    f,
                    t,
                    row(bottom),
                    &[("Enter Open", K::Enter), ("Esc Back", K::Esc)],
                );
                if !self.books[&self.key].snapshots.is_empty() && self.page == Page::Picker {
                    self.actions(f, t, row(bottom - 1), &[("l Last snapshot", K::Char('l'))])
                }
            }
            Page::Findings | Page::Discuss => {
                let c = self.current();
                f.render_widget(
                    header(&format!(
                        "Findings   {}   ·   {}",
                        c.items.len(),
                        c.source.comparison
                    )),
                    row(0),
                );
                f.render_widget(
                    Line::styled(
                        fit(c.source.root.to_string_lossy().trim_start_matches(r"\\?\")),
                        dim,
                    ),
                    row(1),
                );
                if c.items.is_empty() {
                    f.render_widget(Line::styled("No findings reported", normal), row(3));
                } else {
                    let n = c
                        .items
                        .len()
                        .min(usize::from(area.height.saturating_sub(15).max(1)))
                        .min(7);
                    let first = c.cursor.saturating_sub(n - 1);
                    for (i, item) in c.items.iter().enumerate().skip(first).take(n) {
                        let mark = if item.ignored {
                            "Ignored"
                        } else if item.selected {
                            "[x]"
                        } else {
                            "[ ]"
                        };
                        let label = format!(
                            "{mark} {:8}  {}  {}",
                            item.severity,
                            item.location(&c.source),
                            item.status
                        );
                        let r = row((3 + i - first) as u16);
                        f.render_widget(
                            Line::styled(
                                fit(&label),
                                if i == c.cursor { t.selection() } else { normal },
                            ),
                            r,
                        );
                        self.hits.borrow_mut().push((
                            r,
                            if i == c.cursor {
                                super::Hit::Key(K::Enter)
                            } else {
                                super::Hit::Finding(i)
                            },
                        ))
                    }
                    let item = &c.items[c.cursor];
                    let mut y = n as u16 + 4;
                    let details = [
                        format!("Evidence   {}", item.evidence),
                        format!("Impact     {}", item.impact),
                        if let Some((old, new)) = item.patch(&c.source) {
                            format!("Proposed   {old} → {new}")
                        } else {
                            "Manual review · no exact replacement".into()
                        },
                    ];
                    for s in details {
                        for line in split_rows(&sanitize_terminal(&s).replace('\n', " "), w, true) {
                            if y >= bottom.saturating_sub(3) {
                                break;
                            }
                            f.render_widget(Line::styled(line.to_owned(), normal), row(y));
                            y += 1;
                        }
                    }
                }
                if self.page == Page::Discuss {
                    f.render_widget(
                        header(&format!("Discuss  {}▏", self.field.text)),
                        row(bottom - 3),
                    );
                    self.actions(
                        f,
                        t,
                        row(bottom),
                        &[("Enter Ask", K::Enter), ("Esc Back", K::Esc)],
                    )
                } else {
                    self.actions(
                        f,
                        t,
                        row(bottom - 1),
                        &[
                            ("Enter Diff", K::Enter),
                            ("d Discuss", K::Char('d')),
                            ("i Ignore", K::Char('i')),
                            ("Esc Back", K::Esc),
                        ],
                    );
                    if c.applied {
                        self.actions(f, t, row(bottom), &[("v Recheck", K::Char('v'))])
                    } else {
                        self.actions(
                            f,
                            t,
                            row(bottom),
                            &[
                                ("Space Select", K::Char(' ')),
                                ("f Review fixes", K::Char('f')),
                            ],
                        )
                    }
                }
            }
            Page::Response | Page::Fixes => {
                let c = self.current();
                let fixes = self.page == Page::Fixes;
                let body = if fixes {
                    f.render_widget(
                        header("Review fixes · worktree only · no staging or commits"),
                        row(0),
                    );
                    self.actions(
                        f,
                        t,
                        row(bottom),
                        &[("y Apply", K::Char('y')), ("Esc Cancel", K::Esc)],
                    );
                    c.plan.as_ref().unwrap().preview.join("\n")
                } else {
                    f.render_widget(header("Discussion · read only"), row(0));
                    self.actions(f, t, row(bottom), &[("Esc Back", K::Esc)]);
                    c.reply.clone()
                };
                let text = sanitize_terminal(&body);
                let rows = text
                    .lines()
                    .flat_map(|line| split_rows(line, w, true))
                    .collect::<Vec<_>>();
                let size = usize::from(bottom - 4);
                let start = self.offset.min(rows.len().saturating_sub(size));
                for (j, s) in rows.iter().skip(start).take(size).enumerate() {
                    let style = if fixes && s.starts_with('+') {
                        Style::default().fg(t.add)
                    } else if fixes && s.starts_with('-') {
                        Style::default().fg(t.del)
                    } else {
                        normal
                    };
                    f.render_widget(Line::styled(*s, style), row(2 + j as u16));
                }
                if rows.len() > size {
                    f.render_widget(
                        Line::styled(
                            format!("PgUp/PgDn · {}–{}/{}", start + 1, start + size, rows.len()),
                            dim,
                        ),
                        row(bottom - 1),
                    )
                }
            }
        }
        if let Some(job) = &self.pending {
            info = format!("{}…   Esc Cancel", job.label)
        }
        if !info.is_empty() {
            let r = row(bottom - 2);
            f.render_widget(Clear, r);
            f.render_widget(Line::styled(fit(&info), Style::default().fg(t.warn)), r)
        }
    }
}
