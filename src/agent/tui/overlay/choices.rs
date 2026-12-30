use std::cell::Cell;
use std::collections::{BTreeMap, HashSet};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use ratatui::layout::{Position, Rect};
use ratatui::text::Line;
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::super::model_switch::ModelState;
use super::super::theme::Theme;
use super::super::transcript::SearchHit;
use super::super::{ui, Screen, SwitchError};
use super::list::{draw_dock, draw_list, CatalogDetails, Dock, ListFeedback, ListModal};
use super::Hit;
use crate::agent::console;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PickerRow {
    // Indices belong to one catalog snapshot. A refresh reselects by full ID.
    Choice(usize),
    BrowseAll,
    BackToRecent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum ModelAction {
    Default,
    Backup,
    Retry(u64),
}

impl ModelAction {
    fn keys(self) -> &'static str {
        match self {
            Self::Retry(_) => "y retry · Esc cancel",
            _ => "y save · Esc cancel",
        }
    }

    fn draw(self, f: &mut Frame, screen: Rect, ui: &Screen, model: &str) -> Option<Hit> {
        let theme = ui.theme;
        let (title, note) = match self {
            Self::Default => (
                "Save launch default".into(),
                "Writes to config for future chats.",
            ),
            Self::Backup => (
                "Save backup model".into(),
                "Writes to config. Turns off automatic fallback.",
            ),
            Self::Retry(id) => (
                format!("Retry task #{id}?"),
                "Switch model and resend with chat history.",
            ),
        };
        let width = super::modal_width(screen, 72).saturating_sub(4) as usize;
        let mut lines = Vec::new();
        for (text, style) in [(model, theme.heading_style()), (note, theme.body())] {
            for part in super::wrap_identifier(text, width, usize::from(screen.height) + 1) {
                lines.push(Line::styled(part, style));
            }
        }
        if let Self::Retry(id) = self {
            let task = ui.transcript.task_receipt(id)?;
            let goal = super::super::theme::sanitize_terminal(&task.goal).replace('\n', " ");
            for part in super::wrap_identifier(&goal, width, 2) {
                lines.push(Line::styled(part, theme.body()));
            }
        }
        // Never arm a clipped confirmation, including after a resize.
        if width < 22 || title.width() > width || lines.len() + 4 > screen.height as usize {
            ui::sheet(f, screen, theme, "Enlarge to confirm", "Esc");
            return None;
        }
        let rect = super::centred(screen, 72, lines.len() as u16 + 4);
        ui::sheet(f, rect, theme, &title, "");
        let inner = ui::inset(rect, 2);
        for (i, line) in lines.into_iter().enumerate() {
            f.render_widget(line, ui::row(inner, i as u16 + 1));
        }
        let footer = ui::bottom(inner, 1);
        super::draw_shortcuts(f, footer, theme, self.keys());
        Some(Hit::footer(footer))
    }
}

#[derive(Debug, Clone)]
struct ModelPicker {
    id: u64,
    recent: Vec<String>,
    recent_count: usize,
    first: Cell<usize>,
    browsing: bool,
    loading: bool,
    sources: BTreeMap<String, String>,
    statuses: BTreeMap<String, String>,
    current_missing: bool,
    fallback: Option<String>,
    default_id: Option<String>,
    recovery: Option<u64>,
    pending: Option<(ModelAction, String)>,
}

#[derive(Debug, Clone)]
struct PickerFailure {
    error: SwitchError,
    detail_scroll: Option<std::cell::Cell<usize>>,
}

/// A filtered list of choices with an inspector for the current selection.
#[derive(Debug, Clone)]
pub struct Picker {
    title: String,
    all: Vec<String>,
    filter: String,
    pub cursor: usize,
    current: Option<String>,
    model: Option<Box<ModelPicker>>,
    failure: Option<PickerFailure>,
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
            failure: None,
        }
    }

    pub(in super::super) fn models(
        id: u64,
        catalog: Vec<String>,
        current: Option<&str>,
        recent: &[String],
    ) -> Self {
        let mut all: Vec<_> = current.into_iter().map(str::to_owned).collect();
        for id in recent {
            if !all.contains(id) {
                all.push(id.clone());
            }
        }
        let recent_count = all.len();
        all.extend(catalog);
        let mut seen = std::collections::HashSet::new();
        all.retain(|id| seen.insert(id.clone()));
        let mut picker = Self::new("select model", all, current);
        picker.model = Some(Box::new(ModelPicker {
            id,
            recent: picker.all[..recent_count].to_vec(),
            recent_count,
            first: Cell::default(),
            browsing: false,
            loading: true,
            sources: BTreeMap::new(),
            statuses: BTreeMap::new(),
            current_missing: false,
            fallback: None,
            default_id: None,
            recovery: None,
            pending: None,
        }));
        picker
    }

    pub(in super::super) fn configure_models(
        &mut self,
        fallback: Option<&str>,
        recovery: Option<u64>,
        suggestion: Option<&str>,
    ) {
        if let Some(model) = self.model.as_mut() {
            model.fallback = fallback.map(str::to_owned);
            model.recovery = recovery;
            if let Some(index) = self
                .all
                .iter()
                .position(|row| Some(row.as_str()) == suggestion)
            {
                model.browsing = index >= model.recent_count;
                self.cursor = index + usize::from(model.browsing && model.recent_count > 1);
            } else if recovery.is_some() {
                model.browsing = true;
                self.cursor = usize::from(self.has_catalog_tabs());
            }
        }
    }

    // The active model is always first. A separate recent list only helps
    // when it offers alternatives and excludes part of the full catalog.
    fn has_catalog_tabs(&self) -> bool {
        self.filter.trim().is_empty()
            && self
                .model
                .as_ref()
                .is_some_and(|model| model.recent_count > 1 && model.recent_count < self.all.len())
    }

    pub(in super::super) fn selected_model(&self) -> Option<&str> {
        self.model.as_ref()?;
        match self.rows().get(self.cursor)? {
            PickerRow::Choice(index) => Some(&self.all[*index]),
            _ => None,
        }
    }

    pub(in super::super) fn update_markers(
        &mut self,
        default_id: Option<String>,
        fallback: Option<String>,
    ) {
        if let Some(model) = self.model.as_mut() {
            model.default_id = default_id;
            model.fallback = fallback;
            self.failure = None;
        }
    }

    pub(in super::super) fn recovery(&self) -> Option<u64> {
        self.model.as_ref()?.recovery
    }

    pub(in super::super) fn clear_error(&mut self) {
        self.failure = None;
    }

    fn pending(&self) -> Option<&(ModelAction, String)> {
        self.model.as_ref()?.pending.as_ref()
    }

    pub(in super::super) fn confirming(&self) -> bool {
        self.pending().is_some()
    }

    pub(in super::super) fn request(&mut self, number: u8) {
        let Some(id) = self.selected_model().map(str::to_owned) else {
            return;
        };
        let Some(model) = &mut self.model else {
            return;
        };
        let action = match (number, model.recovery) {
            (6, _) => ModelAction::Default,
            (7, _) => ModelAction::Backup,
            (8, Some(id)) => ModelAction::Retry(id),
            _ => return,
        };
        model.pending = Some((action, id));
    }

    pub(in super::super) fn decision(
        &mut self,
        key: KeyEvent,
        hit: Option<Hit>,
        theme: Theme,
    ) -> Option<(ModelAction, String)> {
        if !key.modifiers.is_empty() || key.kind != KeyEventKind::Press {
            return None;
        }
        let (action, id) = self.pending()?;
        let confirmed = key.code == KeyCode::Char('y')
            && hit.is_some_and(|h| ui::shows_shortcut(h.footer, theme, action.keys(), key.code))
            && self.selected_model() == Some(id);
        if confirmed || key.code == KeyCode::Esc {
            return self.model.as_mut()?.pending.take().filter(|_| confirmed);
        }
        None
    }

    fn footer(&self, width: u16) -> String {
        if self
            .failure
            .as_ref()
            .is_some_and(|failure| failure.detail_scroll.is_some())
        {
            return "F2 hide details · PgUp/PgDn scroll · Esc back".into();
        }
        let mut hints = Vec::new();
        let selected = self.selected_model();
        if selected.is_some() || (self.model.is_none() && !self.rows().is_empty()) {
            hints.push("Enter select");
        } else if self.rows().get(self.cursor).is_some() {
            hints.push("Enter open");
        }
        if self.failure.is_some() {
            hints.push("F2 details");
        }
        if selected.is_some() && self.recovery().is_some() {
            hints.push("F8 retry");
        }
        if self.has_catalog_tabs() {
            hints.push(if self.model.as_ref().is_some_and(|m| m.browsing) {
                "Tab recent"
            } else {
                "Tab all"
            });
        } else if !self.filter.is_empty() {
            hints.push("Ctrl+U clear");
        }
        let exit = if width < 68 { "Esc" } else { "Esc close" };
        hints.push(exit);
        let mut footer = hints.join(" · ");
        if self.model.is_some() {
            let mut groups = vec!["F5 refresh · Shift+F5 all"];
            if selected.is_some() {
                groups.push("F9 test · F6 default · F7 backup");
            }
            for group in groups {
                let last = footer.lines().next_back().unwrap_or_default();
                footer.push_str(if last.width() + group.width() + 4 > usize::from(width) {
                    "\n"
                } else {
                    " · "
                });
                footer.push_str(group);
            }
        }
        footer
    }

    fn legend(&self, width: u16, expanded: bool) -> String {
        if expanded {
            self.footer(width)
        } else if self.recovery().is_some()
            && self.selected_model().is_some()
            && !self.scroll_details(0)
        {
            "Enter select · F8 retry · Esc".into()
        } else {
            String::new()
        }
    }

    pub(in super::super) fn shortcut(
        &self,
        hit: Hit,
        position: Position,
        ui: &Screen,
    ) -> Option<KeyEvent> {
        let theme = ui.theme;
        if let Some((action, _)) = self.pending() {
            return ui::shortcut_event(hit.footer, theme, action.keys(), position);
        }
        ui::shortcut_event(
            hit.footer,
            theme,
            &self.legend(hit.footer.width, ui.menu_keys),
            position,
        )
    }

    pub(in super::super) fn model_id(&self) -> Option<u64> {
        self.model.as_ref().map(|model| model.id)
    }

    fn rows(&self) -> Vec<PickerRow> {
        if !self.filter.trim().is_empty() {
            let needle = self.filter.trim().to_lowercase();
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
        match self.model.as_ref().filter(|_| self.has_catalog_tabs()) {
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
        if !self.has_catalog_tabs() {
            return;
        }
        let selected = self.rows().get(self.cursor).copied();
        if let Some(model) = self.model.as_mut() {
            model.browsing = !model.browsing;
            let first = usize::from(model.browsing);
            self.cursor = selected
                .and_then(|row| self.rows().iter().position(|candidate| *candidate == row))
                .unwrap_or(first);
            self.failure = None;
        }
    }

    pub(in super::super) fn show_error(&mut self, error: SwitchError) {
        self.failure = Some(PickerFailure {
            error,
            detail_scroll: None,
        });
    }

    pub(in super::super) fn toggle_details(&mut self) -> bool {
        if let Some(failure) = self.failure.as_mut() {
            failure.detail_scroll = failure.detail_scroll.is_none().then(Default::default);
            true
        } else {
            false
        }
    }

    pub(in super::super) fn scroll_details(&self, delta: isize) -> bool {
        if let Some(scroll) = self
            .failure
            .as_ref()
            .and_then(|failure| failure.detail_scroll.as_ref())
        {
            scroll.set(scroll.get().saturating_add_signed(delta));
            true
        } else {
            false
        }
    }

    pub fn move_cursor(&mut self, delta: isize) {
        let last = self.rows().len().saturating_sub(1);
        let next = self.cursor.min(last).saturating_add_signed(delta).min(last);
        if next != self.cursor {
            self.cursor = next;
            self.failure = None;
        }
    }

    pub(in super::super) fn click(&mut self, cursor: usize) {
        if cursor != self.cursor {
            self.cursor = cursor;
            self.failure = None;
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
        self.failure = None;
    }

    pub(in super::super) fn clear_filter(&mut self) {
        self.filter.clear();
        self.failure = None;
        self.cursor =
            usize::from(self.has_catalog_tabs() && self.model.as_ref().is_some_and(|m| m.browsing));
    }

    pub fn pop_filter(&mut self) {
        self.filter.pop();
        if self.filter.is_empty() {
            return self.clear_filter();
        }
        self.failure = None;
        self.cursor = 0;
    }

    pub(in super::super) fn paste_filter(&mut self, text: &str) {
        if !text.trim().is_empty() {
            self.filter.push_str(text.trim());
            self.cursor = 0;
            self.failure = None;
        }
    }

    /// An empty provider can still be targeted by typing its name into Find.
    pub(in super::super) fn refresh_provider(&self) -> Option<String> {
        let model = self.model.as_ref()?;
        let provider = |id: &str| id.split_once('/').map(|(nick, _)| nick.to_owned());
        self.selected_model()
            .and_then(provider)
            .or_else(|| {
                let filter = self.filter.trim().split('/').next()?;
                model
                    .statuses
                    .keys()
                    .find(|nick| nick.eq_ignore_ascii_case(filter))
                    .cloned()
            })
            .or_else(|| self.current.as_deref().and_then(provider))
            .or_else(|| model.statuses.keys().next().cloned())
    }

    /// Replace the combined snapshot after each provider completes. Keep
    /// recent ordering only for candidates that are still in this snapshot.
    pub(in super::super) fn update_catalog(
        &mut self,
        rows: Vec<String>,
        sources: BTreeMap<String, String>,
        statuses: BTreeMap<String, String>,
        refreshing: bool,
        current_missing: bool,
    ) {
        let chosen = self.rows().get(self.cursor).copied();
        let Some(model) = self.model.as_mut() else {
            return;
        };
        let relative = self.cursor.saturating_sub(model.first.get());
        let available: HashSet<&String> = rows.iter().collect();
        let mut all: Vec<_> = model
            .recent
            .iter()
            .filter(|id| self.current.as_ref() == Some(*id) || available.contains(*id))
            .cloned()
            .collect();
        model.recent_count = all.len();
        all.extend(rows);
        let mut seen = HashSet::new();
        all.retain(|id| seen.insert(id.clone()));
        let target = match chosen {
            Some(PickerRow::Choice(i)) => all
                .iter()
                .position(|id| id == &self.all[i])
                .map(PickerRow::Choice),
            other => other,
        };
        if matches!(target,Some(PickerRow::Choice(i)) if i>=model.recent_count)
            && self.filter.is_empty()
        {
            model.browsing = true;
        }
        if matches!(chosen, Some(PickerRow::Choice(_))) && target.is_none() {
            // A request to save or retry an absent model cannot carry over
            // to whichever model now occupies its row.
            model.pending = None;
            self.failure = None;
        }
        self.all = all;
        model.loading = refreshing;
        model.sources = sources;
        model.statuses = statuses;
        model.current_missing = current_missing;
        let visible = self.rows();
        self.cursor = target
            .and_then(|row| visible.iter().position(|&candidate| candidate == row))
            .unwrap_or_else(|| self.cursor.min(visible.len().saturating_sub(1)));
        if let Some(model) = &self.model {
            model.first.set(self.cursor.saturating_sub(relative));
        }
    }
}

/// Type-to-filter command list (`/` or Ctrl+K).
#[derive(Debug, Clone)]
pub struct Palette {
    pub query: String,
    pub cursor: usize,
    commands: Vec<(String, String)>,
}

impl Default for Palette {
    fn default() -> Self {
        Self::new(&[])
    }
}

/// An unfiltered list should start with everyday destinations. Keep the
/// order for typed prefixes intact so completion and the selection agree.
pub(in super::super) fn command_rows(
    token: &str,
    customs: &[crate::agent::custom::CustomCommand],
) -> Vec<(String, String)> {
    let mut rows = console::command_rows_with(token, customs);
    if token == "/" {
        let first = [
            "/help",
            "/model",
            "/settings",
            "/sessions",
            "/context",
            "/compact",
        ];
        rows.sort_by_key(|(command, _)| {
            let verb = command.split_whitespace().next().unwrap_or_default();
            first
                .iter()
                .position(|&name| name == verb)
                .unwrap_or(first.len())
        });
    }
    rows
}

impl Palette {
    pub(in super::super) fn set_skills(&mut self, rows: &[(String, String)]) {
        self.commands.retain(|(cmd, _)| !cmd.starts_with("/skill:"));
        self.commands.extend_from_slice(rows);
    }

    pub fn new(customs: &[crate::agent::custom::CustomCommand]) -> Self {
        Self {
            query: String::new(),
            cursor: 0,
            commands: command_rows("/", customs),
        }
    }

    pub fn rows(&self) -> Vec<(String, String)> {
        if self.query.trim().trim_start_matches('/').is_empty() {
            return self.commands.clone();
        }
        let needle = self.query.trim().trim_start_matches('/');
        let mut scored: Vec<_> = self
            .commands
            .iter()
            .filter_map(|(cmd, help)| {
                let hay = cmd.trim_start_matches('/');
                super::fuzzy_score(needle, hay)
                    .or_else(|| super::fuzzy_score(&needle.to_lowercase(), &help.to_lowercase()))
                    .map(|s| (s, (cmd, help)))
            })
            .collect();
        scored.sort_by_key(|(score, (command, _))| (std::cmp::Reverse(*score), *command));
        scored
            .into_iter()
            .map(|(_, (cmd, help))| (cmd.clone(), help.clone()))
            .collect()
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

impl Palette {
    fn footer(&self, empty: bool) -> &'static str {
        if empty {
            "Ctrl+U clear · Esc close"
        } else if self
            .selected_command()
            .is_some_and(|cmd| cmd.starts_with("/skill:"))
        {
            "Enter preview · Tab insert · Esc close"
        } else if self
            .selected_command()
            .as_deref()
            .is_some_and(super::super::commands::runs_on_selection)
        {
            if self.query.is_empty() {
                "Enter run · Tab insert · Esc close"
            } else {
                "Enter run · Tab insert · Ctrl+U clear · Esc close"
            }
        } else {
            "Enter/Tab insert · Ctrl+U clear · Esc close"
        }
    }

    pub(in super::super) fn shortcut(
        &self,
        hit: Hit,
        position: Position,
        theme: Theme,
    ) -> Option<KeyEvent> {
        ui::shortcut_event(
            hit.footer,
            theme,
            self.footer(self.rows().is_empty()),
            position,
        )
    }
}

impl Search {
    fn footer(&self, screen: &Screen, width: u16) -> &'static str {
        let prompt = self
            .hits
            .get(self.cursor)
            .and_then(|hit| screen.transcript.resolve_hit(hit))
            .and_then(|i| screen.transcript.prompt_at(i))
            .is_some();
        if self.hits.is_empty() {
            if self.query.is_empty() {
                "Ctrl+R sessions · Esc close"
            } else {
                "Ctrl+R search sessions · Ctrl+U clear · Esc close"
            }
        } else if width >= 84 && prompt {
            if self.query.is_empty() {
                "Enter jump · Tab insert · Ctrl+E open · Ctrl+R sessions · Esc close"
            } else {
                "Enter jump · Tab insert · Ctrl+E open · Ctrl+R sessions · Ctrl+U clear · Esc close"
            }
        } else if width >= 68 {
            "Enter jump · Ctrl+E open · Ctrl+R sessions · Ctrl+U clear · Esc close"
        } else if prompt {
            "Enter jump · Tab insert · Ctrl+E open · Esc close"
        } else {
            "Enter jump · Ctrl+E open · Ctrl+U clear · Esc close"
        }
    }

    pub(in super::super) fn shortcut(
        &self,
        hit: Hit,
        position: Position,
        screen: &Screen,
    ) -> Option<KeyEvent> {
        ui::shortcut_event(
            hit.footer,
            screen.theme,
            self.footer(screen, hit.footer.width),
            position,
        )
    }
}

pub(super) fn draw_palette(
    f: &mut Frame,
    screen: Rect,
    ui: &Screen,
    p: &Palette,
    keys: bool,
) -> Option<Hit> {
    let mut rows = p.rows();
    let theme = ui.theme;
    super::command_hints(&mut rows, ui);
    super::compact_commands(&mut rows, usize::from(screen.width));
    draw_dock(
        f,
        screen,
        theme,
        Dock {
            rows: &rows,
            cursor: p.cursor,
            query: &p.query,
            footer: if keys { p.footer(rows.is_empty()) } else { "" },
            transcript: false,
        },
    )
}

pub(super) fn draw_picker(f: &mut Frame, screen: Rect, ui: &Screen, p: &Picker) -> Option<Hit> {
    let theme = ui.theme;
    if let Some((action, id)) = p.pending() {
        return action.draw(f, screen, ui, id);
    }
    let model = p.model.as_ref();
    let rows: Vec<(String, String)> = p
        .rows()
        .iter()
        .enumerate()
        .map(|(index, row)| match *row {
            PickerRow::Choice(i) => {
                let id = &p.all[i];
                let current = Some(id.as_str()) == p.current.as_deref();
                let status = if let Some(model) = model {
                    let state = ui.model_state(id);
                    let mut labels = Vec::new();
                    let source = model.sources.get(id).map(String::as_str);
                    if let Some(source) = source {
                        labels.push(source);
                    }
                    if current && source != Some("Current") {
                        labels.push("current");
                    }
                    if !current && model.default_id.as_ref() == Some(id) {
                        labels.push("default");
                    }
                    if model.fallback.as_ref() == Some(id) {
                        labels.push("backup");
                    }
                    // An untested replacement matters before retrying a failed
                    // task. In normal browsing it would just repeat the default.
                    if state != ModelState::Unchecked
                        || (model.recovery.is_some() && index == p.cursor && !current)
                    {
                        labels.push(state.label());
                    }
                    labels.join(theme.separator())
                } else if current {
                    "current".into()
                } else {
                    String::new()
                };
                (
                    super::super::theme::sanitize_terminal(id).replace('\n', " "),
                    status,
                )
            }
            PickerRow::BrowseAll => ("Browse all models".into(), String::new()),
            PickerRow::BackToRecent => ("Back to recent models".into(), String::new()),
        })
        .collect();
    let (title, placeholder, badge) = if let Some(model) = model {
        let (title, count) = if !p.has_catalog_tabs() {
            ("Models", rows.len())
        } else if model.browsing {
            ("All models", p.all.len())
        } else {
            ("Recent models", model.recent_count)
        };
        (
            title,
            "Provider or model",
            if let Some(id) = model.recovery {
                format!("Failed task #{id}")
            } else if model.loading {
                format!(
                    "{count} models{}Refreshing{}",
                    theme.separator(),
                    theme.glyphs.ellipsis
                )
            } else if count > 1 {
                format!("{count} models")
            } else {
                String::new()
            },
        )
    } else {
        (
            p.title.as_str(),
            "Type to filter",
            format!(
                "{} choice{}",
                rows.len(),
                if rows.len() == 1 { "" } else { "s" }
            ),
        )
    };
    let failure = p.failure.as_ref();
    let catalog = model
        .filter(|model| !model.statuses.is_empty() || model.current_missing)
        .map(|model| {
            let provider = p.refresh_provider();
            let mut statuses = Vec::new();
            for (nick, status) in &model.statuses {
                let text = super::super::theme::sanitize_terminal(&format!(
                    "{nick}{}{status}",
                    theme.separator()
                ))
                .replace('\n', " ");
                if Some(nick) == provider.as_ref() {
                    statuses.insert(0, text);
                } else {
                    statuses.push(text);
                }
            }
            CatalogDetails {
                warning: p
                    .current
                    .as_ref()
                    .filter(|_| model.current_missing)
                    .map(|id| {
                        let id = super::super::theme::sanitize_terminal(id).replace('\n', " ");
                        format!("Current model not listed{}{}", theme.separator(), id)
                    }),
                statuses,
            }
        });
    let description = if p.selected_model().is_some() {
        if p.recovery().is_some() {
            Some("Enter switches for this chat only.")
        } else {
            Some("This session only")
        }
    } else {
        None
    };
    draw_list(
        f,
        screen,
        theme,
        ListModal {
            title,
            rows: &rows,
            cursor: p.cursor,
            filter_label: Some("Find"),
            filter_query: &p.filter,
            filter_placeholder: placeholder,
            badge,
            footer: p.legend(screen.width, ui.menu_keys),
            description,
            catalog,
            first: model.map(|m| &m.first),
            unfiltered_rows: p.all.len().max(1),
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

pub(super) fn draw_search(f: &mut Frame, screen: Rect, ui: &Screen, s: &Search) -> Option<Hit> {
    let rows: Vec<_> = s
        .hits
        .iter()
        .map(|hit| (ui.transcript.hit_label(hit).to_owned(), hit.preview.clone()))
        .collect();
    draw_dock(
        f,
        screen,
        ui.theme,
        Dock {
            rows: &rows,
            cursor: s.cursor,
            query: &s.query,
            footer: if ui.menu_keys {
                s.footer(ui, screen.width)
            } else {
                ""
            },
            transcript: true,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::{Picker, PickerRow};

    fn replace(picker: &mut Picker, ids: &[&str]) {
        picker.update_catalog(
            ids.iter().map(|id| id.to_string()).collect(),
            Default::default(),
            Default::default(),
            false,
            false,
        );
    }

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
    fn model_picker_never_links_to_an_empty_or_duplicate_page() {
        for recent in [
            vec![],
            vec!["p/a".into()],
            vec!["p/a".into(), "p/b".into(), "p/b".into()],
        ] {
            let mut picker =
                Picker::models(1, vec!["p/a".into(), "p/b".into()], Some("p/a"), &recent);
            picker.configure_models(None, None, None);
            assert_eq!(
                picker.rows(),
                vec![PickerRow::Choice(0), PickerRow::Choice(1)]
            );
            picker.move_cursor(1);
            picker.toggle_catalog();
            assert_eq!(picker.selected_model(), Some("p/b"));
            let footer = picker.footer(56);
            assert!(
                !footer.contains("Tab") && footer.lines().count() <= 2,
                "{footer}"
            );
            for key in ["F5 refresh", "Shift+F5 all", "F9", "F6", "F7"] {
                assert!(footer.contains(key));
            }
        }
        let mut empty = Picker::models(1, vec![], None, &[]);
        empty.toggle_catalog();
        assert!(empty.rows().is_empty());
        assert!(
            empty.footer(76).contains("Esc close") && empty.footer(76).contains("Shift+F5 all")
        );
        replace(&mut empty, &["p/a"]);
        assert_eq!(empty.selected_model(), Some("p/a"));
    }

    #[test]
    fn model_picker_discovery_can_add_a_page_without_changing_the_selection() {
        let mut picker = Picker::models(1, vec![], Some("p/a"), &["p/b".into()]);
        picker.configure_models(None, Some(7), None);
        picker.move_cursor(1);
        assert_eq!(picker.selected_model(), Some("p/b"));
        replace(&mut picker, &["p/a", "p/b", "p/c"]);
        assert_eq!(picker.selected_model(), Some("p/b"));
        assert_eq!(picker.rows()[0], PickerRow::BackToRecent);
        picker.toggle_catalog();
        assert_eq!(picker.selected_model(), Some("p/b"));
        assert!(picker.footer(96).contains("Tab all"));
        picker.click(2);
        assert!(picker.footer(96).contains("Tab recent"));
        picker.click(0);
        assert_eq!(picker.selected_model(), Some("p/a"));
        picker.push_filter('z');
        assert!(picker.rows().is_empty());
        assert!(!picker.footer(96).contains("Tab"));
        picker.clear_filter();
        assert_eq!(picker.selected_model(), Some("p/a"));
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

        assert_eq!(p.model_id(), Some(2));
        assert!(p.model.as_ref().unwrap().loading);
        assert_eq!(p.rows().len(), 1);
        replace(&mut p, &["model/better-match", "long-gateway/model"]);
        assert_eq!(p.rows().len(), 2);
        assert_eq!(p.activate().as_deref(), Some("long-gateway/model"));
        p.move_cursor(-1);
        assert_eq!(p.activate().as_deref(), Some("model/better-match"));
    }

    #[test]
    fn model_picker_replaces_dynamic_recents_and_cancels_stale_confirmation() {
        let mut picker = Picker::models(1, vec![], Some("p/active"), &["p/old".into()]);
        replace(&mut picker, &["p/old", "p/new", "q/old"]);
        picker.move_cursor(1);
        assert_eq!(picker.selected_model(), Some("p/old"));
        picker.request(6);
        assert!(picker.confirming());
        replace(&mut picker, &["p/new", "q/old", "p/new"]);
        assert!(!picker.confirming());
        assert_eq!(picker.all, ["p/active", "p/new", "q/old"]);
        picker.paste_filter("q/old");
        assert_eq!(picker.refresh_provider().as_deref(), Some("q"));
        picker.clear_filter();
        picker.paste_filter("empty/");
        picker.update_catalog(
            vec![],
            Default::default(),
            [("empty".into(), "Live · empty · now".into())].into(),
            false,
            true,
        );
        assert!(picker.rows().is_empty());
        assert_eq!(picker.refresh_provider().as_deref(), Some("empty"));
    }

    #[test]
    fn model_picker_preserves_search_viewport_and_refresh_keys_at_each_width() {
        use crate::agent::tui::{
            overlay::Overlay,
            tests::{frame_rows, test_screen},
        };
        use ratatui::{
            backend::TestBackend,
            crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
            layout::Position,
            Terminal,
        };
        use unicode_width::UnicodeWidthStr;
        for (w, h) in [(40, 16), (60, 20), (80, 24), (120, 28), (160, 29)] {
            let mut screen = test_screen();
            let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
            let mut picker = Picker::models(1, vec![], Some("p/missing"), &[]);
            let ids: Vec<_> = (0..100).map(|i| format!("p/code/{i:02}")).collect();
            let sources: std::collections::BTreeMap<_, _> =
                ids.iter().map(|id| (id.clone(), "Cached".into())).collect();
            let statuses: std::collections::BTreeMap<_, _> = [
                ("p".into(), "Stale · 12m ago · timeout · retry".into()),
                ("q".into(), "Live · empty · now".into()),
            ]
            .into();
            picker.update_catalog(ids.clone(), sources.clone(), statuses.clone(), true, true);
            picker.paste_filter("code");
            picker.move_cursor(30);
            screen.overlay = Some(Overlay::Picker(picker));
            term.draw(|f| screen.draw(f)).unwrap();
            let frame = frame_rows(&term).join("\n");
            assert!(
                frame.contains("Current model not listed")
                    && frame.contains("Cached")
                    && frame.contains("timeout")
                    && frame.contains("retry"),
                "{w}x{h}\n{frame}"
            );
            let before = screen.overlay_hit.get().unwrap();
            let Some(Overlay::Picker(picker)) = &mut screen.overlay else {
                panic!()
            };
            let mut next = vec!["code/new".to_string()];
            next.extend(ids);
            picker.update_catalog(next, sources, statuses, false, true);
            assert_eq!(picker.selected_model(), Some("p/code/30"));
            assert_eq!(picker.filter, "code");
            term.draw(|f| screen.draw(f)).unwrap();
            assert_eq!(screen.overlay_hit.get().unwrap().start, before.start + 1);
            assert!(screen.menu_key(KeyCode::F(1).into()));
            term.draw(|f| screen.draw(f)).unwrap();
            for (label, mods) in [
                ("F5 refresh", KeyModifiers::NONE),
                ("Shift+F5 all", KeyModifiers::SHIFT),
            ] {
                let key = KeyEvent::new(KeyCode::F(5), mods);
                let frame = frame_rows(&term);
                let (y, x) = frame
                    .iter()
                    .enumerate()
                    .find_map(|(y, row)| row.split_once(label).map(|(left, _)| (y, left.width())))
                    .unwrap_or_else(|| panic!("missing {label} in {}", frame.join("\n")));
                let Some(Overlay::Picker(picker)) = &screen.overlay else {
                    panic!()
                };
                assert_eq!(
                    picker.shortcut(
                        screen.overlay_hit.get().unwrap(),
                        Position::new(x as u16, y as u16),
                        &screen
                    ),
                    Some(key)
                );
                assert!(screen.overlay.as_ref().unwrap().accepts_key(
                    screen.overlay_hit.get(),
                    key,
                    screen.theme
                ));
            }
        }
    }
}
