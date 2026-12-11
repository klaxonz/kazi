use ratatui::layout::Rect;
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::super::theme::Theme;
use super::super::transcript::SearchHit;
use super::super::SwitchError;
use super::list::{draw_list, ListFeedback, ListModal};
use super::Hit;
use crate::agent::console;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PickerRow {
    // Indices into the append-only candidate list identify exact choices even
    // when filtered rows get reranked by live discovery.
    Choice(usize),
    BrowseAll,
    BackToRecent,
}

#[derive(Debug, Clone)]
struct ModelPicker {
    id: u64,
    recent_count: usize,
    current_verified: bool,
    browsing: bool,
    loading: bool,
    validation: ModelValidation,
}

#[derive(Debug, Clone)]
enum ModelValidation {
    Ready,
    Checking,
    Failed(PickerFailure),
}

#[derive(Debug, Clone)]
struct PickerFailure {
    error: SwitchError,
    detail_scroll: Option<std::cell::Cell<usize>>,
}

/// A filtered list of choices drawn as a centred modal.
#[derive(Debug, Clone)]
pub struct Picker {
    title: String,
    all: Vec<String>,
    filter: String,
    pub cursor: usize,
    current: Option<String>,
    model: Option<ModelPicker>,
}

impl Picker {
    pub fn new(title: impl Into<String>, all: Vec<String>, current: Option<&str>) -> Self {
        let cursor = current
            .and_then(|c| all.iter().position(|m| m == c))
            .unwrap_or(0);
        Self {
            title: title.into(),
            all,
            filter: String::new(),
            cursor,
            current: current.map(str::to_string),
            model: None,
        }
    }

    pub(in super::super) fn models(
        id: u64,
        mut catalog: Vec<String>,
        current: Option<&str>,
        recent: &[String],
    ) -> Self {
        let mut all: Vec<_> = current.into_iter().map(str::to_owned).collect();
        all.extend(
            recent
                .iter()
                .filter(|id| Some(id.as_str()) != current)
                .cloned(),
        );
        let recent_count = all.len();
        catalog.retain(|id| !all.contains(id));
        all.append(&mut catalog);
        let mut picker = Self::new("select model", all, current);
        picker.model = Some(ModelPicker {
            id,
            recent_count,
            current_verified: current.is_some_and(|id| recent.iter().any(|seen| seen == id)),
            browsing: false,
            loading: true,
            validation: ModelValidation::Ready,
        });
        picker
    }

    pub(in super::super) fn model_id(&self) -> Option<u64> {
        self.model.as_ref().map(|model| model.id)
    }

    fn rows(&self) -> Vec<PickerRow> {
        if !self.filter.trim().is_empty() {
            let needle = self.filter.to_lowercase();
            let mut matches: Vec<_> = self
                .all
                .iter()
                .enumerate()
                .filter_map(|(i, id)| id.to_lowercase().find(&needle).map(|rank| (rank, i)))
                .collect();
            matches.sort_unstable();
            return matches
                .into_iter()
                .map(|(_, i)| PickerRow::Choice(i))
                .collect();
        }
        match &self.model {
            Some(model) if model.browsing => std::iter::once(PickerRow::BackToRecent)
                .chain((0..self.all.len()).map(PickerRow::Choice))
                .collect(),
            Some(model) => (0..model.recent_count)
                .map(PickerRow::Choice)
                .chain(std::iter::once(PickerRow::BrowseAll))
                .collect(),
            None => (0..self.all.len()).map(PickerRow::Choice).collect(),
        }
    }

    pub(in super::super) fn toggle_catalog(&mut self) {
        if let Some(model) = self
            .model
            .as_mut()
            .filter(|_| self.filter.trim().is_empty())
        {
            model.browsing = !model.browsing;
            self.cursor = usize::from(model.browsing && !self.all.is_empty());
            model.validation = ModelValidation::Ready;
        }
    }

    pub(in super::super) fn checking(&self) -> bool {
        self.model
            .as_ref()
            .is_some_and(|p| matches!(p.validation, ModelValidation::Checking))
    }

    pub(in super::super) fn begin_validation(&mut self) {
        if let Some(model) = self.model.as_mut() {
            model.validation = ModelValidation::Checking;
        }
    }

    pub(in super::super) fn fail_validation(&mut self, error: SwitchError) {
        if let Some(model) = self.model.as_mut() {
            model.validation = ModelValidation::Failed(PickerFailure {
                error,
                detail_scroll: None,
            });
        }
    }

    fn failure(&self) -> Option<&PickerFailure> {
        match &self.model.as_ref()?.validation {
            ModelValidation::Failed(failure) => Some(failure),
            _ => None,
        }
    }

    pub(in super::super) fn toggle_details(&mut self) -> bool {
        if let Some(ModelPicker {
            validation: ModelValidation::Failed(failure),
            ..
        }) = self.model.as_mut()
        {
            failure.detail_scroll = failure.detail_scroll.is_none().then(Default::default);
            true
        } else {
            false
        }
    }

    pub(in super::super) fn scroll_details(&self, delta: isize) -> bool {
        if let Some(scroll) = self
            .failure()
            .and_then(|failure| failure.detail_scroll.as_ref())
        {
            scroll.set(scroll.get().saturating_add_signed(delta));
            true
        } else {
            false
        }
    }

    fn clear_failure(&mut self) {
        if self.failure().is_some() {
            self.model
                .as_mut()
                .expect("only model pickers validate")
                .validation = ModelValidation::Ready;
        }
    }

    pub fn move_cursor(&mut self, delta: isize) {
        if self.checking() {
            return;
        }
        let last = self.rows().len().saturating_sub(1);
        let next = self.cursor.min(last).saturating_add_signed(delta).min(last);
        if next != self.cursor {
            self.cursor = next;
            self.clear_failure();
        }
    }

    pub(in super::super) fn click(&mut self, cursor: usize) {
        if self.checking() {
            return;
        }
        if cursor != self.cursor {
            self.cursor = cursor;
            self.clear_failure();
        }
        if matches!(
            self.rows().get(cursor),
            Some(PickerRow::BrowseAll | PickerRow::BackToRecent)
        ) {
            self.toggle_catalog();
        }
    }

    pub(in super::super) fn activate(&mut self) -> Option<String> {
        match *self.rows().get(self.cursor)? {
            PickerRow::Choice(i) => Some(self.all[i].clone()),
            PickerRow::BrowseAll | PickerRow::BackToRecent => {
                self.toggle_catalog();
                None
            }
        }
    }

    pub fn push_filter(&mut self, c: char) {
        self.filter.push(c);
        self.cursor = 0;
        self.clear_failure();
    }

    pub fn pop_filter(&mut self) {
        if self.filter.pop().is_some() {
            self.clear_failure();
        }
        self.cursor = 0;
    }

    pub(in super::super) fn paste_filter(&mut self, text: &str) {
        if self.model.is_some() && !self.checking() && !text.trim().is_empty() {
            self.filter.push_str(text.trim());
            self.cursor = 0;
            self.clear_failure();
        }
    }

    /// Ignore discovery from another opening of the modal.
    pub(in super::super) fn merge_models(&mut self, id: u64, rows: Vec<String>) {
        let Some(model) = self.model.as_mut().filter(|model| model.id == id) else {
            return;
        };
        model.loading = false;
        let chosen = self.rows().get(self.cursor).copied();
        for row in rows {
            if !self.all.contains(&row) {
                self.all.push(row);
            }
        }
        self.cursor = chosen
            .and_then(|row| self.rows().iter().position(|candidate| *candidate == row))
            .unwrap_or(0);
    }
}

/// Type-to-filter command list (`/` or Ctrl+K).
#[derive(Debug, Clone, Default)]
pub struct Palette {
    pub query: String,
    pub cursor: usize,
}

impl Palette {
    pub fn rows(&self) -> Vec<(String, String)> {
        let all = console::command_rows("/");
        if self.query.trim().is_empty() {
            return all;
        }
        let needle = self.query.trim().trim_start_matches('/');
        let mut scored: Vec<(i32, (String, String))> = all
            .into_iter()
            .filter_map(|(cmd, help)| {
                let hay = cmd.trim_start_matches('/');
                super::fuzzy_score(needle, hay)
                    .or_else(|| super::fuzzy_score(&needle.to_lowercase(), &help.to_lowercase()))
                    .map(|s| (s, (cmd, help)))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1 .0.cmp(&b.1 .0)));
        scored.into_iter().map(|(_, row)| row).collect()
    }

    pub fn move_cursor(&mut self, delta: isize) {
        let len = self.rows().len();
        if len == 0 {
            self.cursor = 0;
            return;
        }
        let cur = self.cursor.min(len - 1) as isize;
        self.cursor = (cur + delta).clamp(0, len as isize - 1) as usize;
    }

    pub fn selected(&self) -> Option<String> {
        self.rows().get(self.cursor).map(|(cmd, _)| cmd.clone())
    }

    /// Only the command name (no `<args>` placeholders) for the input line.
    pub fn selected_command(&self) -> Option<String> {
        self.selected()
            .and_then(|row| row.split_whitespace().next().map(str::to_string))
    }

    pub fn push(&mut self, c: char) {
        self.query.push(c);
        self.cursor = 0;
    }

    pub fn pop(&mut self) {
        self.query.pop();
        self.cursor = 0;
    }
}

/// Fuzzy subsequence score: higher is better, `None` when not a subsequence.
/// Consecutive matches and word starts score extra; case is ignored.
pub fn fuzzy_score(needle: &str, haystack: &str) -> Option<i32> {
    let needle = needle.trim();
    if needle.is_empty() {
        return Some(0);
    }
    let hay: Vec<char> = haystack.chars().collect();
    let mut score = 0i32;
    let mut h = 0usize;
    let mut last_hit: Option<usize> = None;
    for n in needle.chars() {
        let lower = n.to_ascii_lowercase();
        let mut found = false;
        while h < hay.len() {
            let c = hay[h];
            if c.to_ascii_lowercase() == lower {
                score += 1;
                if last_hit == Some(h.wrapping_sub(1)) {
                    score += 3; // consecutive run
                }
                if h == 0 || !hay[h - 1].is_alphanumeric() {
                    score += 4; // word start
                }
                last_hit = Some(h);
                h += 1;
                found = true;
                break;
            }
            h += 1;
        }
        if !found {
            return None;
        }
    }
    // prefer short haystacks when the score ties
    Some(score * 10 - haystack.chars().count() as i32)
}

/// Incremental transcript search (`Ctrl+F`).
#[derive(Debug, Clone, Default)]
pub struct Search {
    pub query: String,
    pub cursor: usize,
    pub hits: Vec<SearchHit>,
}

impl Search {
    pub fn move_cursor(&mut self, delta: isize) {
        if self.hits.is_empty() {
            self.cursor = 0;
            return;
        }
        let cur = self.cursor.min(self.hits.len() - 1) as isize;
        self.cursor = (cur + delta).clamp(0, self.hits.len() as isize - 1) as usize;
    }

    pub fn push(&mut self, c: char) {
        self.query.push(c);
        self.cursor = 0;
    }

    pub fn pop(&mut self) {
        self.query.pop();
        self.cursor = 0;
    }
}

pub(super) fn draw_palette(f: &mut Frame, screen: Rect, theme: Theme, p: &Palette) -> Option<Hit> {
    let rows = p.rows();
    let badge = format!(
        "{} match{}",
        rows.len(),
        if rows.len() == 1 { "" } else { "es" }
    );
    draw_list(
        f,
        screen,
        theme,
        ListModal {
            title: "commands",
            rows: &rows,
            cursor: p.cursor,
            filter_label: Some(theme.glyphs.prompt),
            filter_query: &p.query,
            filter_placeholder: "type to filter commands…",
            badge,
            footer: "↑/↓ move · Enter fill · Esc cancel".to_string(),
            max_width: 96,
            expand_clipped: false,
            failure: None,
        },
    )
}

pub(super) fn draw_picker(f: &mut Frame, screen: Rect, theme: Theme, p: &Picker) -> Option<Hit> {
    let model = p.model.as_ref();
    let rows: Vec<(String, String)> = p
        .rows()
        .iter()
        .map(|row| match *row {
            PickerRow::Choice(i) => {
                let id = &p.all[i];
                let current = Some(id.as_str()) == p.current.as_deref();
                let status = if let Some(model) = model {
                    match (
                        current,
                        i < model.recent_count && (!current || model.current_verified),
                    ) {
                        (true, true) => "verified · current",
                        (true, false) => "unverified · current",
                        (false, true) => "verified",
                        (false, false) => "unverified",
                    }
                    .to_string()
                } else if current {
                    format!("{} current", theme.glyphs.dot)
                } else {
                    String::new()
                };
                (id.clone(), status)
            }
            PickerRow::BrowseAll => ("Browse all models".into(), String::new()),
            PickerRow::BackToRecent => ("Back to recent models".into(), String::new()),
        })
        .collect();
    let (title, placeholder, badge, mut footer) = if let Some(model) = model {
        let searching = !p.filter.trim().is_empty();
        let (title, navigation) = if searching {
            ("search models", "")
        } else if model.browsing {
            ("all models", "Tab recent · ")
        } else {
            (p.title.as_str(), "Tab all models · ")
        };
        (
            title,
            "type to search all models…",
            if model.loading {
                "discovering…".into()
            } else {
                String::new()
            },
            format!("{navigation}↑/↓ move · Enter select · Esc close"),
        )
    } else {
        (
            p.title.as_str(),
            "type to filter…",
            format!(
                "{} choice{}",
                rows.len(),
                if rows.len() == 1 { "" } else { "s" }
            ),
            "↑/↓ move · Enter select · Esc cancel".to_string(),
        )
    };
    let failure = p.failure();
    if p.checking() {
        footer = "Validating model… · Esc cancel".into();
    } else if let Some(failure) = failure {
        footer = if failure.detail_scroll.is_some() {
            "F2 hide details · PgUp/PgDn scroll · Enter select · Esc close".into()
        } else {
            format!("F2 details · {footer}")
        };
    }
    // Keep the border width steady as the filter changes.
    let longest = p
        .all
        .iter()
        .map(|id| UnicodeWidthStr::width(id.as_str()))
        .max()
        .unwrap_or(0);
    let right_w = if model.is_some() {
        UnicodeWidthStr::width("unverified · current") + 2
    } else if p.current.is_some() {
        UnicodeWidthStr::width(theme.glyphs.dot) + " current".len() + 2
    } else {
        0
    };
    draw_list(
        f,
        screen,
        theme,
        ListModal {
            title,
            rows: &rows,
            cursor: p.cursor,
            filter_label: Some("filter:"),
            filter_query: &p.filter,
            filter_placeholder: placeholder,
            badge,
            footer,
            max_width: (longest + right_w + 6).clamp(96, 160) as u16,
            expand_clipped: true,
            failure: failure.map(|failure| ListFeedback {
                summary: &failure.error.summary,
                details: failure
                    .detail_scroll
                    .as_ref()
                    .map(|scroll| (failure.error.details.as_str(), scroll)),
            }),
        },
    )
}

pub(super) fn draw_search(f: &mut Frame, screen: Rect, theme: Theme, s: &Search) -> Option<Hit> {
    let rows: Vec<(String, String)> = s
        .hits
        .iter()
        .enumerate()
        .map(|(i, hit)| (hit.preview.clone(), format!("#{}", i + 1)))
        .collect();
    let badge = if s.query.trim().is_empty() {
        "search".to_string()
    } else {
        format!(
            "{} match{}",
            rows.len(),
            if rows.len() == 1 { "" } else { "es" }
        )
    };
    draw_list(
        f,
        screen,
        theme,
        ListModal {
            title: "search",
            rows: &rows,
            cursor: s.cursor,
            filter_label: Some("find:"),
            filter_query: &s.query,
            filter_placeholder: "type to search the transcript…",
            badge,
            footer: "↑/↓ move · Enter jump · Esc close".to_string(),
            max_width: 96,
            expand_clipped: false,
            failure: None,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::{Picker, PickerRow};

    #[test]
    fn picker_filters_sorts_and_clamps() {
        let mut p = Picker::new(
            "models",
            vec!["gpt-4o".into(), "gpt-4o-mini".into(), "claude".into()],
            Some("gpt-4o"),
        );
        assert_eq!(p.rows().len(), 3);
        p.push_filter('g');
        assert_eq!(p.rows().len(), 2);
        p.move_cursor(-5);
        assert_eq!(p.cursor, 0);
        p.move_cursor(99);
        assert_eq!(p.cursor, 1);
        assert_eq!(p.activate().as_deref(), Some("gpt-4o-mini"));
        p.pop_filter();
        assert_eq!(p.filter, "");
    }

    #[test]
    fn model_picker_preserves_exact_selection_across_late_discovery() {
        let mut p = Picker::models(
            2,
            vec!["long-gateway/model".into(), "gateway/current".into()],
            Some("gateway/current"),
            &["gateway/recent".into()],
        );
        assert_eq!(
            p.rows(),
            vec![
                PickerRow::Choice(0),
                PickerRow::Choice(1),
                PickerRow::BrowseAll
            ]
        );
        p.click(2);
        assert_eq!(p.rows().len(), 4, "the catalog is reachable by mouse");
        p.toggle_catalog();
        p.paste_filter("model");
        assert_eq!(p.activate().as_deref(), Some("long-gateway/model"));

        p.merge_models(1, vec!["model/stale".into()]);
        assert!(p.model.as_ref().unwrap().loading);
        assert_eq!(p.rows().len(), 1);
        p.merge_models(
            2,
            vec!["model/better-match".into(), "long-gateway/model".into()],
        );
        assert_eq!(p.rows().len(), 2);
        assert_eq!(p.activate().as_deref(), Some("long-gateway/model"));
        p.move_cursor(-1);
        assert_eq!(p.activate().as_deref(), Some("model/better-match"));
    }
}
