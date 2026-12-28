use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear};
use ratatui::Frame;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::super::{Theme, ThemeName};
use super::layout::row;
use super::tokens::Role;

/// Paint the complete surface, including whitespace and wide-character tails.
pub fn surface(f: &mut Frame, r: Rect, t: Theme, role: Role) {
    if r.is_empty() {
        return;
    }
    f.render_widget(Clear, r);
    f.render_widget(Block::default().style(t.body().bg(t.color(role))), r);
}

/// A focused confirmation over the active workspace. The caller owns
/// the remaining rows, including the consequences and explicit decisions.
pub fn sheet(f: &mut Frame, r: Rect, t: Theme, title: &str, meta: &str) {
    surface(f, r, t, Role::Panel);
    rail(f, r, t, t.warn);
    let heading = super::inset(row(r, 0), 2);
    section(f, heading, t, title, meta);
}

pub fn rule(f: &mut Frame, r: Rect, t: Theme) {
    if !r.is_empty() {
        f.render_widget(
            Line::styled(
                t.glyphs.hbar.repeat(r.width.into()),
                Style::default().fg(t.border),
            ),
            row(r, 0),
        );
    }
}

pub fn rail(f: &mut Frame, r: Rect, t: Theme, color: Color) {
    if r.width == 0 {
        return;
    }
    for y in r.y..r.bottom() {
        f.render_widget(
            Span::styled(t.glyphs.user_bar, Style::default().fg(color)),
            Rect::new(r.x, y, 1, 1),
        );
    }
}

pub fn tag<'a>(t: Theme, label: &str, color: Color) -> Span<'a> {
    let style = if t.name == ThemeName::Mono {
        Style::default().add_modifier(Modifier::REVERSED)
    } else {
        Style::default().fg(t.color(Role::OnFocus)).bg(color)
    };
    Span::styled(format!(" {label} "), style.add_modifier(Modifier::BOLD))
}

pub fn progress(t: Theme, width: u16, n: u64, total: u64, color: Color) -> Line<'static> {
    let filled = u128::from(n.min(total)) * u128::from(width) / u128::from(total.max(1));
    // Keep small, non-zero usage distinguishable from a fresh context.
    let done = (filled as u16).max(u16::from(width > 0 && total > 0 && n > 0));
    Line::from(vec![
        Span::styled(
            t.glyph("━", "=").repeat(done.into()),
            Style::default().fg(color),
        ),
        Span::styled(
            t.glyphs.hbar.repeat((width - done).into()),
            Style::default().fg(t.border),
        ),
    ])
}

/// Clip at a display-cell boundary. Exact fits never lose their last cell.
pub fn fit(text: &str, width: usize, dots: &str) -> String {
    if text.width() <= width {
        return text.to_string();
    }
    let dots = if dots.width() <= width { dots } else { "" };
    let mut room = width - dots.width();
    let mut out = String::new();
    for ch in text.chars() {
        let Some(left) = room.checked_sub(ch.width().unwrap_or(0)) else {
            break;
        };
        out.push(ch);
        room = left;
    }
    out.push_str(dots);
    out
}

/// Align a metadata field without applying its foreground to adjacent cells.
pub fn end(f: &mut Frame, area: Rect, text: &str, style: Style) {
    let width = text.width().min(usize::from(area.width)) as u16;
    if width > 0 && area.height > 0 {
        f.render_widget(
            Span::styled(text, style),
            Rect::new(area.right() - width, area.y, width, 1),
        );
    }
}

pub fn section(f: &mut Frame, area: Rect, t: Theme, label: &str, meta: &str) {
    if area.is_empty() {
        return;
    }
    let w = usize::from(area.width);
    let meta = fit(meta, w.saturating_sub(label.width() + 2), t.glyphs.ellipsis);
    f.render_widget(
        Line::styled(fit(label, w, t.glyphs.ellipsis), t.heading_style()),
        area,
    );
    if !meta.is_empty() {
        end(f, area, &meta, Style::default().fg(t.faint));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_respects_double_width_and_exact_fits() {
        assert_eq!(fit("旧版→新版", 9, "…"), "旧版→新版");
        assert_eq!(fit("旧版→新版", 4, "…"), "旧…");
        assert_eq!(fit("abc", 0, "..."), "");
        assert_eq!(fit("abc", 2, "..."), "ab");
    }

    #[test]
    fn a_small_request_is_visible_without_filling_the_meter() {
        for (width, n, total, lit) in [
            (0, 1, 60_000, 0),
            (21, 0, 60_000, 0),
            (21, 50, 0, 0),
            (21, 2500, 60_000, 1),
            (21, 59_999, 60_000, 20),
            (21, 100_000, 60_000, 21),
        ] {
            let line = progress(Theme::default(), width, n, total, Color::Reset);
            assert_eq!(line.spans[0].width(), lit);
            assert_eq!(line.width(), width as usize);
        }
    }

    #[test]
    fn progress_always_occupies_its_budget() {
        for n in [0, 1, 100, u64::MAX] {
            for total in [0, 100, u64::MAX] {
                let line = progress(Theme::default(), 29, n, total, Color::Reset);
                assert_eq!(line.width(), 29);
            }
        }
    }
}
