use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::Frame;

use super::composer::ComposerAction as Action;
use super::{ui, Screen};
use unicode_width::UnicodeWidthStr;

const STARTERS: [&str; 3] = [
    "Explain how this project works",
    "Review my changes for bugs",
    "Show me how to run the tests",
];

/// A bounded home-page cache. The renderer never touches the file system.
/// Only saved summaries in the same working directory may reach this view.
#[derive(Default)]
pub(super) struct RecentSessions {
    request: Option<u64>,
    pub rows: Vec<Recent>,
}

pub(super) struct Recent {
    pub name: String,
    pub topic: String,
    pub age: String,
    pub favorite: bool,
}

impl RecentSessions {
    pub(super) fn finish(&mut self, request: u64, rows: Vec<Recent>) {
        if self.request == Some(request) {
            self.rows = rows;
        }
    }

    fn project(
        rows: Vec<crate::agent::session::SessionSummary>,
        favorites: &std::collections::BTreeSet<String>,
        cwd: &str,
        current: &str,
    ) -> Vec<Recent> {
        use std::path::Path;
        rows.into_iter()
            .filter(|row| {
                !row.meta.archived
                    && row.name != current
                    && (row.messages > 0 || row.meta.active != 0)
                    && row
                        .cwd
                        .as_deref()
                        .is_some_and(|path| Path::new(path) == Path::new(cwd))
            })
            .take(3)
            .map(|row| Recent {
                age: super::overlay::age(if row.meta.active > 0 {
                    row.meta.active / 1_000_000_000
                } else {
                    row.saved_at
                }),
                topic: super::theme::sanitize_terminal(
                    row.meta
                        .title
                        .as_deref()
                        .or(row.topic.as_deref())
                        .unwrap_or_default(),
                )
                .replace('\n', " "),
                favorite: favorites.contains(&row.name),
                name: row.name,
            })
            .collect()
    }
}

impl Screen {
    pub(super) fn refresh_recent_sessions(
        &mut self,
        tx: &tokio::sync::mpsc::UnboundedSender<super::runtime::BackgroundEvent>,
    ) {
        if !self.state.enabled
            || self.busy
            || !self.transcript.is_empty()
            || matches!(self.overlay, Some(super::Overlay::Sessions(_)))
        {
            self.recent_sessions.request = None;
            self.recent_sessions.rows.clear();
            return;
        }
        if self.recent_sessions.request.is_some() || self.overlay.is_some() {
            return;
        }
        let id = self.next_model_event_id();
        self.recent_sessions.request = Some(id);
        let (cwd, current, tx) = (self.cwd.clone(), self.session_name.clone(), tx.clone());
        tokio::task::spawn_blocking(move || {
            use crate::agent::session;
            let rows = RecentSessions::project(
                session::list_summaries(),
                &session::favorites(),
                &cwd,
                &current,
            );
            let _ = tx.send(super::runtime::BackgroundEvent::RecentReady(id, rows));
        });
    }

    fn starter_index(&self) -> Option<usize> {
        STARTERS.iter().position(|text| *text == self.input.text)
    }

    pub(super) fn can_choose_prompt(&self) -> bool {
        let area = self.body_area.get();
        area.width >= 40
            && area.height >= 10
            && !self.busy
            && !self.browse.get()
            && !self.has_approval()
            && self.overlay.is_none()
            && self.transcript.is_empty()
            && (self.input.text.is_empty()
                || (self.starter_index().is_some() && self.input.cursor == self.input.chars_len()))
    }

    pub(super) fn next_prompt(&mut self) {
        let index = self
            .starter_index()
            .map_or(0, |index| (index + 1) % STARTERS.len());
        self.input.set_text(STARTERS[index].into());
    }

    pub(super) fn insert_example(&mut self, index: usize) {
        if let Some(example) = STARTERS.get(index) {
            if self.can_choose_prompt() {
                self.input.set_text((*example).into());
            } else {
                self.input.insert_str(example);
            }
        }
    }

    pub(super) fn draw_welcome(&self, f: &mut Frame, area: Rect) {
        let rows = f.area().height;
        let layout = ui::layout::Welcome::new(area, rows);
        self.draw_signature(f, layout.signature);
        self.draw_recent(f, layout.recent, rows >= 30, rows < 24);
    }

    fn draw_signature(&self, f: &mut Frame, area: Rect) {
        let t = self.theme;
        let version = concat!("v", env!("CARGO_PKG_VERSION"));
        if area.height < 5 || area.width < 28 {
            f.render_widget(
                Line::from(vec![
                    Span::styled("kazi", t.heading_style()),
                    Span::styled(format!("  {version}"), Style::default().fg(t.faint)),
                ]),
                ui::row(area, 0),
            );
            return;
        }
        let stacked = area.height >= 11;
        let mark = if stacked {
            ui::layout::measure(area, 26)
        } else {
            area
        };
        let y = if stacked { 0 } else { (area.height - 5) / 2 };
        ui::signature::wordmark(t.ascii(), |idx, line| {
            f.render_widget(
                Line::styled(line, t.heading_style()),
                ui::row(mark, y + idx),
            );
        });
        if area.height >= 10 {
            f.render_widget(
                Line::styled(version, Style::default().fg(t.faint)),
                ui::row(
                    if stacked {
                        ui::layout::measure(mark, version.len() as u16)
                    } else {
                        mark
                    },
                    y + 6,
                ),
            );
        }
        if t.ascii() {
            if area.width >= 52 {
                ui::end(
                    f,
                    ui::row(area, y + 2),
                    "kazi  /  terminal agent",
                    Style::default().fg(t.dim),
                );
            }
        } else if stacked || area.width >= 36 {
            let r = if stacked {
                ui::band(area, 8, 3)
            } else {
                Rect::new(area.x + 29, area.y, area.width - 29, area.height)
            };
            ui::signature::wave(r, |x, y, ink, ch| {
                if let Some(cell) = f.buffer_mut().cell_mut((x, y)) {
                    cell.set_char(ch).set_fg(t.color(ink));
                }
            });
        }
    }

    fn draw_recent(&self, f: &mut Frame, area: Rect, roomy: bool, small: bool) {
        if area.is_empty() {
            return;
        }
        let t = self.theme;
        let mut hits = self.composer_hits.borrow_mut();
        let recent = &self.recent_sessions.rows;
        let title = if recent.is_empty() {
            "Try an example"
        } else {
            "Recent sessions"
        };
        let separate_topics = area.height >= 11;
        let more = if recent.is_empty() {
            "Sessions"
        } else if area.width > 60 {
            "View all"
        } else {
            "More"
        };
        let mut bar = ui::ActionRow::new(f, ui::row(area, 0), t, &mut hits);
        bar.place(
            Line::styled(
                title,
                Style::default().fg(t.dim).add_modifier(Modifier::BOLD),
            ),
            None,
            false,
        );
        bar.place(
            Line::styled(
                format!("{more}  {}", t.glyphs.open),
                Style::default().fg(t.faint),
            ),
            Some(self.bound_key("chat.sessions")),
            true,
        );
        if separate_topics {
            ui::rule(f, ui::row(area, 1), t);
        }
        for (i, &starter) in STARTERS.iter().enumerate().take(if small { 2 } else { 3 }) {
            let y = if separate_topics {
                3 + i as u16 * if recent.is_empty() { 2 } else { 3 }
            } else {
                i as u16 + if roomy { 2 } else { 1 }
            };
            let row = ui::row(area, y);
            if row.is_empty() {
                break;
            }
            let mut bar = ui::ActionRow::new(f, row, t, &mut hits);
            bar.gap(2);
            let muted = Style::default().fg(t.faint);
            if recent.is_empty() {
                bar.place(Line::styled(t.glyphs.open, t.key_style()), None, false);
                let text = ui::fit(starter, bar.room(false), t.glyphs.ellipsis);
                bar.place(Line::styled(text, t.body()), None, false);
                hits.add(row, Action::Example(i));
            } else if let Some(item) = recent.get(i) {
                bar.place(Line::styled(item.age.as_str(), muted), None, true);
                let mark = if item.favorite {
                    t.glyph("★", "*")
                } else {
                    t.glyph("·", "-")
                };
                bar.place(
                    Line::styled(mark, if item.favorite { t.key_style() } else { muted }),
                    None,
                    false,
                );
                let name = super::theme::sanitize_terminal(&item.name).replace('\n', " ");
                let show_topic = !separate_topics && row.width >= 53 && !item.topic.is_empty();
                let title_width = bar
                    .room(false)
                    .min(if show_topic { 21 } else { usize::MAX });
                let mut name = ui::fit(&name, title_width, t.glyphs.ellipsis);
                if show_topic {
                    name.push_str(&" ".repeat(title_width.saturating_sub(name.width())));
                }
                bar.place(Line::styled(name, t.body()), None, false);
                if show_topic {
                    let note = ui::fit(&item.topic, bar.room(false), t.glyphs.ellipsis);
                    bar.place(Line::styled(note, muted), None, false);
                }
                let target = if separate_topics && !item.topic.is_empty() {
                    let note = ui::row(area, y + 1);
                    let note = Rect::new(
                        note.x + 3,
                        note.y,
                        note.width.saturating_sub(3),
                        note.height,
                    );
                    let text = ui::fit(&item.topic, note.width.into(), t.glyphs.ellipsis);
                    f.render_widget(Line::styled(text, muted), note);
                    ui::band(area, y, 2)
                } else {
                    row
                };
                hits.add(target, Action::RecentSession(item.name.clone()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::session::SessionSummary;
    use crate::agent::tui::tests::test_screen;

    #[test]
    fn recent_rows_are_local_nonempty_bounded_and_safe_to_render() {
        let summary = |name: &str, messages, cwd: Option<&str>| SessionSummary {
            meta: Default::default(),
            name: name.into(),
            messages,
            cwd: cwd.map(str::to_owned),
            topic: Some("修复\x1b[31m test\x1b[0m\nin parser".into()),
            saved_at: 0,
        };
        let here = Some("workspace/project");
        let rows = vec![
            summary("unknown", 5, None),
            summary("unrelated", 4, Some("workspace/project-copy")),
            summary("current", 2, here),
            summary("empty", 0, here),
            summary("newest", 1, here),
            summary("starred", 1, here),
            summary("third", 1, here),
            summary("fourth", 1, here),
        ];
        let rows = RecentSessions::project(
            rows,
            &["starred".into()].into(),
            "workspace/project",
            "current",
        );
        assert_eq!(
            rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
            ["newest", "starred", "third"]
        );
        assert!(rows[1].favorite && !rows[0].favorite);
        assert_eq!(rows[0].topic, "修复 test in parser");
    }

    #[test]
    fn invalidated_or_superseded_recent_requests_never_repopulate_the_home_screen() {
        let mut screen = test_screen();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        screen.state.enabled = false;
        screen.refresh_recent_sessions(&tx);
        assert!(screen.recent_sessions.request.is_none());
        screen.state.enabled = true;
        screen.recent_sessions.request = Some(4);
        let result = || {
            vec![Recent {
                name: "older".into(),
                topic: String::new(),
                age: String::new(),
                favorite: false,
            }]
        };
        screen.recent_sessions.finish(3, result());
        assert!(screen.recent_sessions.rows.is_empty());
        screen.recent_sessions.finish(4, result());
        assert_eq!(screen.recent_sessions.rows.len(), 1);
        screen.transcript.push_user("start working");
        screen.refresh_recent_sessions(&tx);
        screen.recent_sessions.finish(4, result());
        assert!(screen.recent_sessions.rows.is_empty());
        assert!(rx.try_recv().is_err());
    }
}
