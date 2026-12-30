//! Parse the same legends for rendering and shortcut dispatch.
use super::super::Theme;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

pub fn draw_shortcuts(frame: &mut Frame, area: Rect, theme: Theme, text: &str) {
    if area.is_empty() {
        return;
    }
    let line = shortcut_line(area, theme, text, |_, _| {});
    frame.render_widget(line, area);
}

/// Only painted legends produce key events. Each line is measured just as
/// it is in draw_shortcuts, including the ASCII fallback and clipped labels.
pub fn shortcut_event(area: Rect, theme: Theme, text: &str, p: Position) -> Option<KeyEvent> {
    if !area.contains(p) {
        return None;
    }
    let text = text.lines().nth(usize::from(p.y - area.y))?;
    let mut event = None;
    let x = usize::from(p.x - area.x);
    shortcut_line(area, theme, text, |range, key| {
        if range.contains(&x) {
            event = decode(key, x - range.start);
        }
    });
    event
}

/// Check a single decision key against the same clipped line that is painted.
/// A hidden destructive choice must never remain active on the keyboard.
pub fn shows_shortcut(area: Rect, theme: Theme, text: &str, code: KeyCode) -> bool {
    if area.is_empty() {
        return false;
    }
    let mut shown = false;
    shortcut_line(area, theme, text, |_, key| {
        shown |= decode(key, 0).is_some_and(|event| event.code == code);
    });
    shown
}

/// In a pair each key owns its own cells. The separator is inert. Clicking
/// the trailing label advances. A standalone slash means the filter key.
fn decode(key: &str, index: usize) -> Option<KeyEvent> {
    let key = if key == "↑↓" {
        if index == 0 {
            "Up"
        } else {
            "Down"
        }
    } else if let Some((prev, next)) = key.split_once('/').filter(|_| key != "/") {
        if index == prev.width() {
            return None;
        }
        if index < prev.width() {
            prev
        } else {
            next
        }
    } else {
        key
    };
    let (modifier, key) = if let Some(key) = key.strip_prefix("Ctrl+") {
        (KeyModifiers::CONTROL, key)
    } else if let Some(key) = key.strip_prefix("Shift+") {
        (KeyModifiers::SHIFT, key)
    } else if let Some(key) = key.strip_prefix("Alt+") {
        (KeyModifiers::ALT, key)
    } else {
        (KeyModifiers::NONE, key)
    };
    let code = match key {
        "PgUp" => KeyCode::PageUp,
        "PgDn" => KeyCode::PageDown,
        "Up" | "↑" => KeyCode::Up,
        "Down" | "↓" => KeyCode::Down,
        "Left" => KeyCode::Left,
        "Right" => KeyCode::Right,
        "Esc" => KeyCode::Esc,
        "Tab" => KeyCode::Tab,
        "Enter" => KeyCode::Enter,
        "Delete" => KeyCode::Delete,
        "Space" => KeyCode::Char(' '),
        _ if key.len() == 1 => KeyCode::Char(char::from(key.as_bytes()[0]).to_ascii_lowercase()),
        _ => KeyCode::F(key.strip_prefix('F')?.parse().ok()?),
    };
    Some(KeyEvent::new(code, modifier))
}

fn shortcut_line(
    area: Rect,
    theme: Theme,
    text: &str,
    mut record: impl FnMut(std::ops::Range<usize>, &str),
) -> Line<'static> {
    let ascii = theme.ascii();
    let text = if ascii {
        text.replace("↑/↓", "Up/Down").replace("↑↓", "Up/Down")
    } else {
        text.to_owned()
    };
    let mut line = Line::raw(" ");
    let mut items = text.trim().split(" · ").peekable();
    let last = text.rsplit(" · ").next().unwrap_or_default();
    let width = usize::from(area.width);
    while let Some(item) = items.next() {
        let reserve = if items.peek().is_some() && last.starts_with("Esc") {
            last.width() + 3
        } else {
            0
        };
        let gap = if line.width() > 1 { 3 } else { 0 };
        if line.width() + item.width() + gap + reserve > width {
            if item.starts_with("Esc") && line.width() + gap + 3 <= width {
                let start = line.width() + gap;
                record(start..start + 3, "Esc");
                line.push_span(Span::styled(
                    if gap > 0 { "   Esc" } else { "Esc" },
                    theme.key_style(),
                ));
            }
            continue;
        }
        // Keep the exit at a predictable right edge. Use the same offsets
        // for pointer dispatch, and leave the entire gap inert.
        if item.starts_with("Esc ") && items.peek().is_none() && line.width() > 1 {
            let pad = width.saturating_sub(line.width() + item.width());
            line.push_span(Span::raw(" ".repeat(pad.saturating_sub(1).max(gap))));
        } else if gap > 0 {
            line.push_span(Span::raw("   "));
        }
        let (key, action) = item.split_once(' ').unwrap_or((item, ""));
        record(line.width()..line.width() + item.width(), key);
        line.push_span(Span::styled(
            key.to_owned(),
            theme.key_style().add_modifier(Modifier::BOLD),
        ));
        if !action.is_empty() {
            line.push_span(Span::styled(
                format!(" {action}"),
                Style::default().fg(theme.dim),
            ));
        }
    }
    line
}

#[cfg(test)]
mod tests {
    use super::super::super::theme::ThemeName;
    use super::*;

    #[test]
    fn paired_shortcuts_distinguish_both_keys_the_separator_and_filter() {
        let area = Rect::new(7, 10, 60, 1);
        let click = |theme, name, x: u16| {
            shortcut_event(area, theme, name, Position::new(8 + x, 10)).map(|e| e.code)
        };
        let t = Theme::default();
        for (label, left, right) in [("[/] file", '[', ']'), ("{/} hunk", '{', '}')] {
            assert_eq!(click(t, label, 0), Some(KeyCode::Char(left)));
            assert_eq!(click(t, label, 1), None);
            assert_eq!(click(t, label, 2), Some(KeyCode::Char(right)));
            assert_eq!(click(t, label, 5), Some(KeyCode::Char(right)));
        }
        assert_eq!(click(t, "/ filter", 0), Some(KeyCode::Char('/')));
        assert_eq!(click(t, "↑↓ move", 0), Some(KeyCode::Up));
        assert_eq!(click(t, "↑↓ move", 1), Some(KeyCode::Down));
        let mono = Theme::for_name(ThemeName::Mono);
        assert_eq!(click(mono, "↑/↓ move", 1), Some(KeyCode::Up));
        assert_eq!(click(mono, "↑/↓ move", 2), None);
        assert_eq!(click(mono, "↑/↓ move", 3), Some(KeyCode::Down));
    }

    #[test]
    fn only_visible_controls_on_the_clicked_row_create_a_press() {
        let area = Rect::new(12, 5, 20, 3);
        let legend = "Enter apply changes · Esc back\nCtrl+U clear\nShift+Down move";
        let click = |x, y| shortcut_event(area, Theme::default(), legend, Position::new(x, y));
        assert_eq!(click(13, 5), Some(KeyCode::Esc.into()));
        assert_eq!(
            click(13, 6),
            Some(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL))
        );
        assert_eq!(
            click(13, 7),
            Some(KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT))
        );
        assert_eq!(click(12, 6), None);
        assert_eq!(click(25, 5), None);
        assert_eq!(click(14, 8), None);
        assert_eq!(click(14, 4), None);
    }
}
