use super::super::Summary;
use super::{markdown, Line, Modifier, Span, Style, SummaryState, Theme, UnicodeWidthStr};
use crate::agent::tui::theme::sanitize_terminal;
use unicode_width::UnicodeWidthChar;

/// Fill a row from the end, so streaming a long paragraph never leaves a
/// lone digit or punctuation mark on the latest row. Keep short words whole.
fn tail_start(text: &str, mut room: usize) -> usize {
    let mut start = text.len();
    for (i, ch) in text.char_indices().rev() {
        let Some(left) = room.checked_sub(ch.width().unwrap_or(0)) else {
            if ch.is_ascii_alphanumeric()
                && text[start..].starts_with(|c: char| c.is_ascii_alphanumeric())
            {
                if let Some(space) = text[start..].find(' ').filter(|&n| n <= 12) {
                    start += space + 1;
                }
            }
            break;
        };
        start = i;
        room = left;
    }
    start
}

/// Recognise a heading only on the first line. A long untitled paragraph
/// should follow the latest words, never pin its first sentence as a title.
fn split_title(text: &str) -> (Option<&str>, &str) {
    let (first, rest) = text.split_once('\n').unwrap_or((text, ""));
    let first = first.trim();
    let heading = markdown::heading(first).map(|(_, title)| title);
    let line = heading.unwrap_or(first);
    let bold = ["**", "__"]
        .into_iter()
        .find_map(|mark| line.strip_prefix(mark)?.strip_suffix(mark));
    if let Some(title) = bold.or(heading).map(str::trim).filter(|s| !s.is_empty()) {
        return (Some(title), rest.trim_start_matches(['\n', '\r']));
    }
    if !rest.is_empty()
        && first.width() <= 40
        && !first.ends_with(['.', '!', '?', '。', '！', '？'])
    {
        return (Some(first), rest);
    }
    (None, text)
}

/// Only the first row has a three-span prefix. A literal star in any of
/// the model's continuation lines must never be replaced by the animation.
pub(super) fn animate(line: &mut Line<'static>, tick: usize) {
    if let [_, mark, _, ..] = line.spans.as_mut_slice() {
        if mark.content == "✳" {
            mark.content = ["✳", "✴", "✳", "✶"][(tick / 4) % 4].into();
        }
    }
}

pub(super) fn render(
    summary: &Summary,
    theme: Theme,
    width: usize,
    indent: usize,
) -> Vec<Line<'static>> {
    let dim = Style::default().fg(theme.dim);
    let bold = dim.add_modifier(Modifier::BOLD);
    let (mark, ink) = match summary.state {
        SummaryState::Hidden => return Vec::new(),
        SummaryState::Live => (theme.glyph("✳", "*"), Style::default().fg(theme.accent)),
        SummaryState::Expanded => (theme.glyph("▾", "v"), dim),
        _ => (theme.glyph("▸", ">"), dim),
    };
    let prefix = vec![
        Span::raw(" ".repeat(indent)),
        Span::styled(mark, ink),
        Span::raw(" "),
    ];
    let room = width.saturating_sub(indent + 2);
    let text = summary.text.trim();
    let (title, body) = split_title(text);
    let single = |label: &str, style| {
        Line::from(Span::styled(
            theme.clip(&sanitize_terminal(label), room),
            style,
        ))
    };
    let wrap = |text: &str, style| {
        markdown::wrap_spans(
            vec![Span::styled(sanitize_terminal(text), style)],
            room,
            vec![],
            vec![],
        )
    };
    let mut lines = Vec::new();
    match summary.state {
        SummaryState::Merged(n) => {
            let unit = if n == 1 { "part" } else { "parts" };
            let label = format!("Thinking summary{}{n} {unit}", theme.separator());
            lines.push(single(&label, dim));
        }
        SummaryState::Folded => {
            let label = title.unwrap_or_else(|| text.lines().next().unwrap_or_default());
            lines.push(single(label, if title.is_some() { bold } else { dim }));
        }
        SummaryState::Live if !summary.expanded => {
            if let Some(title) = title {
                lines.push(single(title, bold));
            }
            // Bound the work per delta even when the model emits a single
            // huge line. Keep the most recent two *display* rows, not lines.
            let mut tail = Vec::new();
            for line in body.lines().rev().filter(|line| !line.trim().is_empty()) {
                let start = line
                    .char_indices()
                    .rev()
                    .nth(room * 3)
                    .map_or(0, |(i, _)| i);
                let plain = sanitize_terminal(&line[start..]);
                if room >= 6 && plain.width() > (2 - tail.len()) * room {
                    let mut rest = plain.as_str();
                    while tail.len() < 2 {
                        let dots = if tail.is_empty() {
                            ""
                        } else {
                            theme.glyphs.ellipsis
                        };
                        let at = tail_start(rest, room - dots.width());
                        tail.push(Line::from(Span::styled(
                            format!("{dots}{}", &rest[at..]),
                            dim,
                        )));
                        rest = rest[..at].trim_end();
                    }
                    break;
                }
                tail.extend(wrap(&plain, dim).into_iter().rev().take(2 - tail.len()));
                if tail.len() == 2 {
                    break;
                }
            }
            lines.extend(tail.into_iter().rev());
        }
        SummaryState::Live | SummaryState::Expanded => {
            if let Some(title) = title {
                lines.extend(wrap(title, bold));
            }
            for line in body.lines() {
                lines.extend(wrap(line, dim));
            }
        }
        SummaryState::Hidden => unreachable!(),
    }
    if let Some((first, rest)) = lines.split_first_mut() {
        first.spans.splice(..0, prefix);
        for row in rest {
            row.spans.insert(0, Span::raw(" ".repeat(indent + 2)));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::super::{ThemeName, Transcript};
    use super::*;

    #[test]
    fn animated_summary_has_one_accent_and_never_animates_literal_stars() {
        for name in ThemeName::ALL {
            let theme = Theme::for_name(name);
            let mut t = Transcript::new();
            t.push_user("同步超时？");
            t.summary_delta("**核对同步配置**\n旧行\n\x1b[31m读取 sync.txt\x1b[0m\n✳");
            let mut lines = t.rendered(theme, 80).lines.clone();
            for row in &mut lines[2..] {
                t.animate_tool(1, row, theme, 4);
            }
            assert_eq!(lines.len(), 5);
            let mark = theme.glyph("✴", "*");
            assert_eq!(lines[2].to_string(), format!("  {mark} 核对同步配置"));
            assert_eq!(lines[3].to_string(), "    读取 sync.txt");
            assert_eq!(lines[4].to_string(), "    ✳");
            assert_eq!(lines[2].spans[1].style, Style::default().fg(theme.accent));
            let dim = Style::default().fg(theme.dim);
            assert_eq!(lines[2].spans[3].style, dim.add_modifier(Modifier::BOLD));
            assert_eq!(lines[3].spans[1].style, dim);
            assert!(lines[2..].iter().all(|row| row.style.bg.is_none()));

            t.finish_summary();
            let row = &t.rendered(theme, 80).lines[2];
            assert_eq!(
                row.to_string(),
                format!("  {} 核对同步配置", theme.glyph("▸", ">"))
            );
        }
    }

    #[test]
    fn streaming_preview_fills_the_last_row_instead_of_orphaning_the_counter() {
        let mut t = Transcript::new();
        let source = "继续核对本地配置、默认配置和命令行传入的参数。".repeat(6);
        for n in 0..10 {
            let progress = format!("进度{n}。");
            t.summary_delta(&format!("{source}{progress}"));
            let rows = t.rendered(Theme::default(), 74);
            assert_eq!(rows.lines.len(), 2);
            assert!(rows.lines[0].to_string().contains('…'));
            assert!(rows.lines[1].to_string().ends_with(&progress));
            assert!(rows
                .lines
                .iter()
                .all(|row| (73..=74).contains(&row.width())));
        }
    }

    #[test]
    fn untitled_chinese_keeps_two_display_rows_then_expands_losslessly() {
        let theme = Theme::default();
        let mut t = Transcript::new();
        t.push_user("问");
        t.summary_delta(&"开始检查".repeat(300));
        t.summary_delta("最新");
        for width in [16, 39, 80, 120] {
            let rendered = t.rendered(theme, width);
            assert_eq!(rendered.lines.len(), 4);
            assert!(rendered
                .lines
                .iter()
                .all(|row| row.width() <= usize::from(width)));
            assert!(rendered.lines[3].to_string().ends_with("最新"));
        }
        t.merge_summaries();
        t.push_assistant("完成");
        {
            let rows = t.rendered(theme, 80);
            assert_eq!(rows.lines[2].to_string(), "  ▸ Thinking summary · 1 part");
            assert_eq!(rows.lines[3].width(), 0);
            assert_eq!(rows.lines[4].to_string(), "  完成");
        }
        assert!(t.toggle_summaries(1));
        let rows = t.rendered(theme, 80);
        let expanded = rows.lines[2..rows.lines.len() - 2]
            .iter()
            .map(|row| row.spans.last().unwrap().content.as_ref())
            .collect::<String>();
        assert_eq!(expanded, t.summary_at(1).unwrap().text);
    }

    #[test]
    fn detailed_read_group_has_no_extra_gap_at_a_hidden_summary() {
        let mut t = Transcript::new();
        t.set_tool_display(crate::config::ToolDisplay::Detailed);
        t.push_user("question");
        for file in ["a.txt", "b.txt"] {
            t.summary_delta("检查文件");
            t.start_tool(file, "read_file", file);
            t.finish_tool(file, "read_file", false, "data", None, 1);
        }
        t.merge_summaries();
        assert_eq!(t.content_offset(4), 0);
        let rows = t.rendered(Theme::default(), 80);
        let after_a = rows.owner.iter().rposition(|&i| i == 2).unwrap() + 1;
        assert_eq!(rows.owner[after_a], 4);
    }

    #[test]
    fn merged_row_abuts_tool_and_expansion_restores_source_order() {
        let mut t = Transcript::new();
        t.push_user("question");
        t.summary_delta("## 核对同步配置\n读取文件");
        t.start_tool("f", "read_file", "sync.txt");
        t.finish_tool("f", "read_file", false, "timeout = 15", None, 1);
        t.summary_delta("__确认超时值__\n正在核对单位。");
        t.merge_summaries();
        t.push_assistant("15 秒");
        for theme in [Theme::default(), Theme::for_name(ThemeName::Mono)] {
            let rows = t.rendered(theme, 80);
            let label = theme.glyph(
                "▸ Thinking summary · 2 parts",
                "> Thinking summary | 2 parts",
            );
            assert_eq!(rows.lines[2].to_string().trim(), label);
            assert!(rows.lines[3].to_string().contains("sync.txt"));
            assert!(!rows.owner.contains(&3));
        }
        assert!(t.toggle_summaries(1));
        let rows = t.rendered(Theme::default(), 80);
        let text = rows
            .lines
            .iter()
            .map(Line::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        let mut remainder = text.as_str();
        for part in [
            "▾ 核对同步配置",
            "读取文件",
            "sync.txt",
            "▾ 确认超时值",
            "正在核对单位。",
            "15 秒",
        ] {
            remainder = remainder.split_once(part).expect(&text).1;
        }
    }
}
