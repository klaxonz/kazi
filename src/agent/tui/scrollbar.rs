//! The transcript owns the text columns. Only its existing right margin
//! participates in pointer navigation, even when the thumb is hidden.

use ratatui::crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::crossterm::style::Colored;
use ratatui::layout::{Position, Rect};
use ratatui::Frame;

use super::{Screen, Theme, ThemeName};

#[derive(Clone, Copy)]
pub(super) struct Scrollbar {
    gutter: Rect,
    thumb: Rect,
    range: usize,
    hover: bool,
    /// The row within the thumb where the drag started.
    grab: Option<u16>,
}

impl Scrollbar {
    pub(super) fn layout(
        body: Rect,
        right: u16,
        (above, range): (usize, usize),
        pinned: usize,
        previous: Option<Self>,
    ) -> Option<Self> {
        let width = right.saturating_sub(body.right()).min(3);
        if width == 0 || range == 0 || body.height < 2 || body.is_empty() {
            return None;
        }
        let gutter = Rect::new(body.right(), body.y, width, body.height);
        let prior = previous.filter(|p| p.gutter == gutter);
        let grab = prior.and_then(|p| p.grab);
        let height = usize::from(body.height);
        // Round the length once. Rounding both endpoints separately makes
        // the thumb grow and shrink by a cell on successive wheel ticks.
        let total = range + height;
        let length = match prior {
            Some(p) if grab.is_some() => usize::from(p.thumb.height),
            _ if pinned > 0 => pinned,
            _ => ((height * height + total / 2) / total).max(2),
        }
        .min(height - 1);
        let travel = height - length;
        // On long transcripts a wheel tick can be much less than one cell.
        // Only touch the bottom edge when actually following the live tail.
        let start = if let Some(held) = prior.filter(|p| p.grab.is_some()) {
            // New output can change the scale during a drag. Only a pointer
            // move should move the handle or seek again on button release.
            usize::from(held.thumb.y - gutter.y)
        } else if above >= range {
            travel
        } else if above == 0 || travel == 1 {
            0
        } else {
            ((travel * above + range / 2) / range).clamp(1, travel - 1)
        };
        let thumb = Rect::new(
            gutter.x + width / 2,
            body.y + start as u16,
            1,
            length as u16,
        );
        Some(Self {
            gutter,
            thumb,
            range,
            hover: prior.is_some_and(|p| p.hover),
            grab,
        })
    }

    pub(super) fn length(self) -> usize {
        usize::from(self.thumb.height)
    }

    pub(super) fn paint(self, f: &mut Frame, theme: Theme, paused: bool) {
        let active = self.hover || self.grab.is_some();
        if !active && !paused {
            return;
        }
        let color = if self.grab.is_some() {
            theme.accent
        } else if active {
            theme.dim
        } else {
            theme.surface(theme.faint, 80)
        };
        // A light rule and a heavy rule can snap to different pixels even
        // in the same cell. Keep the glyph, weight and column identical.
        let dashed =
            active && (theme.name == ThemeName::Mono || Colored::ansi_color_disabled_memoized());
        let buf = f.buffer_mut();
        for y in self.gutter.y..self.gutter.bottom() {
            let ink = if (self.thumb.y..self.thumb.bottom()).contains(&y) {
                color
            } else if active && (!dashed || self.track_dash(y)) {
                theme.border
            } else {
                continue;
            };
            buf[(self.thumb.x, y)]
                .set_symbol(theme.glyphs.vbar)
                .set_fg(ink);
        }
    }

    /// Without colour, separate the solid handle from a fixed dashed track.
    fn track_dash(self, y: u16) -> bool {
        (y - self.gutter.y) % 2 == 0 && y + 1 != self.thumb.y && y != self.thumb.bottom()
    }
}

impl Screen {
    /// Keep a drag captured when the pointer strays horizontally. Clicking
    /// above or below the thumb turns a page with the usual one-row overlap.
    pub(super) fn scrollbar_mouse(&self, event: MouseEvent) -> bool {
        use MouseButton::Left;
        use MouseEventKind::{Down, Drag, Moved, Up};

        let Some(mut bar) = self.scrollbar.get() else {
            return false;
        };
        let inside = bar.gutter.contains(Position::new(event.column, event.row));
        bar.hover = inside && matches!(event.kind, Moved | Down(Left) | Drag(Left));
        let grab = bar.grab.take();
        let handled = match (event.kind, grab) {
            (Down(Left), _) if inside => {
                if event.row < bar.thumb.y {
                    self.scroll_up(self.page_rows());
                } else if event.row >= bar.thumb.bottom() {
                    self.scroll_down(self.page_rows());
                } else {
                    bar.grab = Some(event.row - bar.thumb.y);
                }
                true
            }
            (Drag(Left) | Up(Left), Some(offset)) => {
                let travel = bar.gutter.height - bar.thumb.height;
                let start = event.row.saturating_sub(bar.gutter.y + offset).min(travel);
                if start != bar.thumb.y - bar.gutter.y {
                    if start == 0 {
                        self.scroll_to_top();
                    } else if start == travel {
                        self.scroll_to_bottom();
                    } else {
                        let travel = usize::from(travel);
                        let target = (usize::from(start) * bar.range + travel / 2) / travel;
                        let (entry, row) = self.transcript.scroll_anchor(
                            self.theme,
                            self.body_width.get(),
                            target,
                        );
                        self.position_row(entry, row, 0);
                    }
                }
                if event.kind == Drag(Left) {
                    bar.grab = Some(offset);
                    bar.thumb.y = bar.gutter.y + start;
                }
                true
            }
            _ => false,
        };
        self.scrollbar.set(Some(bar));
        handled
    }
}

#[cfg(test)]
mod tests {
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{KeyModifiers, MouseButton::Left, MouseEventKind::*};
    use ratatui::Terminal;

    use super::super::tests::test_screen;
    use super::*;

    fn pointer(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn paint(s: &Screen, width: u16, height: u16) -> Terminal<TestBackend> {
        let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
        term.draw(|frame| s.draw(frame)).unwrap();
        term
    }

    #[test]
    fn a_margin_is_only_interactive_when_the_conversation_overflows() {
        let mut s = test_screen();
        s.transcript.push_assistant("Only one row");
        paint(&s, 80, 20);
        assert!(s.scrollbar.get().is_none());
        assert!(!s.scrollbar_mouse(pointer(Down(Left), 79, 8)));
        for _ in 0..60 {
            s.transcript.push_assistant("A paragraph.");
        }
        for name in ThemeName::ALL {
            s.theme = Theme::for_name(name);
            for width in [19, 20, 33, 43, 44, 60, 80, 120, 210] {
                s.sidebar = width >= 116;
                s.jobs_running = 1;
                s.scroll_to_bottom();
                let tail = paint(&s, width, 20);
                let body = s.body_area.get();
                if width == body.right() {
                    assert!(s.scrollbar.get().is_none());
                    continue;
                }
                let bar = s.scrollbar.get().unwrap();
                let x = bar.thumb.x;
                let y = bar.thumb.y;
                assert!(x >= body.right());
                assert_eq!(bar.gutter.width, if width < 44 { 1 } else { 3 });
                assert_eq!(tail.backend().buffer()[(x, y)].symbol(), " ");
                assert!(!s.scrollbar_mouse(pointer(Down(Left), body.right() - 1, y)));
                assert!(!s.scrollbar_mouse(pointer(Down(Left), x, body.bottom())));
                s.scrollbar_mouse(pointer(Moved, bar.gutter.right() - 1, y));
                let hover = paint(&s, width, 20);
                let buffer = hover.backend().buffer();
                assert_eq!(buffer[(x, y)].symbol(), s.theme.glyphs.vbar);
                assert_eq!(buffer[(x, y)].fg, s.theme.dim);
                assert_eq!(buffer[(x, body.y)].symbol(), s.theme.glyphs.vbar);
                assert_eq!(buffer[(x, body.y)].fg, s.theme.border);
                for row in 0..20 {
                    for col in 0..width {
                        if !bar.gutter.contains(Position::new(col, row)) {
                            assert_eq!(buffer[(col, row)], tail.backend().buffer()[(col, row)]);
                        }
                    }
                }
                s.scrollbar_mouse(pointer(Moved, body.x, y));
                s.scroll_up(1);
                let history = paint(&s, width, 20);
                let paused = s.scrollbar.get().unwrap();
                assert!(paused.thumb.bottom() < body.bottom());
                let buffer = history.backend().buffer();
                assert_eq!(buffer[(x, body.y)].symbol(), " ");
                assert_eq!(buffer[(x, paused.thumb.y)].symbol(), s.theme.glyphs.vbar);
                assert_eq!(
                    buffer[(x, paused.thumb.y)].fg,
                    s.theme.surface(s.theme.faint, 80)
                );
            }
        }
    }

    #[test]
    fn track_and_handle_share_the_same_column_glyph_and_weight_at_every_position() {
        for name in ThemeName::ALL {
            let theme = Theme::for_name(name);
            for gutter_width in 1..=3 {
                let body = Rect::new(0, 0, 16, 15);
                let right = body.right() + gutter_width;
                let center = body.right() + gutter_width / 2;
                let mut term = Terminal::new(TestBackend::new(right, body.height)).unwrap();
                for above in 0..=12 {
                    let mut bar = Scrollbar::layout(body, right, (above, 12), 3, None).unwrap();
                    bar.hover = true;
                    for grab in [None, Some(1)] {
                        bar.grab = grab;
                        term.draw(|frame| bar.paint(frame, theme, true)).unwrap();
                        let buf = term.backend().buffer();
                        let handle = &buf[(center, above as u16)];
                        let mut track = 0;
                        for y in 0..body.height {
                            for x in body.right()..right {
                                let cell = &buf[(x, y)];
                                let in_handle = (above as u16..above as u16 + 3).contains(&y);
                                if x != center || (!in_handle && cell.symbol() == " ") {
                                    assert_eq!(cell.symbol(), " ");
                                    continue;
                                }
                                assert_eq!(cell.symbol(), theme.glyphs.vbar);
                                assert_eq!(cell.modifier, handle.modifier);
                                if in_handle {
                                    assert_eq!(
                                        cell.fg,
                                        if grab.is_some() {
                                            theme.accent
                                        } else {
                                            theme.dim
                                        }
                                    );
                                } else {
                                    assert_eq!(cell.fg, theme.border);
                                    track += 1;
                                }
                            }
                        }
                        assert!(track > 0);
                        if name == ThemeName::Mono {
                            assert!(track <= 6);
                            for y in [bar.thumb.y.checked_sub(1), Some(bar.thumb.bottom())]
                                .into_iter()
                                .flatten()
                                .filter(|&y| y < body.height)
                            {
                                assert_eq!(buf[(center, y)].symbol(), " ");
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn dragging_seeks_without_rendering_intervening_history_or_losing_the_draft() {
        let mut s = test_screen();
        s.input.set_text("保留这段草稿".into());
        for i in 0..500 {
            s.transcript.push_assistant(format!("Paragraph {i}"));
        }
        let mut term = paint(&s, 100, 30);
        let bar = s.scrollbar.get().unwrap();
        let x = bar.gutter.right() - 1;
        let grab = bar.thumb.height - 1;
        assert!(s.scrollbar_mouse(pointer(Down(Left), x, bar.thumb.y + grab)));
        s.transcript.reset_entry_renders();
        let y = bar.gutter.y + bar.gutter.height / 2;
        assert!(s.scrollbar_mouse(pointer(Drag(Left), 3, y)));
        term.draw(|f| s.draw(f)).unwrap();
        assert!(s.transcript.entry_renders() < 32);
        let mid = s.reading.get().unwrap();
        assert!((200..300).contains(&mid.entry));
        assert_eq!(s.scrollbar.get().unwrap().thumb.y + grab, y);
        assert!(s.scrollbar_mouse(pointer(Drag(Left), 0, 0)));
        term.draw(|f| s.draw(f)).unwrap();
        assert_eq!(s.reading.get().unwrap().entry, 0);
        assert!(s.scrollbar_mouse(pointer(Drag(Left), 0, 29)));
        term.draw(|f| s.draw(f)).unwrap();
        assert!(s.reading.get().is_none());
        assert!(s.scrollbar_mouse(pointer(Up(Left), 0, 29)));
        assert!(!s.scrollbar_mouse(pointer(Drag(Left), 0, 0)));
        assert_eq!(s.input.text, "保留这段草稿");
        assert!(!s.browse.get());
        assert_eq!(s.new_lines.get(), 0);
    }

    #[test]
    fn output_arriving_during_a_drag_cannot_pull_the_thumb_or_reseek_on_release() {
        let mut s = test_screen();
        s.busy = true;
        s.transcript.append_delta(&"streaming row  \n".repeat(90));
        paint(&s, 80, 24);
        let bar = s.scrollbar.get().unwrap();
        let x = bar.thumb.x;
        let y = bar.gutter.y + 9;
        assert!(s.scrollbar_mouse(pointer(Down(Left), x, bar.thumb.y + 1)));
        assert!(s.scrollbar_mouse(pointer(Drag(Left), x, y)));
        paint(&s, 80, 24);
        let held = s.scrollbar.get().unwrap().thumb;
        let offset = s.reading.get().unwrap().offset;
        assert_eq!(held.y + 1, y);
        s.transcript.append_delta(&"new output  \n".repeat(90));
        paint(&s, 80, 24);
        assert_eq!(s.scrollbar.get().unwrap().thumb, held);
        assert_eq!(s.new_lines.get(), 90);
        assert!(s.scrollbar_mouse(pointer(Up(Left), x, y)));
        paint(&s, 80, 24);
        assert_eq!(s.reading.get().unwrap().offset, offset);
        assert!(s.scrollbar.get().unwrap().thumb.y < held.y);
    }

    #[test]
    fn resizing_or_opening_a_page_releases_the_pointer_and_invalidates_the_gutter() {
        let mut s = test_screen();
        s.busy = true;
        s.transcript.append_delta(&"不断更新的输出  \n".repeat(200));
        paint(&s, 80, 24);
        let bar = s.scrollbar.get().unwrap();
        let x = bar.thumb.x;
        assert!(s.scrollbar_mouse(pointer(Down(Left), x, bar.thumb.y)));
        assert!(s.scrollbar_mouse(pointer(Drag(Left), x, 8)));
        paint(&s, 80, 24);
        let pos = s.reading.get().unwrap();
        assert!(pos.streaming && pos.offset > 0);
        assert!(s.scrollbar_mouse(pointer(Up(Left), x, 8)));
        s.transcript.append_delta("one  \ntwo  \n");
        paint(&s, 80, 24);
        assert_eq!(s.reading.get().unwrap().offset, pos.offset);
        assert_eq!(s.new_lines.get(), 2);
        let y = s.scrollbar.get().unwrap().thumb.y;
        assert!(s.scrollbar_mouse(pointer(Down(Left), x, y)));
        paint(&s, 60, 16);
        assert!(!s.scrollbar_mouse(pointer(Drag(Left), x, 0)));
        let bar = s.scrollbar.get().unwrap();
        assert!(s.scrollbar_mouse(pointer(Down(Left), bar.thumb.x, bar.thumb.y)));
        s.overlay = Some(s.help_overlay(true));
        paint(&s, 60, 16);
        assert!(s.scrollbar.get().is_none());
        assert!(!s.scrollbar_mouse(pointer(Drag(Left), 59, 0)));
        s.overlay = None;
        paint(&s, 60, 16);
        assert!(s.scrollbar.get().unwrap().grab.is_none());
    }
}
