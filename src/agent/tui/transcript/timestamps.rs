//! Time labels decorate rendered rows only. Never reserve text columns or
//! change a message's row count, including while the answer is streaming.
use ratatui::{
    style::Style,
    text::{Line, Span},
};

use super::super::{markdown, theme::Theme};
use super::{Entry, Transcript};
use crate::config::Timestamps;

const DAY: u64 = 86_400;
const LAST_SECOND: u64 = 253_402_300_799; // 9999-12-31 23:59:59 UTC

impl Entry {
    fn timestamp(&self) -> Option<u64> {
        match self {
            Self::User { timestamp, .. } | Self::Assistant { timestamp, .. } => *timestamp,
            _ => None,
        }
        .filter(|at| *at <= LAST_SECOND)
    }
}

impl Transcript {
    pub(in crate::agent::tui) fn message_started(&mut self, assistant: bool, timestamp: u64) {
        if assistant {
            // A continuation can add more tokens to the same visible message.
            self.streaming_at.get_or_insert(timestamp);
            self.live.get_mut().take();
            return;
        }
        self.streaming_at = None;
        // The composer has already displayed the question optimistically.
        if let Some((
            index,
            Entry::User {
                timestamp: slot, ..
            },
        )) = self
            .entries
            .iter_mut()
            .enumerate()
            .rev()
            .find(|(_, entry)| matches!(entry, Entry::User { .. }))
        {
            *slot = Some(timestamp);
            self.stamps[index] = self.alloc_stamp();
            self.bump();
        }
    }

    fn timestamp_at(&self, index: usize) -> Option<u64> {
        if index == self.entries.len() {
            self.streaming_at.filter(|at| *at <= LAST_SECOND)
        } else {
            self.entries.get(index).and_then(Entry::timestamp)
        }
    }

    pub(in crate::agent::tui) fn full_timestamp(&self, index: usize) -> Option<String> {
        if self.reading_prefs.timestamps == Timestamps::Off {
            return None;
        }
        let at = self.timestamp_at(index)?;
        Some(format!("{} {}:{:02} UTC", date(at), clock(at), at % 60))
    }

    fn time_label(&self, index: usize) -> Option<String> {
        match self.reading_prefs.timestamps {
            Timestamps::Off => None,
            Timestamps::Full => self.full_timestamp(index),
            Timestamps::Brief => {
                let at = self.timestamp_at(index)?;
                let previous = self.entries[..index]
                    .iter()
                    .rev()
                    .find_map(Entry::timestamp);
                let new_day = previous.is_some_and(|prev| prev / DAY != at / DAY);
                if !new_day
                    && !matches!(self.entries.get(index), Some(Entry::User { .. }))
                    && previous.is_some_and(|prev| prev.abs_diff(at) < 300)
                {
                    return None;
                }
                if new_day {
                    Some(format!("{} {} UTC", date(at), clock(at)))
                } else {
                    Some(format!("{} UTC", clock(at)))
                }
            }
        }
    }

    /// On-screen highlighting must ignore the padded annotation even for
    /// queries that also match the message itself (e.g. "UTC").
    pub(in crate::agent::tui) fn highlight_text(&self, index: usize, line: &Line<'_>) -> String {
        let mut text = line.to_string();
        if let Some(last) = line.spans.last() {
            let span = last.content.as_ref();
            if span.starts_with("  ")
                && span.ends_with(" UTC")
                && self.time_label(index).as_deref() == Some(span.trim_start())
            {
                text.truncate(text.len() - span.len());
            }
        }
        text
    }

    pub(super) fn decorate_time(
        &self,
        index: usize,
        rows: &mut [Line<'static>],
        theme: Theme,
        width: usize,
    ) {
        let Some(label) = self.time_label(index) else {
            return;
        };
        // Only decorate prose. A table occupies its own paragraph; a code
        // header can immediately follow the last line of a paragraph.
        let answer = self.assistant_at(index);
        if let Some(text) = answer {
            let text = text.trim_start();
            let mut lines = text.split_inclusive('\n');
            let first = lines.next().unwrap_or_default();
            let second = lines.next().unwrap_or_default();
            if markdown::fence_parts(first).is_some()
                || (first.contains('|')
                    && second.contains('|')
                    && !markdown::table_blocks(&text[..first.len() + second.len()]).is_empty())
            {
                return;
            }
        }
        for row in rows {
            let Some(first) = row
                .spans
                .iter()
                .find(|span| !span.content.trim().is_empty())
            else {
                break;
            };
            if answer.is_some()
                && first.style.bg.is_some()
                && first.content.starts_with(theme.glyphs.rail_top)
            {
                break;
            }
            let used = row.width();
            let room = width.saturating_sub(used);
            if used > 0 && room >= label.len() + 2 {
                row.spans.push(Span::styled(
                    format!("{label:>room$}"),
                    Style::default().fg(theme.dim),
                ));
                break;
            }
        }
    }
}

fn clock(at: u64) -> String {
    format!("{:02}:{:02}", at / 3600 % 24, at / 60 % 60)
}

// Gregorian 400-year cycles starting in March put the leap day at year end.
// The Unix epoch is day 719468 counted from 0000-03-01.
fn date(at: u64) -> String {
    let days = at / DAY + 719_468;
    let cycle = days / 146_097;
    let d = days % 146_097;
    let y = (d - d / 1460 + d / 36_524 - d / 146_096) / 365;
    let day_of_year = d - (365 * y + y / 4 - y / 100);
    let m = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * m + 2) / 5 + 1;
    let month = if m < 10 { m + 3 } else { m - 9 };
    let year = cycle * 400 + y + u64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Density, Reading};

    fn view(t: &Transcript, width: u16) -> String {
        t.rendered(Theme::default(), width)
            .lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn first_token_time_survives_streaming_and_day_boundaries() {
        let theme = Theme::default();
        let mut t = Transcript::new();
        t.push_user("历史问题");
        t.push_assistant("旧会话无时间");
        t.push_user("新问题");
        let off = view(&t, 80);
        t.message_started(false, 1_735_689_599);
        assert_eq!(view(&t, 80), off);
        assert_eq!(t.full_timestamp(2), None);
        t.set_reading_prefs(Reading {
            timestamps: Timestamps::Brief,
            ..Reading::default()
        });
        assert_eq!(t.full_timestamp(0), None);
        assert_eq!(t.full_timestamp(1), None);
        assert_eq!(view(&t, 80).matches("UTC").count(), 1);
        assert!(view(&t, 80).contains("23:59 UTC"));
        t.message_started(true, 1_735_689_601);
        t.append_delta("跨日");
        assert!(t
            .live_rows(theme, 80)
            .rows
            .iter()
            .any(|row| row.to_string().contains("2025-01-01 00:00 UTC")));
        t.message_started(true, 1_735_689_999);
        t.append_delta("回答");
        t.set_reading_prefs(Reading {
            timestamps: Timestamps::Full,
            ..Reading::default()
        });
        let expected = "2025-01-01 00:00:01 UTC";
        assert!(t
            .live_rows(theme, 80)
            .rows
            .iter()
            .any(|row| row.to_string().contains(expected)));
        assert!(t.search("UTC").is_empty());
        assert!(t.flush_streaming());
        let index = t.last_assistant_index().unwrap();
        assert_eq!(t.full_timestamp(index).as_deref(), Some(expected));
        assert_eq!(t.entry_text(index).as_deref(), Some("跨日回答"));
        assert_eq!(t.last_assistant(), Some("跨日回答"));
        assert!(t.search("UTC").is_empty());
        assert!(view(&t, 80).contains(expected));
        assert!(!view(&t, 21).contains("UTC"));
        assert!(view(&t, 21).contains("跨日回答"));
        t.clear();
        t.push_assistant_at("跨日回答 UTC", Some(1_735_689_601));
        assert!(view(&t, 80).contains(expected));
        let row = &t.rendered(theme, 80).lines[0];
        assert_eq!(t.highlight_text(0, row).trim(), "跨日回答 UTC");
    }

    #[test]
    fn compact_layout_keeps_content_and_brief_times_independent() {
        let mut t = Transcript::new();
        for i in 0..6u64 {
            let at = 1_709_164_800 + i * 600;
            t.push_user_at(format!("问题 {i}"), Some(at));
            t.push_assistant_at(
                "答复。\n\n第二段。",
                Some(at + if i == 5 { 300 } else { 1 }),
            );
        }
        for width in [80, 120] {
            let original = view(&t, width);
            t.set_reading_prefs(Reading {
                density: Density::Compact,
                ..Reading::default()
            });
            let compact = view(&t, width);
            assert!(compact.lines().count() < original.lines().count());
            assert!(compact.split_whitespace().eq(original.split_whitespace()));
            assert_eq!(compact.matches("答复。\n\n").count(), 6);
            t.set_reading_prefs(Reading {
                timestamps: Timestamps::Brief,
                ..t.reading_prefs
            });
            let brief = view(&t, width);
            assert_eq!(brief.matches("UTC").count(), 7);
            assert!(brief.contains("00:55 UTC"));
            assert_eq!(brief.lines().count(), compact.lines().count());
            assert_eq!(
                t.full_timestamp(0).as_deref(),
                Some("2024-02-29 00:00:00 UTC")
            );
            t.set_reading_prefs(Reading::default());
            assert_eq!(view(&t, width), original);
        }
    }

    #[test]
    fn time_falls_back_to_details_for_non_prose_blocks() {
        let mut t = Transcript::new();
        t.set_reading_prefs(Reading {
            timestamps: Timestamps::Full,
            ..Reading::default()
        });
        for answer in [
            "~~~rust\nfn main() {}\n~~~",
            "| A | B |\n|---|---|\n| 1 | 2 |",
        ] {
            t.push_assistant_at(answer, Some(1_735_689_600));
            let index = t.last_assistant_index().unwrap();
            assert!(t.full_timestamp(index).is_some());
            assert_eq!(t.entry_text(index).as_deref(), Some(answer));
        }
        assert!(!view(&t, 120).contains("UTC"));
    }
}
