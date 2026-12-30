use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::ops::Range;

#[cfg(test)]
use ratatui::crossterm::event::KeyModifiers;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::overlay::{wrap_identifier, Hit};
use super::theme::{Theme, ThemeName};
use super::ui;
use super::{Overlay, Screen, SessionState};
use crate::config::{model_settings, Reading, SummaryDisplay, ToolDisplay};
use crate::tools::PermissionMode;

mod context;
mod reading;

impl Screen {
    fn save_display(
        &mut self,
        sess: &SessionState,
        choice: model_settings::Choice<'_>,
        label: &str,
    ) -> Option<&'static str> {
        if let Some(path) = &sess.config_file {
            let active = model_settings::active_path(path);
            if let Err(error) = model_settings::save(&active, choice) {
                if let Some(Overlay::Settings(panel)) = &mut self.overlay {
                    panel.set_feedback(format!("Not saved. {label} unchanged."));
                }
                self.push_notice(
                    super::Level::Warn,
                    format!(
                        "Could not save {}. Mode unchanged. {error}",
                        label.to_ascii_lowercase()
                    ),
                );
                return None;
            }
            Some("saved")
        } else {
            Some("for this session")
        }
    }

    pub(super) fn save_summary_display(&mut self, sess: &mut SessionState, mode: SummaryDisplay) {
        let Some(status) = self.save_display(
            sess,
            model_settings::Choice::SummaryDisplay(mode),
            "Summaries",
        ) else {
            return;
        };
        sess.cfg.ui.summaries = mode;
        self.set_summary_display(mode);
        let feedback = format!(
            "Summaries {status}{}{}",
            self.theme.separator(),
            mode.label()
        );
        if let Some(Overlay::Settings(panel)) = &mut self.overlay {
            panel.saved_summaries = mode;
            panel.set_feedback(feedback);
        } else {
            self.flash(feedback);
        }
    }

    pub(super) fn save_tool_display(&mut self, sess: &mut SessionState, mode: ToolDisplay) {
        let Some(status) = self.save_display(
            sess,
            model_settings::Choice::ToolDisplay(mode),
            "Tool previews",
        ) else {
            return;
        };
        sess.cfg.ui.tools = mode;
        self.transcript.set_tool_display(mode);
        if let Some(Overlay::Settings(panel)) = &mut self.overlay {
            panel.saved_tools = mode;
            panel.set_feedback(format!("Tool previews {status} · {}", mode.label()));
        } else {
            self.flash(format!(
                "Tools {status}{}{}",
                self.theme.separator(),
                mode.label()
            ));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Setting {
    Approvals,
    Theme,
    Sidebar,
    Bell,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum SettingsAction {
    Reading(Reading),
    EditContext,
    SaveContext,
    ApplyEffort(String),
    None,
    Close,
    Command(String),
    Set(Setting, String),
    SetToolDisplay(ToolDisplay),
    SetSummaryDisplay(SummaryDisplay),
    ApplyPermission(PermissionMode),
    ApplyTheme(ThemeName),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    Reading,
    Context,
    ToolOutput,
    Summaries,
    Provider,
    Model,
    Effort,
    Edit(Setting),
}

const ROWS: [Row; 11] = [
    Row::Provider,
    Row::Model,
    Row::Effort,
    Row::Edit(Setting::Approvals),
    Row::Context,
    Row::Edit(Setting::Theme),
    Row::ToolOutput,
    Row::Summaries,
    Row::Reading,
    Row::Edit(Setting::Sidebar),
    Row::Edit(Setting::Bell),
];

impl Row {
    fn label(self) -> &'static str {
        match self {
            Self::Provider => "Provider",
            Self::Model => "Model",
            Self::Effort => "Reasoning",
            Self::Context => "Context",
            Self::Edit(Setting::Approvals) => "Permissions",
            Self::Edit(Setting::Theme) => "Theme",
            Self::ToolOutput => "Tool previews",
            Self::Summaries => "Summaries",
            Self::Reading => "Reading",
            Self::Edit(Setting::Sidebar) => "Sidebar",
            Self::Edit(Setting::Bell) => "Task bell",
        }
    }

    fn shortcut(self) -> &'static str {
        match self {
            Self::Provider => "/provider",
            Self::Model => "Ctrl+T",
            Self::Effort => "Shift+Tab",
            Self::Context => "/context",
            Self::Edit(Setting::Approvals) => "Ctrl+P",
            Self::Edit(Setting::Theme) => "/theme",
            Self::ToolOutput => "Ctrl+O",
            Self::Summaries => "Alt+S",
            Self::Reading => "/reading",
            Self::Edit(Setting::Sidebar) => "Ctrl+B",
            Self::Edit(Setting::Bell) => "",
        }
    }

    fn value(self, screen: &Screen) -> &str {
        let toggle = |on| if on { "on" } else { "off" };
        match self {
            Self::Provider => screen.model_provider.as_deref().unwrap_or("Unknown"),
            Self::Model => &screen.provider_model,
            Self::Effort => screen.effort_label(),
            Self::Context => {
                if screen.compaction_policy.policy.enabled {
                    "Auto-compact"
                } else {
                    "Manual only"
                }
            }
            Self::Edit(Setting::Approvals) => screen.mode.as_str(),
            Self::Edit(Setting::Theme) => screen.theme.name.as_str(),
            Self::ToolOutput => screen.transcript.tool_display().label(),
            Self::Summaries => screen.transcript.summary_display().label(),
            Self::Reading => screen.reading_prefs.density.label(),
            Self::Edit(Setting::Sidebar) => toggle(screen.sidebar),
            Self::Edit(Setting::Bell) => toggle(screen.bell),
        }
    }

    fn display_value(self, value: &str) -> &str {
        match (self, value) {
            (Self::Effort, "default") => "Provider default",
            (Self::Edit(Setting::Approvals), "plan") => "Plan",
            (Self::Edit(Setting::Approvals), "edit") => "Edit",
            (Self::Edit(Setting::Approvals), "review") => "Review",
            (Self::Edit(Setting::Approvals), "read-only") => "Read-only",
            (Self::Edit(Setting::Approvals), "yolo") => "Auto-approve",
            (Self::Edit(Setting::Theme), "dark") => "Dark",
            (Self::Edit(Setting::Theme), "light") => "Light",
            (Self::Edit(Setting::Theme), "nord") => "Nord",
            (Self::Edit(Setting::Theme), "solarized") => "Solarized",
            (Self::Edit(Setting::Theme), "mono") => "Mono",
            (Self::Edit(Setting::Sidebar | Setting::Bell), "on") => "On",
            (Self::Edit(Setting::Sidebar | Setting::Bell), "off") => "Off",
            _ => value,
        }
    }

    fn is_toggle(self) -> bool {
        matches!(self, Self::Edit(Setting::Sidebar | Setting::Bell))
    }

    fn hint(self, choice: Option<&str>) -> &'static str {
        match self {
            Self::Provider => "Uses the new provider's default model",
            Self::Model => "Choose a model for this chat",
            Self::Effort => "Choose a provider level or use its default",
            Self::Context => "Enter or c opens context management",
            Self::Edit(Setting::Approvals) => match choice.and_then(PermissionMode::parse) {
                Some(PermissionMode::Plan) => {
                    "No edits or commands. /plan off restores permissions."
                }
                Some(PermissionMode::ReadOnly) => "Read files. No edits or commands.",
                Some(PermissionMode::Review) => "Review edits. Ask before untrusted commands.",
                Some(PermissionMode::Edit) => {
                    "Apply edits. Confirm deletion, overwrite moves and untrusted commands."
                }
                Some(PermissionMode::Yolo) => "No prompts for edits or commands.",
                None => "Choose what needs approval",
            },
            Self::Edit(Setting::Theme) => "Preview with ↑/↓. Enter applies. Esc cancels.",
            Self::ToolOutput => match choice {
                Some("Smart") => "Show live output, collapse successes and keep errors.",
                Some("Detailed") => "Show arguments, output, changes and elapsed time.",
                Some("Compact") => "One line per call with a short result or error.",
                Some("Hidden") => "Keep approvals, risks and failures. Hide routine calls.",
                _ => "Enter or t to choose. Ctrl+O in chat is temporary.",
            },
            Self::Reading => "Enter or r to preview layout, time, stats and status fields",
            Self::Summaries => match choice {
                Some("Auto") => "Preview summaries, then fold them when the answer starts.",
                Some("Expanded") => "Keep summaries open in order with tool calls.",
                Some("Hidden") => "Hide summaries. Keep activity, tool calls and answers.",
                _ => "s to choose. Alt+S is temporary.",
            },
            Self::Edit(Setting::Sidebar) => "Needs 116 columns and 15 rows",
            Self::Edit(Setting::Bell) => "Ring when a task finishes",
        }
    }

    fn scope(self, config_backed: bool) -> &'static str {
        if config_backed
            && !matches!(
                self,
                Self::Provider | Self::Model | Self::Edit(Setting::Approvals)
            )
        {
            "Saves to config"
        } else {
            "Session only"
        }
    }

    fn choices(self, levels: &[String]) -> impl Iterator<Item = &str> {
        (0..).map_while(move |i| match self {
            Self::Provider | Self::Model | Self::Context | Self::Reading => None,
            Self::Effort => levels.get(i).map(String::as_str),
            Self::ToolOutput => ToolDisplay::ALL.get(i).map(|mode| mode.label()),
            Self::Summaries => SummaryDisplay::ALL.get(i).map(|mode| mode.label()),
            Self::Edit(Setting::Approvals) => {
                PermissionMode::ALL.get(i).map(PermissionMode::as_str)
            }
            Self::Edit(Setting::Theme) => ThemeName::ALL.get(i).map(|name| name.as_str()),
            Self::Edit(_) => ["on", "off"].get(i).copied(),
        })
    }
}

#[derive(Debug, Clone)]
struct ChoiceMenu {
    cursor: usize,
    len: usize,
}

#[derive(Debug, Clone)]
pub(super) struct SettingsPanel {
    config_backed: bool,
    saved_tools: ToolDisplay,
    saved_summaries: SummaryDisplay,
    direct: bool,
    levels: Vec<String>,
    cursor: usize,
    menu: Option<ChoiceMenu>,
    context: Option<Box<context::Editor>>,
    reading: Option<Box<reading::Editor>>,
    reading_base: Reading,
    feedback: Option<String>,
    current: Cell<[Option<usize>; ROWS.len()]>,
    // Root rows can span multiple screen lines, and headings are not clickable.
    root_hits: RefCell<Vec<Option<usize>>>,
    page: Cell<usize>,
}

impl Default for SettingsPanel {
    fn default() -> Self {
        Self::new(false, vec!["default".into()])
    }
}

impl SettingsPanel {
    pub(super) fn with_reading(mut self, prefs: Reading) -> Self {
        self.reading_base = prefs;
        self
    }

    pub(super) fn reading(prefs: Reading, config_backed: bool) -> Self {
        let mut panel = Self::new(config_backed, Vec::new()).with_reading(prefs);
        panel.direct = true;
        panel.cursor = ROWS
            .iter()
            .position(|r| *r == Row::Reading)
            .expect("reading row");
        panel.activate();
        panel
    }

    pub(super) fn with_summary_display(mut self, mode: SummaryDisplay) -> Self {
        self.saved_summaries = mode;
        self
    }

    pub(super) fn with_tool_display(mut self, mode: ToolDisplay) -> Self {
        self.saved_tools = mode;
        self
    }

    pub(super) fn choosing_effort(&self) -> bool {
        self.menu.is_some() && ROWS[self.cursor] == Row::Effort
    }

    pub(super) fn update_levels(&mut self, names: Vec<String>, selected: &str) {
        if self.levels == names {
            return;
        }
        if ROWS[self.cursor] == Row::Effort {
            let index = |i| {
                self.levels
                    .get(i)
                    .and_then(|old| names.iter().position(|v| v == old))
            };
            let mut current = self.current.get();
            current[self.cursor] = names.iter().position(|v| v == selected);
            self.current.set(current);
            if let Some(menu) = &mut self.menu {
                menu.cursor = if self.levels.len() == 1 {
                    current[self.cursor].unwrap_or_default()
                } else {
                    index(menu.cursor)
                        .or(current[self.cursor])
                        .unwrap_or_default()
                };
                menu.len = names.len();
            }
        }
        self.levels = names;
    }

    pub(super) fn new(config_backed: bool, levels: Vec<String>) -> Self {
        Self {
            config_backed,
            saved_tools: ToolDisplay::default(),
            saved_summaries: SummaryDisplay::default(),
            direct: false,
            levels,
            cursor: 0,
            menu: None,
            context: None,
            reading: None,
            reading_base: Reading::default(),
            feedback: None,
            current: Cell::new([None; ROWS.len()]),
            root_hits: RefCell::new(Vec::new()),
            page: Cell::new(1),
        }
    }

    pub(super) fn effort(levels: Vec<String>, current: &str, config_backed: bool) -> Self {
        let mut panel = Self::new(config_backed, levels);
        panel.direct = true;
        panel.cursor = ROWS
            .iter()
            .position(|r| *r == Row::Effort)
            .expect("effort row");
        let mut values = panel.current.get();
        values[panel.cursor] = panel.levels.iter().position(|v| v == current);
        panel.current.set(values);
        panel.activate();
        panel
    }

    pub(super) fn permissions(mode: PermissionMode) -> Self {
        let mut panel = Self {
            direct: true,
            cursor: ROWS
                .iter()
                .position(|&row| row == Row::Edit(Setting::Approvals))
                .expect("permissions row"),
            ..Self::new(false, Vec::new())
        };
        let mut values = panel.current.get();
        values[panel.cursor] = PermissionMode::ALL.iter().position(|&m| m == mode);
        panel.current.set(values);
        panel.activate();
        panel
    }

    pub(super) fn themes(current: ThemeName, config_backed: bool) -> Self {
        let mut panel = Self::new(config_backed, Vec::new());
        panel.direct = true;
        panel.cursor = ROWS
            .iter()
            .position(|r| *r == Row::Edit(Setting::Theme))
            .expect("theme row");
        let mut values = panel.current.get();
        values[panel.cursor] = ThemeName::ALL.iter().position(|&name| name == current);
        panel.current.set(values);
        panel.activate();
        panel
    }

    fn preview_theme(&self) -> Option<Theme> {
        if ROWS[self.cursor] != Row::Edit(Setting::Theme) {
            return None;
        }
        Some(super::theme_named(
            ThemeName::ALL[self.menu.as_ref()?.cursor],
        ))
    }

    pub(super) fn set_feedback(&mut self, feedback: String) {
        if let Some(editor) = &mut self.reading {
            editor.error = Some(feedback);
            return;
        }
        if let Some(editor) = &mut self.context {
            editor.error = Some(feedback);
            return;
        }
        self.feedback = Some(feedback);
    }

    fn shortcuts(&self, width: u16) -> &'static str {
        let wide = width >= 42;
        if self.direct && wide {
            "↑/↓ move · Enter apply · Esc cancel"
        } else if self.direct {
            "Enter apply · Esc cancel"
        } else if self.menu.is_some() {
            if wide {
                "↑/↓ move · Enter apply · Esc back"
            } else {
                "Enter apply · Esc back"
            }
        } else if ROWS[self.cursor].is_toggle() {
            if wide {
                "↑/↓ move · Space toggle · Esc close"
            } else {
                "Space toggle · Esc close"
            }
        } else if wide {
            "↑/↓ move · Enter open · Esc close"
        } else {
            "Enter open · Esc close"
        }
    }

    pub(super) fn shortcut(&self, hit: Hit, position: Position, theme: Theme) -> Option<KeyEvent> {
        let width = hit.footer.width;
        let keys = if self.reading.is_some() {
            reading::shortcuts(width)
        } else if let Some(editor) = &self.context {
            let expanded =
                usize::from(hit.footer.height) > editor.shortcuts(width, false).lines().count();
            editor.shortcuts(width, expanded)
        } else {
            self.shortcuts(width)
        };
        ui::shortcut_event(hit.footer, theme, keys, position)
    }

    pub(super) fn move_cursor(&mut self, delta: isize) {
        if let Some(editor) = &mut self.reading {
            editor.move_cursor(delta);
        } else if let Some(editor) = &mut self.context {
            editor.move_cursor(delta);
        } else if let Some(menu) = &mut self.menu {
            menu.cursor = menu.cursor.saturating_add_signed(delta).min(menu.len - 1);
        } else {
            self.focus(self.cursor.saturating_add_signed(delta).min(ROWS.len() - 1));
        }
    }

    pub(super) fn select(&mut self, line: usize) {
        if let Some(editor) = &mut self.reading {
            editor.select(line);
        } else if let Some(editor) = &mut self.context {
            editor.select(line);
        } else if let Some(menu) = &mut self.menu {
            if line < menu.len {
                menu.cursor = line;
            }
        } else {
            let row = self.root_hits.borrow().get(line).copied().flatten();
            if let Some(index) = row {
                self.focus(index);
            }
        }
    }

    fn focus(&mut self, index: usize) {
        if self.cursor != index {
            self.cursor = index;
            self.feedback = None;
        }
    }

    pub(super) fn key(&mut self, key: KeyEvent) -> SettingsAction {
        if !key.modifiers.is_empty() {
            return SettingsAction::None;
        }
        if let Some(editor) = &mut self.reading {
            let action = editor.key(key);
            if !self.direct && action == SettingsAction::Close {
                self.reading = None;
                return SettingsAction::None;
            }
            return action;
        }
        if let Some(editor) = &mut self.context {
            let action = editor.key(key);
            if action == SettingsAction::Close {
                self.context = None;
                return SettingsAction::None;
            }
            return action;
        }
        match key.code {
            KeyCode::Char(shortcut @ ('t' | 's' | 'r'))
                if !self.direct && self.menu.is_none() && key.kind == KeyEventKind::Press =>
            {
                let row = match shortcut {
                    'r' => Row::Reading,
                    's' => Row::Summaries,
                    _ => Row::ToolOutput,
                };
                self.focus(ROWS.iter().position(|r| *r == row).unwrap());
                return self.activate();
            }
            KeyCode::Char('c')
                if !self.direct && self.menu.is_none() && key.kind == KeyEventKind::Press =>
            {
                self.focus(ROWS.iter().position(|r| *r == Row::Context).unwrap());
                return SettingsAction::EditContext;
            }
            KeyCode::Esc => {
                if self.direct || self.menu.take().is_none() {
                    return SettingsAction::Close;
                }
            }
            KeyCode::Enter if key.kind == KeyEventKind::Press => return self.activate(),
            KeyCode::Char(' ')
                if key.kind == KeyEventKind::Press
                    && self.menu.is_none()
                    && ROWS[self.cursor].is_toggle() =>
            {
                return self.activate();
            }
            KeyCode::Up => self.move_cursor(-1),
            KeyCode::Down => self.move_cursor(1),
            KeyCode::PageUp => self.move_cursor(-(self.page.get() as isize)),
            KeyCode::PageDown => self.move_cursor(self.page.get() as isize),
            KeyCode::Home => self.move_cursor(isize::MIN),
            KeyCode::End => self.move_cursor(isize::MAX),
            _ => {}
        }
        SettingsAction::None
    }

    fn activate(&mut self) -> SettingsAction {
        let row = ROWS[self.cursor];
        let current = self.current.get()[self.cursor];
        if let Some(menu) = self.menu.take() {
            // Selecting a temporary Ctrl+O or Alt+S value makes it persistent.
            if row == Row::ToolOutput {
                return SettingsAction::SetToolDisplay(ToolDisplay::ALL[menu.cursor]);
            }
            if row == Row::Summaries {
                return SettingsAction::SetSummaryDisplay(SummaryDisplay::ALL[menu.cursor]);
            }
            if Some(menu.cursor) == current {
                return if self.direct {
                    SettingsAction::Close
                } else {
                    SettingsAction::None
                };
            }
            let value = row
                .choices(&self.levels)
                .nth(menu.cursor)
                .expect("valid choice");
            return match row {
                Row::Effort if self.direct => SettingsAction::ApplyEffort(value.to_owned()),
                Row::Effort => SettingsAction::Command(format!("/effort {value}")),
                Row::Edit(Setting::Approvals) if self.direct => {
                    SettingsAction::ApplyPermission(PermissionMode::ALL[menu.cursor])
                }
                Row::Edit(Setting::Theme) if self.direct => {
                    SettingsAction::ApplyTheme(ThemeName::ALL[menu.cursor])
                }
                Row::Edit(setting) => SettingsAction::Set(setting, value.to_string()),
                Row::Provider
                | Row::Model
                | Row::Context
                | Row::ToolOutput
                | Row::Summaries
                | Row::Reading => {
                    unreachable!("no string-valued menu for this row")
                }
            };
        }
        match row {
            Row::Provider => SettingsAction::Command("/provider".into()),
            Row::Model => SettingsAction::Command("/model".into()),
            Row::Context => SettingsAction::EditContext,
            Row::Reading => {
                self.feedback = None;
                self.reading = Some(Box::new(reading::Editor::new(self.reading_base)));
                SettingsAction::None
            }
            Row::Edit(setting) if row.is_toggle() => {
                self.feedback = None;
                let value = match current.and_then(|i| row.choices(&self.levels).nth(i)) {
                    Some("on") => "off",
                    Some("off") => "on",
                    _ => return SettingsAction::None,
                };
                SettingsAction::Set(setting, value.into())
            }
            Row::Effort | Row::ToolOutput | Row::Summaries | Row::Edit(_) => {
                let len = row.choices(&self.levels).count();
                if len > 0 {
                    self.feedback = None;
                    self.menu = Some(ChoiceMenu {
                        cursor: current.unwrap_or_default(),
                        len,
                    });
                }
                SettingsAction::None
            }
        }
    }
}

const LABEL_X: u16 = 3;
const VALUE_X: u16 = 18;
const SHORTCUT_WIDTH: u16 = 9;
const MIN_WIDTH_WITH_SHORTCUTS: u16 = 46;

fn value_x(width: u16) -> u16 {
    width.saturating_sub(9).clamp(9, VALUE_X)
}

fn value_width(width: u16, shortcuts: bool) -> u16 {
    let reserved = if shortcuts { SHORTCUT_WIDTH + 2 } else { 0 };
    width.saturating_sub(value_x(width) + reserved + 1)
}

#[derive(Debug)]
enum RootLine<'a> {
    Spacer,
    Heading(&'static str),
    Value {
        index: usize,
        text: Cow<'a, str>,
        continued: bool,
    },
}

impl RootLine<'_> {
    fn owner(&self) -> Option<usize> {
        match self {
            Self::Spacer | Self::Heading(_) => None,
            Self::Value { index, .. } => Some(*index),
        }
    }
}

fn root_lines<'a>(
    screen: &'a Screen,
    panel: &SettingsPanel,
    width: u16,
    max_model_lines: usize,
) -> Vec<RootLine<'a>> {
    let mut rows = Vec::with_capacity(ROWS.len() + 2 + max_model_lines.saturating_sub(1));
    let mut current = panel.current.get();
    for (index, row) in ROWS.into_iter().enumerate() {
        match row {
            Row::Provider => rows.push(RootLine::Heading("Agent")),
            Row::Edit(Setting::Theme) => rows.push(RootLine::Heading("Interface")),
            _ => {}
        }
        let value = row.value(screen);
        current[index] = row
            .choices(&panel.levels)
            .position(|choice| choice == value);
        let text = row.display_value(value);
        let width = usize::from(width);
        if width >= 4 && text.width() > width {
            let limit = if row == Row::Model {
                max_model_lines
            } else {
                1
            };
            rows.extend(
                wrap_identifier(text, width, limit)
                    .into_iter()
                    .enumerate()
                    .map(|(line, text)| RootLine::Value {
                        index,
                        text: Cow::Owned(text),
                        continued: line != 0,
                    }),
            );
        } else {
            rows.push(RootLine::Value {
                index,
                text: Cow::Borrowed(text),
                continued: false,
            });
        }
    }
    panel.current.set(current);
    rows
}

fn cell(f: &mut Frame, row: Rect, offset: u16, width: u16, text: &str, style: Style) {
    let width = width.min(row.width.saturating_sub(offset));
    if width > 0 {
        f.buffer_mut()
            .set_span(row.x + offset, row.y, &Span::styled(text, style), width);
    }
}

fn draw_focus(
    f: &mut Frame,
    row: Rect,
    theme: Theme,
    selected: bool,
    marker: bool,
) -> (Style, Style) {
    if selected {
        f.buffer_mut().set_style(row, theme.selection());
        if marker {
            cell(
                f,
                row,
                1,
                1,
                theme.glyphs.prompt,
                Style::default().add_modifier(Modifier::BOLD),
            );
        }
        (theme.key_style(), theme.body())
    } else {
        (theme.body(), Style::default().fg(theme.dim))
    }
}

fn draw_root_line(
    f: &mut Frame,
    area: Rect,
    theme: Theme,
    row: &RootLine<'_>,
    focus: usize,
    shortcuts: bool,
    keymap: &super::keymap::Keymap,
) {
    match row {
        RootLine::Spacer => {}
        RootLine::Heading(title) => {
            cell(f, area, 1, area.width, title, theme.heading_style());
            if *title == "Agent" && shortcuts {
                cell(
                    f,
                    area,
                    value_x(area.width),
                    7,
                    "Current",
                    Style::default().fg(theme.dim),
                );
                let x = area.width - SHORTCUT_WIDTH - 1;
                cell(
                    f,
                    area,
                    x,
                    SHORTCUT_WIDTH,
                    "In chat",
                    Style::default().fg(theme.dim),
                );
            }
        }
        RootLine::Value {
            index,
            text,
            continued,
        } => {
            let row = ROWS[*index];
            let selected = *index == focus;
            let value_x = value_x(area.width);
            let (text_style, hint_style) = draw_focus(f, area, theme, selected, !*continued);
            if !continued {
                cell(
                    f,
                    area,
                    LABEL_X,
                    value_x - LABEL_X - 1,
                    row.label(),
                    if selected {
                        text_style.add_modifier(Modifier::BOLD)
                    } else {
                        hint_style
                    },
                );
                if shortcuts {
                    let x = area.width - SHORTCUT_WIDTH - 1;
                    cell(
                        f,
                        area,
                        x,
                        SHORTCUT_WIDTH,
                        &keymap.remap("chat", row.shortcut()),
                        hint_style,
                    );
                }
            }
            cell(
                f,
                area,
                value_x,
                value_width(area.width, shortcuts),
                text,
                text_style,
            );
        }
    }
}

fn single_row(area: Rect, offset: usize) -> Rect {
    Rect::new(area.x, area.y + offset as u16, area.width, 1)
}

fn window(total: usize, capacity: usize, focus: Range<usize>) -> Range<usize> {
    let start = focus
        .end
        .min(focus.start + capacity)
        .saturating_sub(capacity);
    start..(start + capacity).min(total)
}

pub(super) fn draw(
    f: &mut Frame,
    area: Rect,
    screen: &Screen,
    panel: &SettingsPanel,
) -> Option<Hit> {
    if area.width < 3 || area.height < 3 {
        return None;
    }
    if let Some(editor) = &panel.reading {
        return editor.draw(f, area, screen, panel.config_backed);
    }
    if let Some(editor) = &panel.context {
        return editor.draw(f, area, screen);
    }
    // Paint the whole settings page in the candidate palette. The active
    // theme and the "current" marker remain unchanged until confirmation.
    let theme = panel.preview_theme().unwrap_or(screen.theme);
    ui::surface(f, area, theme, ui::Role::Base);
    let row = ROWS[panel.cursor];
    let display_mode = matches!(row, Row::ToolOutput | Row::Summaries);
    let title = if panel.direct && row == Row::Effort {
        "Reasoning effort".to_owned()
    } else if panel.direct || (display_mode && panel.menu.is_some() && area.width < 48) {
        row.label().into()
    } else if panel.menu.is_some() {
        format!("Settings  /  {}", row.label())
    } else {
        "Settings".into()
    };
    let saved;
    let meta = if display_mode && panel.config_backed {
        let label = if row == Row::Summaries {
            panel.saved_summaries.label()
        } else {
            panel.saved_tools.label()
        };
        saved = format!("Saved {label}");
        &saved
    } else {
        row.scope(panel.config_backed)
    };
    let layout = ui::Collection::draw(
        f,
        area,
        theme,
        ui::ListSpec {
            title: &title,
            meta,
            filter: false,
            preview: if area.height <= 20 && panel.menu.is_none() {
                2
            } else {
                4
            },
            footer: u16::from(
                screen.menu_keys
                    || (panel.menu.is_some()
                        && (display_mode || row == Row::Edit(Setting::Approvals))),
            ),
        },
    );
    if panel.menu.is_some()
        && row == Row::Edit(Setting::Approvals)
        && (layout.detail.width < 20 || layout.detail.height < 3 || layout.list.height < 2)
    {
        ui::sheet(f, area, theme, "Enlarge to change permissions", "Esc");
        return None;
    }
    let list = layout.list;
    let width = list.width;
    // In a split view the selected item's shortcut lives in its detail
    // pane. Reserving a column for it here would wrap even common models.
    let shortcuts = screen.menu_keys && !layout.split && width >= MIN_WIDTH_WITH_SHORTCUTS;
    let capacity = usize::from(list.height);
    if capacity == 0 {
        return None;
    }
    let mut rows = if panel.menu.is_none() {
        root_lines(
            screen,
            panel,
            value_width(width, shortcuts),
            capacity.clamp(1, 3),
        )
    } else {
        Vec::new()
    };
    if !rows.is_empty() && rows.len() < capacity {
        if let Some(index) = rows
            .iter()
            .position(|row| matches!(row, RootLine::Heading("Interface")))
        {
            rows.insert(index, RootLine::Spacer);
        }
    }
    let total = panel.menu.as_ref().map_or(rows.len(), |menu| menu.len);
    let range = if let Some(menu) = &panel.menu {
        let current = row
            .choices(&panel.levels)
            .position(|choice| choice == row.value(screen));
        let mut cached = panel.current.get();
        cached[panel.cursor] = current;
        panel.current.set(cached);
        let range = window(total, capacity, menu.cursor..menu.cursor + 1);
        for (line, (index, choice)) in row
            .choices(&panel.levels)
            .enumerate()
            .skip(range.start)
            .take(range.len())
            .enumerate()
        {
            let area = single_row(list, line);
            let (style, hint) = draw_focus(f, area, theme, index == menu.cursor, true);
            let end = area.width.saturating_sub(9);
            let name_width = if area.width >= 20 { end } else { area.width };
            let mut label_x = LABEL_X;
            if row == Row::Effort && !theme.ascii() && name_width >= LABEL_X + 10 {
                if let Some(dial) = super::composer::effort_dial(choice) {
                    cell(f, area, LABEL_X, 1, dial, style);
                }
                label_x += 2;
            }
            cell(
                f,
                area,
                label_x,
                name_width.saturating_sub(label_x),
                row.display_value(choice),
                style,
            );
            if area.width >= 20 && Some(index) == current {
                cell(f, area, end, 7, "current", hint);
            }
        }
        range
    } else {
        let start = rows
            .iter()
            .position(|line| line.owner() == Some(panel.cursor))
            .expect("setting row is rendered");
        let count = rows[start..]
            .iter()
            .take_while(|line| line.owner() == Some(panel.cursor))
            .count();
        let range = window(total, capacity, start..start + count);
        let mut hits = panel.root_hits.borrow_mut();
        hits.clear();
        hits.extend(rows.iter().map(RootLine::owner));
        for (i, row) in rows[range.clone()].iter().enumerate() {
            draw_root_line(
                f,
                single_row(list, i),
                theme,
                row,
                panel.cursor,
                shortcuts,
                &screen.keymap,
            );
        }
        range
    };
    let page = if panel.menu.is_some() {
        range.len()
    } else {
        rows[range.clone()]
            .iter()
            .filter(|row| {
                matches!(
                    row,
                    RootLine::Value {
                        continued: false,
                        ..
                    }
                )
            })
            .count()
    };
    panel.page.set(page.max(1));

    let choice = panel
        .menu
        .as_ref()
        .and_then(|menu| row.choices(&panel.levels).nth(menu.cursor));
    let preview = layout.detail;
    let available = usize::from(preview.width);
    if !preview.is_empty() {
        let mut lines = Vec::new();
        let value = choice.unwrap_or_else(|| row.value(screen));
        if let Some(message) = &panel.feedback {
            for line in wrap_identifier(message, available, 3) {
                lines.push(Line::styled(line, Style::default().fg(theme.warn)));
            }
            if layout.split {
                lines.push(Line::default());
            }
        }
        if layout.split {
            // Keep the concrete selection visible while describing its effect.
            // The full provider route belongs here, away from the composer.
            let current = if matches!(row, Row::Provider | Row::Model) {
                screen
                    .active_model_id()
                    .unwrap_or_else(|| screen.provider_model.clone())
            } else if panel.menu.is_some() {
                row.display_value(value).to_owned()
            } else {
                row.label().to_owned()
            };
            let label = super::theme::sanitize_terminal(&current).replace('\n', " ");
            for part in wrap_identifier(&label, available, 4) {
                lines.push(Line::styled(
                    part,
                    theme.body().add_modifier(Modifier::BOLD),
                ));
            }
            lines.push(Line::default());
        }
        let hint = if row == Row::Effort && panel.levels.len() == 1 {
            if screen.loading_levels {
                "Loading reasoning levels…"
            } else {
                "No reasoning levels reported. Reopen to retry."
            }
        } else if display_mode {
            row.hint(choice)
        } else {
            row.hint(Some(value))
        };
        let ink = if row == Row::Edit(Setting::Approvals) && value == "yolo" {
            theme.warn
        } else {
            theme.dim
        };
        for part in wrap_identifier(&screen.keymap.remap("chat", hint), available, 3) {
            lines.push(Line::styled(part, Style::default().fg(ink)));
        }
        if screen.menu_keys && layout.split && !row.shortcut().is_empty() {
            lines.push(Line::default());
            lines.push(Line::styled(
                format!("{}  in chat", screen.keymap.remap("chat", row.shortcut())),
                Style::default().fg(theme.faint),
            ));
        }
        if row == Row::Edit(Setting::Theme) && layout.split {
            let palette = Theme::for_name(ThemeName::parse(value).unwrap_or(theme.name));
            lines.push(Line::default());
            lines.push(
                Line::from(vec![
                    Span::styled(" Focus ", palette.heading_style()),
                    Span::styled(" + Added ", palette.diff_row_style("+")),
                    Span::styled(" - Removed ", palette.diff_row_style("-")),
                ])
                .style(palette.body().bg(palette.canvas())),
            );
        }
        f.render_widget(Paragraph::new(lines), preview);
    }
    let footer = layout.footer;
    super::overlay::draw_shortcuts(f, footer, theme, panel.shortcuts(footer.width));
    Some(Hit {
        step: 1,
        area: list,
        start: range.start,
        shown: range.len(),
        feedback: None,
        footer,
    })
}

#[cfg(test)]
mod tests {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use super::*;

    fn screen() -> Screen {
        let mut screen = Screen::new("mock", "session", 10, 1000, Theme::default(), false, ".");
        screen.model_provider = Some("本地".into());
        screen.provider_model = "網關/高密度推理模型/maintenance-preview-2026".into();
        screen
    }

    fn paint(terminal: &mut Terminal<TestBackend>, screen: &Screen, panel: &SettingsPanel) -> Hit {
        let mut hit = None;
        terminal
            .draw(|f| {
                let area = f.area();
                hit = draw(f, area, screen, panel);
            })
            .unwrap();
        hit.unwrap()
    }

    fn key(panel: &mut SettingsPanel, code: KeyCode) -> SettingsAction {
        panel.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn reading_editor_previews_all_options_without_changing_current_view() {
        use crate::config::{Density, Fields, Reading, Stats, Timestamps};
        let screen = screen();
        let changed = Reading {
            density: Density::Compact,
            timestamps: Timestamps::Brief,
            stats: Stats {
                elapsed: true,
                input: true,
                output: true,
                cache: true,
                cost: true,
            },
            fields: Fields {
                project: false,
                branch: false,
                model: false,
                usage: false,
            },
        };
        for (w, h) in [(80, 24), (120, 34)] {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            let mut panel = SettingsPanel::new(true, vec![]);
            let frame =
                |term: &Terminal<TestBackend>| super::super::tests::frame_rows(term).join("\n");
            key(&mut panel, KeyCode::Char('r'));
            let initial = paint(&mut terminal, &screen, &panel);
            let text = frame(&terminal);
            for label in [
                "Reading",
                "Normal",
                "Timestamps",
                "Usage",
                "Preview",
                "demo",
                "main",
                "42%",
                "Enter Save",
                "Esc Cancel",
            ] {
                assert!(text.contains(label), "{label} missing in {text}");
            }
            assert_eq!(initial.shown, 11);
            let change = (initial.footer.x..initial.footer.right())
                .find_map(|x| {
                    panel
                        .shortcut(initial, Position::new(x, initial.footer.y), screen.theme)
                        .filter(|k| k.code == KeyCode::Char(' '))
                })
                .expect("visible Space changes the focused setting");
            for field in 0..initial.shown {
                panel.select(field);
                assert_eq!(panel.key(change), SettingsAction::None);
            }
            paint(&mut terminal, &screen, &panel);
            let text = frame(&terminal);
            for label in [
                "Compact",
                "Brief",
                "14:32",
                "0.4s",
                "3.1k",
                "cache 2.3k",
                "$0.01",
            ] {
                assert!(text.contains(label), "{label} missing in {text}");
            }
            assert!(!text.contains("42%") && !text.contains("demo"), "{text}");
            assert_eq!(
                key(&mut panel, KeyCode::Enter),
                SettingsAction::Reading(changed)
            );
            assert_eq!(screen.reading_prefs, Reading::default());
            assert_eq!(key(&mut panel, KeyCode::Esc), SettingsAction::None);
            assert!(panel.reading.is_none());
            key(&mut panel, KeyCode::Enter);
            assert_eq!(
                key(&mut panel, KeyCode::Enter),
                SettingsAction::Reading(Reading::default())
            );
            let mut panel = SettingsPanel::reading(changed, true);
            panel.select(1);
            key(&mut panel, KeyCode::Char(' '));
            paint(&mut terminal, &screen, &panel);
            assert!(frame(&terminal).contains("2026-01-02 14:33"));
            key(&mut panel, KeyCode::Char('x'));
            assert_eq!(
                key(&mut panel, KeyCode::Enter),
                SettingsAction::Reading(Reading {
                    timestamps: Timestamps::Off,
                    ..changed
                })
            );
            key(&mut panel, KeyCode::Char('d'));
            assert_eq!(
                key(&mut panel, KeyCode::Enter),
                SettingsAction::Reading(Reading::default())
            );
            assert_eq!(key(&mut panel, KeyCode::Esc), SettingsAction::Close);
        }
    }

    #[test]
    fn reading_save_failure_keeps_the_draft_and_applies_nothing() {
        let mut screen = screen();
        let mut sess = SessionState {
            cfg: Default::default(),
            provider: None,
            model: None,
            session_name: "session".into(),
            config_file: Some(std::env::temp_dir()),
            jobs: None,
        };
        let mut panel = SettingsPanel::reading(screen.reading_prefs, true);
        key(&mut panel, KeyCode::Char(' '));
        let SettingsAction::Reading(changed) = key(&mut panel, KeyCode::Enter) else {
            panic!()
        };
        screen.overlay = Some(Overlay::Settings(panel));
        screen.save_reading(&mut sess, changed);
        assert_eq!(screen.reading_prefs, Reading::default());
        assert_eq!(sess.cfg.ui.reading, Reading::default());
        let Some(Overlay::Settings(panel)) = &mut screen.overlay else {
            panic!()
        };
        assert!(panel
            .reading
            .as_ref()
            .unwrap()
            .error
            .as_ref()
            .unwrap()
            .contains("Not saved"));
        assert_eq!(key(panel, KeyCode::Enter), SettingsAction::Reading(changed));
        sess.config_file = None;
        screen.save_reading(&mut sess, changed);
        assert_eq!(screen.reading_prefs, changed);
        assert_eq!(sess.cfg.ui.reading, changed);
        assert!(screen.overlay.is_none());
    }

    #[test]
    fn summary_menu_shows_current_and_saved_modes_even_at_40_columns() {
        let mut screen = screen();
        screen.set_summary_display(SummaryDisplay::Hidden);
        for (w, h) in [(40, 16), (80, 24), (120, 34)] {
            let mut panel =
                SettingsPanel::new(true, vec![]).with_summary_display(SummaryDisplay::Expanded);
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            paint(&mut terminal, &screen, &panel);
            key(&mut panel, KeyCode::Char('s'));
            paint(&mut terminal, &screen, &panel);
            let rows = super::super::tests::frame_rows(&terminal);
            let frame = rows.join("\n");
            for label in [
                "Summaries",
                "Auto",
                "Saved Expanded",
                "Enter apply",
                "Esc back",
            ] {
                assert!(frame.contains(label), "{label} missing in {frame}");
            }
            assert!(
                rows.iter()
                    .any(|row| row.contains("Hidden") && row.contains("current")),
                "{frame}"
            );
            assert_eq!(panel.menu.as_ref().unwrap().cursor, 2);
            key(&mut panel, KeyCode::Home);
            assert_eq!(key(&mut panel, KeyCode::Esc), SettingsAction::None);
            paint(&mut terminal, &screen, &panel);
            let frame = super::super::tests::frame_rows(&terminal).join("\n");
            assert!(
                frame.contains("Alt+S") && frame.contains("temporary"),
                "{frame}"
            );
            assert_eq!(panel.saved_summaries, SummaryDisplay::Expanded);
            assert_eq!(screen.transcript.summary_display(), SummaryDisplay::Hidden);
            // Confirming today's temporary mode explicitly must still save it.
            key(&mut panel, KeyCode::Enter);
            assert_eq!(
                key(&mut panel, KeyCode::Enter),
                SettingsAction::SetSummaryDisplay(SummaryDisplay::Hidden)
            );
            for (index, mode) in SummaryDisplay::ALL.into_iter().enumerate() {
                key(&mut panel, KeyCode::Enter);
                panel.select(index);
                assert_eq!(
                    key(&mut panel, KeyCode::Enter),
                    SettingsAction::SetSummaryDisplay(mode)
                );
            }
        }
    }

    #[test]
    fn failed_summary_save_preserves_current_mode_and_session_defaults() {
        let mut screen = screen();
        let mut sess = SessionState {
            cfg: Default::default(),
            provider: None,
            model: None,
            session_name: "session".into(),
            config_file: Some(std::env::temp_dir()),
            jobs: None,
        };
        screen.set_summary_display(SummaryDisplay::Expanded);
        screen.transcript.set_tool_display(ToolDisplay::Compact);
        screen.open_settings(&sess);
        screen.save_summary_display(&mut sess, SummaryDisplay::Hidden);
        assert_eq!(
            screen.transcript.summary_display(),
            SummaryDisplay::Expanded
        );
        assert_eq!(sess.cfg.ui.summaries, SummaryDisplay::Auto);
        let Some(Overlay::Settings(panel)) = &screen.overlay else {
            panic!("expected settings")
        };
        assert_eq!(panel.saved_summaries, SummaryDisplay::Auto);
        assert!(panel.feedback.as_deref().unwrap().contains("Not saved"));
        sess.config_file = None;
        screen.open_settings(&sess);
        screen.save_summary_display(&mut sess, SummaryDisplay::Hidden);
        assert_eq!(screen.transcript.summary_display(), SummaryDisplay::Hidden);
        assert_eq!(sess.cfg.ui.summaries, SummaryDisplay::Hidden);
        assert_eq!(screen.transcript.tool_display(), ToolDisplay::Compact);
        let Some(Overlay::Settings(panel)) = &screen.overlay else {
            panic!("expected settings")
        };
        assert!(panel
            .feedback
            .as_deref()
            .unwrap()
            .contains("for this session"));
    }

    #[test]
    fn tool_preview_menu_distinguishes_temporary_and_persisted_modes() {
        let screen = screen();
        screen.transcript.set_tool_display(ToolDisplay::Detailed);
        for (w, h) in [(40, 16), (80, 30), (120, 36)] {
            let mut panel = SettingsPanel::new(true, vec![]).with_tool_display(ToolDisplay::Hidden);
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            paint(&mut terminal, &screen, &panel);
            key(&mut panel, KeyCode::Char('t'));
            paint(&mut terminal, &screen, &panel);
            let rows = super::super::tests::frame_rows(&terminal);
            let frame = rows.join("\n");
            for label in [
                "Tool previews",
                "Smart",
                "Detailed",
                "Compact",
                "Hidden",
                "Saved Hidden",
                "Enter apply",
            ] {
                assert!(frame.contains(label), "{label} missing in {frame}");
            }
            assert!(
                rows.iter()
                    .any(|row| row.contains("Detailed") && row.contains("current")),
                "{frame}"
            );
            key(&mut panel, KeyCode::Down);
            assert_eq!(key(&mut panel, KeyCode::Esc), SettingsAction::None);
            assert_eq!(screen.transcript.tool_display(), ToolDisplay::Detailed);
            assert_eq!(panel.saved_tools, ToolDisplay::Hidden);
            key(&mut panel, KeyCode::Enter);
            assert_eq!(
                key(&mut panel, KeyCode::Enter),
                SettingsAction::SetToolDisplay(ToolDisplay::Detailed)
            );
            for (index, mode) in ToolDisplay::ALL.into_iter().enumerate() {
                key(&mut panel, KeyCode::Enter);
                panel.select(index);
                assert_eq!(
                    key(&mut panel, KeyCode::Enter),
                    SettingsAction::SetToolDisplay(mode)
                );
            }
        }
    }

    #[test]
    fn tool_preview_save_failure_keeps_both_the_active_and_saved_modes() {
        let mut screen = screen();
        let mut sess = SessionState {
            cfg: Default::default(),
            provider: None,
            model: None,
            session_name: "session".into(),
            config_file: Some(std::env::temp_dir()),
            jobs: None,
        };
        screen.transcript.set_tool_display(ToolDisplay::Detailed);
        screen.open_settings(&sess);
        screen.save_tool_display(&mut sess, ToolDisplay::Hidden);
        assert_eq!(screen.transcript.tool_display(), ToolDisplay::Detailed);
        assert_eq!(sess.cfg.ui.tools, ToolDisplay::Smart);
        let Some(Overlay::Settings(panel)) = &screen.overlay else {
            panic!("expected settings")
        };
        assert!(panel.feedback.as_deref().unwrap().contains("Not saved"));
        sess.config_file = None;
        screen.open_settings(&sess);
        screen.save_tool_display(&mut sess, ToolDisplay::Compact);
        assert_eq!(screen.transcript.tool_display(), ToolDisplay::Compact);
        assert_eq!(sess.cfg.ui.tools, ToolDisplay::Compact);
        let Some(Overlay::Settings(panel)) = &screen.overlay else {
            panic!("expected settings")
        };
        assert!(panel
            .feedback
            .as_deref()
            .unwrap()
            .contains("for this session"));
    }

    #[test]
    fn context_editor_previews_the_effective_budget_and_rejects_invalid_drafts() {
        use crate::agent::tui::SessionState;
        let mut screen = screen();
        screen.max_context = 100_000;
        let mut sess = SessionState {
            cfg: Default::default(),
            provider: None,
            model: None,
            session_name: "session".into(),
            config_file: None,
            jobs: None,
        };
        let mut panel = SettingsPanel::default();
        assert_eq!(
            key(&mut panel, KeyCode::Char('c')),
            SettingsAction::EditContext
        );
        screen.overlay = Some(super::super::overlay::Overlay::Settings(panel));
        screen.edit_context(&sess);
        let panel = |screen: &mut Screen, code| {
            let Some(super::super::overlay::Overlay::Settings(panel)) = &mut screen.overlay else {
                panic!("settings closed")
            };
            key(panel, code)
        };
        let preview = |screen: &Screen, w, h| {
            let Some(super::super::overlay::Overlay::Settings(panel)) = &screen.overlay else {
                panic!("settings closed")
            };
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            paint(&mut terminal, screen, panel);
            super::super::tests::frame_rows(&terminal).join("\n")
        };
        for (w, h) in [(40, 16), (60, 20), (120, 34)] {
            let frame = preview(&screen, w, h);
            for needle in [
                "Context management",
                "Global",
                "Trigger 80000 · Target 60000",
                "F6 save",
                "F7 reset",
                "Tab scope",
            ] {
                assert!(frame.contains(needle), "{needle} in {frame}");
            }
        }
        for _ in 0..3 {
            panel(&mut screen, KeyCode::Down);
        }
        for code in [
            KeyCode::Enter,
            KeyCode::Char('8'),
            KeyCode::Char('0'),
            KeyCode::Enter,
        ] {
            panel(&mut screen, code);
        }
        assert!(preview(&screen, 60, 20).contains("Target must be positive and below trigger"));
        assert_eq!(
            panel(&mut screen, KeyCode::F(6)),
            SettingsAction::SaveContext
        );
        assert!(!screen.save_context(&mut sess));
        assert_eq!(sess.cfg.compaction.default.target, 60);
        for code in [
            KeyCode::Enter,
            KeyCode::Char('5'),
            KeyCode::Char('0'),
            KeyCode::Enter,
        ] {
            panel(&mut screen, code);
        }
        assert!(preview(&screen, 60, 20).contains("Trigger 80000 · Target 50000"));
        assert!(screen.save_context(&mut sess));
        assert_eq!(sess.cfg.compaction.default.target, 50);
    }

    #[test]
    fn effort_menu_preserves_provider_order_before_applying() {
        let mut panel = SettingsPanel::effort(
            vec!["default".into(), "low".into(), "max".into()],
            "low",
            false,
        );
        assert_eq!(panel.menu.as_ref().unwrap().cursor, 1);
        assert_eq!(key(&mut panel, KeyCode::Esc), SettingsAction::Close);
        assert_eq!(key(&mut panel, KeyCode::Down), SettingsAction::None);
        assert_eq!(
            key(&mut panel, KeyCode::Enter),
            SettingsAction::ApplyEffort("max".into())
        );
    }

    #[test]
    fn permission_label_opens_on_the_actual_mode_and_cancel_has_no_effect() {
        for &mode in PermissionMode::ALL.iter() {
            let mut panel = SettingsPanel::permissions(mode);
            assert_eq!(
                PermissionMode::ALL[panel.menu.as_ref().unwrap().cursor],
                mode
            );
            assert_eq!(key(&mut panel, KeyCode::Enter), SettingsAction::Close);
            let mut panel = SettingsPanel::permissions(mode);
            key(&mut panel, KeyCode::Down);
            assert_eq!(key(&mut panel, KeyCode::Esc), SettingsAction::Close);
        }
        let mut panel = SettingsPanel::permissions(PermissionMode::ReadOnly);
        key(&mut panel, KeyCode::Down);
        for event in [
            KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Repeat),
            KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL),
            KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL),
        ] {
            assert_eq!(panel.key(event), SettingsAction::None);
        }
        assert_eq!(key(&mut panel, KeyCode::Esc), SettingsAction::Close);
        let mut panel = SettingsPanel::permissions(PermissionMode::ALL[0]);
        key(&mut panel, KeyCode::Down);
        assert_eq!(
            key(&mut panel, KeyCode::Enter),
            SettingsAction::ApplyPermission(PermissionMode::ALL[1])
        );
    }

    #[test]
    fn unicode_model_continuation_aligns_and_clicks_as_model_at_sixty_columns() {
        let mut screen = screen();
        screen.menu_keys = true;
        let mut panel = SettingsPanel::default();
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        let hit = paint(&mut terminal, &screen, &panel);
        let buffer = terminal.backend().buffer();
        let provider_y = (hit.area.y..hit.area.bottom())
            .find(|&y| buffer[(hit.area.x + 3, y)].symbol() == "P")
            .unwrap();
        let model_y = provider_y + 1;
        let continuation_y = model_y + 1;
        let value_x = (hit.area.x..hit.area.right())
            .find(|&x| buffer[(x, provider_y)].symbol() == "本")
            .unwrap();
        assert_eq!(buffer[(value_x, model_y)].symbol(), "網");
        assert!((hit.area.x..value_x).all(|x| buffer[(x, continuation_y)].symbol() == " "));
        assert_ne!(buffer[(value_x, continuation_y)].symbol(), " ");
        let shortcut_x = (value_x..hit.area.right())
            .rev()
            .find(|&x| buffer[(x, provider_y)].symbol() == "/")
            .unwrap();
        assert_eq!(
            (shortcut_x..shortcut_x + 6)
                .map(|x| buffer[(x, model_y)].symbol())
                .collect::<String>(),
            "Ctrl+T"
        );

        panel.select(hit.start + usize::from(continuation_y - hit.area.y));
        assert_eq!(
            key(&mut panel, KeyCode::Enter),
            SettingsAction::Command("/model".into())
        );
    }

    #[test]
    fn short_scrolled_view_maps_clicks_and_toggles_without_a_submenu() {
        let mut screen = screen();
        screen.sidebar = true;
        let mut panel = SettingsPanel::new(true, vec!["default".into(), "custom".into()]);
        let mut terminal = Terminal::new(TestBackend::new(60, 6)).unwrap();
        key(&mut panel, KeyCode::End);
        let hit = paint(&mut terminal, &screen, &panel);
        assert!(hit.start > 0);
        let sidebar = (hit.area.y..hit.area.bottom())
            .find(|&y| {
                (hit.area.x..hit.area.right())
                    .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                    .collect::<String>()
                    .contains("Sidebar")
            })
            .expect("sidebar visible above the selected bell");
        panel.select(hit.start + usize::from(sidebar - hit.area.y));
        assert_eq!(
            key(&mut panel, KeyCode::Enter),
            SettingsAction::Set(Setting::Sidebar, "off".into())
        );
        assert!(panel.menu.is_none());
        let repeat =
            KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Repeat);
        assert_eq!(panel.key(repeat), SettingsAction::None);
        screen.sidebar = false;
        panel.set_feedback("Previous save failed".into());
        paint(&mut terminal, &screen, &panel);
        assert_eq!(
            key(&mut panel, KeyCode::Char(' ')),
            SettingsAction::Set(Setting::Sidebar, "on".into())
        );
        assert!(panel.feedback.is_none());
        assert_eq!(key(&mut panel, KeyCode::Esc), SettingsAction::Close);
    }

    #[test]
    fn permissions_preview_requires_apply_and_escape_preserves_current_mode() {
        let mut screen = screen();
        screen.mode = PermissionMode::Edit;
        let mut panel = SettingsPanel::default();
        let mut terminal = Terminal::new(TestBackend::new(60, 14)).unwrap();
        panel.move_cursor(3);
        paint(&mut terminal, &screen, &panel);
        assert_eq!(key(&mut panel, KeyCode::Enter), SettingsAction::None);
        key(&mut panel, KeyCode::End);
        let hit = paint(&mut terminal, &screen, &panel);
        let buffer = terminal.backend().buffer();
        let warning = (hit.area.bottom()..hit.footer.y)
            .find(|&y| {
                (hit.area.x..hit.area.right())
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    .contains("No prompts")
            })
            .expect("YOLO needs a visible warning above the actions");
        assert!(
            (hit.area.x..hit.area.right()).any(|x| buffer[(x, warning)].fg == screen.theme.warn)
        );
        assert_eq!(key(&mut panel, KeyCode::Char(' ')), SettingsAction::None);
        assert_eq!(key(&mut panel, KeyCode::Esc), SettingsAction::None);
        assert_eq!(key(&mut panel, KeyCode::Enter), SettingsAction::None);
        assert_eq!(panel.menu.as_ref().unwrap().cursor, 1);
        key(&mut panel, KeyCode::Down);
        assert_eq!(
            key(&mut panel, KeyCode::Enter),
            SettingsAction::Set(Setting::Approvals, "review".into())
        );
        assert_eq!(key(&mut panel, KeyCode::Esc), SettingsAction::Close);
    }

    #[test]
    fn split_settings_keep_long_models_intact_and_one_relevant_shortcut() {
        let mut screen = screen();
        screen.menu_keys = true;
        screen.model_provider = Some("magpie".into());
        screen.provider_model = "auto/deepseek-v4.1-flash".into();
        let mut panel = SettingsPanel::default();
        let mut terminal = Terminal::new(TestBackend::new(120, 34)).unwrap();
        paint(&mut terminal, &screen, &panel);
        let rows = super::super::tests::frame_rows(&terminal);
        let text = rows.join("\n");
        assert!(
            rows.iter()
                .any(|r| r.contains("Model") && r.contains(&screen.provider_model)),
            "{text}"
        );
        assert!(text.contains("magpie/auto/deepseek-v4.1-flash"));
        assert!(text.contains("/provider") && !text.contains("Ctrl+B") && !text.contains("Ctrl+T"));
        panel.move_cursor(1);
        paint(&mut terminal, &screen, &panel);
        let text = super::super::tests::frame_rows(&terminal).join("\n");
        assert!(text.contains("Ctrl+T") && !text.contains("/provider"));
        let cfg = toml::from_str("[ui.keys]\n'chat.models'='Alt+T'").unwrap();
        screen.keymap = super::super::keymap::Keymap::from_config(&cfg);
        paint(&mut terminal, &screen, &panel);
        let text = super::super::tests::frame_rows(&terminal).join("\n");
        assert!(text.contains("Alt+T") && !text.contains("Ctrl+T"));
    }

    #[test]
    fn settings_at_sixty_columns_keep_values_in_one_row_and_actions_in_the_footer() {
        let mut screen = screen();
        screen.menu_keys = true;
        screen.provider_model = "auto/deepseek-v4.1-flash".into();
        let mut panel = SettingsPanel::new(true, vec!["default".into()]);
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        let hit = paint(&mut terminal, &screen, &panel);
        let rows = |term: &Terminal<TestBackend>| -> Vec<String> {
            (0..20)
                .map(|y| {
                    (0..60)
                        .map(|x| term.backend().buffer()[(x, y)].symbol())
                        .collect()
                })
                .collect()
        };
        let initial = rows(&terminal);
        let model = initial.iter().find(|line| line.contains("Ctrl+T")).unwrap();
        assert!(model.contains(screen.provider_model.as_str()));
        assert!(initial[0].contains("Session only"));
        assert!(
            initial[usize::from(hit.area.bottom())..usize::from(hit.footer.y)]
                .iter()
                .any(|line| line.contains("default model"))
        );
        assert!(initial[usize::from(hit.footer.y)].contains("Enter open"));
        key(&mut panel, KeyCode::End);
        let hit = paint(&mut terminal, &screen, &panel);
        let bell = rows(&terminal);
        assert!(bell[0].contains("Saves to config"));
        assert!(
            bell[usize::from(hit.area.bottom())..usize::from(hit.footer.y)]
                .iter()
                .any(|line| line.contains("Ring when"))
        );
        assert!(bell[usize::from(hit.footer.y)].contains("Space toggle"));
        assert_eq!(panel.page.get(), ROWS.len());
    }

    #[test]
    fn footer_actions_use_visible_hit_targets() {
        let mut screen = screen();
        screen.menu_keys = true;
        screen.bell = false;
        let mut panel = SettingsPanel::default();
        let mut terminal = Terminal::new(TestBackend::new(36, 16)).unwrap();
        key(&mut panel, KeyCode::End);
        let hit = paint(&mut terminal, &screen, &panel);
        let click = |offset: u16| Position::new(hit.footer.x + offset, hit.footer.y);
        assert_eq!(panel.shortcut(hit, click(0), screen.theme), None);
        let toggle = panel.shortcut(hit, click(8), screen.theme).unwrap();
        assert_eq!(toggle.code, KeyCode::Char(' '));
        assert_eq!(
            panel.key(toggle),
            SettingsAction::Set(Setting::Bell, "on".into())
        );
        assert_eq!(panel.shortcut(hit, click(17), screen.theme), None);
        let esc = panel
            .shortcut(hit, click(hit.footer.width - 2), screen.theme)
            .unwrap();
        assert_eq!(panel.key(esc), SettingsAction::Close);
    }
}
