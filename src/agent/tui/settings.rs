use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::ops::Range;

use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::{Margin, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::overlay::{centred, clear_block, wrap_identifier, Hit};
use super::theme::{Theme, ThemeName};
use super::Screen;
use crate::tools::PermissionMode;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Setting {
    Approvals,
    Theme,
    ToolOutput,
    Sidebar,
    Bell,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum SettingsAction {
    None,
    Close,
    Command(String),
    Set(Setting, String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    Provider,
    Model,
    Effort,
    Edit(Setting),
}

const ROWS: [Row; 8] = [
    Row::Provider,
    Row::Model,
    Row::Effort,
    Row::Edit(Setting::Approvals),
    Row::Edit(Setting::Theme),
    Row::Edit(Setting::ToolOutput),
    Row::Edit(Setting::Sidebar),
    Row::Edit(Setting::Bell),
];

impl Row {
    fn label(self) -> &'static str {
        match self {
            Self::Provider => "Provider",
            Self::Model => "Model",
            Self::Effort => "Effort",
            Self::Edit(Setting::Approvals) => "Permissions",
            Self::Edit(Setting::Theme) => "Theme",
            Self::Edit(Setting::ToolOutput) => "Tool previews",
            Self::Edit(Setting::Sidebar) => "Sidebar",
            Self::Edit(Setting::Bell) => "Bell",
        }
    }

    fn shortcut(self) -> &'static str {
        match self {
            Self::Provider => "/provider",
            Self::Model => "/model",
            Self::Effort => "/effort",
            Self::Edit(Setting::Approvals) => "Shift+Tab",
            Self::Edit(Setting::Theme) => "Ctrl+T",
            Self::Edit(Setting::ToolOutput) => "Ctrl+O",
            Self::Edit(Setting::Sidebar) => "Ctrl+B",
            Self::Edit(Setting::Bell) => "",
        }
    }

    fn value(self, screen: &Screen) -> &str {
        let toggle = |on| if on { "on" } else { "off" };
        match self {
            Self::Provider => screen.model_provider.as_deref().unwrap_or("Unknown"),
            Self::Model => &screen.provider_model,
            Self::Effort => &screen.preset,
            Self::Edit(Setting::Approvals) => screen.mode.as_str(),
            Self::Edit(Setting::Theme) => screen.theme.name.as_str(),
            Self::Edit(Setting::ToolOutput) => toggle(screen.transcript.details()),
            Self::Edit(Setting::Sidebar) => toggle(screen.sidebar),
            Self::Edit(Setting::Bell) => toggle(screen.bell),
        }
    }

    fn display_value(self, value: &str) -> &str {
        match (self, value) {
            (Self::Edit(Setting::ToolOutput), "on") => "Detailed",
            (Self::Edit(Setting::ToolOutput), "off") => "Compact",
            (Self::Edit(Setting::Sidebar | Setting::Bell), "on") => "On",
            (Self::Edit(Setting::Sidebar | Setting::Bell), "off") => "Off",
            _ => value,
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

    fn choices(self, presets: &[String]) -> impl Iterator<Item = &str> {
        (0..).map_while(move |i| match self {
            Self::Provider | Self::Model => None,
            Self::Effort => presets.get(i).map(String::as_str),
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
    presets: Vec<String>,
    cursor: usize,
    menu: Option<ChoiceMenu>,
    feedback: Option<String>,
    current: Cell<[Option<usize>; ROWS.len()]>,
    // Root rows can span multiple screen lines, and headings are not clickable.
    root_hits: RefCell<Vec<Option<usize>>>,
    page: Cell<usize>,
}

impl Default for SettingsPanel {
    fn default() -> Self {
        Self::new(false, crate::config::Config::default().preset_names())
    }
}

impl SettingsPanel {
    pub(super) fn new(config_backed: bool, presets: Vec<String>) -> Self {
        Self {
            config_backed,
            presets,
            cursor: 0,
            menu: None,
            feedback: None,
            current: Cell::new([None; ROWS.len()]),
            root_hits: RefCell::new(Vec::new()),
            page: Cell::new(1),
        }
    }

    pub(super) fn permissions(self, mode: PermissionMode) -> Self {
        self.choice_menu(Row::Edit(Setting::Approvals), mode.as_str())
    }

    pub(super) fn effort(self, preset: &str) -> Self {
        self.choice_menu(Row::Effort, preset)
    }

    fn choice_menu(mut self, row: Row, value: &str) -> Self {
        self.cursor = ROWS
            .iter()
            .position(|entry| *entry == row)
            .expect("settings row");
        self.menu = Some(ChoiceMenu {
            cursor: row
                .choices(&self.presets)
                .position(|choice| choice == value)
                .unwrap_or_default(),
            len: row.choices(&self.presets).count(),
        });
        self
    }

    pub(super) fn set_feedback(&mut self, feedback: String) {
        self.feedback = Some(feedback);
    }

    pub(super) fn move_cursor(&mut self, delta: isize) {
        if let Some(menu) = &mut self.menu {
            menu.cursor = menu.cursor.saturating_add_signed(delta).min(menu.len - 1);
        } else {
            self.focus(self.cursor.saturating_add_signed(delta).min(ROWS.len() - 1));
        }
    }

    pub(super) fn select(&mut self, line: usize) {
        if let Some(menu) = &mut self.menu {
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
        match key.code {
            KeyCode::Esc => {
                if self.menu.take().is_none() {
                    return SettingsAction::Close;
                }
            }
            KeyCode::Enter => return self.activate(),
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
            if Some(menu.cursor) == current {
                return SettingsAction::None;
            }
            let value = row
                .choices(&self.presets)
                .nth(menu.cursor)
                .expect("valid choice");
            return match row {
                Row::Effort => SettingsAction::Command(format!("/effort {value}")),
                Row::Edit(setting) => SettingsAction::Set(setting, value.to_string()),
                Row::Provider | Row::Model => unreachable!("picker rows have no choice menu"),
            };
        }
        match row {
            Row::Provider => SettingsAction::Command("/provider".into()),
            Row::Model => SettingsAction::Command("/model".into()),
            Row::Effort | Row::Edit(_) => {
                let len = row.choices(&self.presets).count();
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
const VALUE_X: u16 = 16;
const SHORTCUT_WIDTH: u16 = 13;
const MIN_WIDTH_WITH_SHORTCUTS: u16 = 46;

fn value_width(width: u16) -> u16 {
    let reserved = if width >= MIN_WIDTH_WITH_SHORTCUTS {
        SHORTCUT_WIDTH + 2
    } else {
        0
    };
    width.saturating_sub(VALUE_X + reserved + 1)
}

#[derive(Debug)]
enum RootLine<'a> {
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
            Self::Heading(_) => None,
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
            .choices(&panel.presets)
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
        (Style::default(), Style::default())
    } else {
        (theme.body(), Style::default().fg(theme.dim))
    }
}

fn draw_root_line(f: &mut Frame, area: Rect, theme: Theme, row: &RootLine<'_>, focus: usize) {
    match row {
        RootLine::Heading(title) => {
            cell(f, area, 1, area.width, title, theme.heading_style());
            if *title == "Agent" && area.width >= MIN_WIDTH_WITH_SHORTCUTS {
                let x = area.width - SHORTCUT_WIDTH - 1;
                cell(
                    f,
                    area,
                    x,
                    SHORTCUT_WIDTH,
                    "Chat shortcut",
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
            let (text_style, hint_style) = draw_focus(f, area, theme, selected, !*continued);
            if !continued {
                cell(
                    f,
                    area,
                    LABEL_X,
                    VALUE_X - LABEL_X - 2,
                    row.label(),
                    text_style,
                );
                if area.width >= MIN_WIDTH_WITH_SHORTCUTS {
                    let x = area.width - SHORTCUT_WIDTH - 1;
                    cell(f, area, x, SHORTCUT_WIDTH, row.shortcut(), hint_style);
                }
            }
            cell(f, area, VALUE_X, value_width(area.width), text, text_style);
        }
    }
}

fn single_row(area: Rect, offset: usize) -> Rect {
    Rect::new(area.x, area.y + offset as u16, area.width, 1)
}

fn list_height(height: u16) -> u16 {
    height - u16::from(height >= 2) - u16::from(height >= 3)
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
    let margin = Margin::new(1, 1);
    let theme = screen.theme;
    let row = ROWS[panel.cursor];
    let max_height = if area.height >= 12 {
        area.height - 2
    } else {
        area.height
    };
    let mut rect = centred(area, 76, max_height);
    let width = rect.width - 2;
    let model_lines = usize::from(list_height(rect.height - 2)).clamp(1, 3);
    let rows = if panel.menu.is_none() {
        root_lines(screen, panel, value_width(width), model_lines)
    } else {
        Vec::new()
    };
    let total = panel.menu.as_ref().map_or(rows.len(), |menu| menu.len);
    let height = (total + 4).min(usize::from(rect.height)) as u16;
    rect.y += (rect.height - height) / 2;
    rect.height = height;
    let separator = if theme.glyphs.prompt == ">" {
        " / "
    } else {
        " · "
    };
    let title = panel
        .menu
        .as_ref()
        .map(|_| format!("settings{separator}{}", row.label()));
    clear_block(f, rect, theme, title.as_deref().unwrap_or("settings"), None);

    let inner = rect.inner(margin);
    let list = Rect {
        height: list_height(inner.height),
        ..inner
    };
    let capacity = usize::from(list.height);
    let range = if let Some(menu) = &panel.menu {
        let current = row
            .choices(&panel.presets)
            .position(|choice| choice == row.value(screen));
        let mut cached = panel.current.get();
        cached[panel.cursor] = current;
        panel.current.set(cached);
        let range = window(total, capacity, menu.cursor..menu.cursor + 1);
        for (line, (index, choice)) in row
            .choices(&panel.presets)
            .enumerate()
            .skip(range.start)
            .take(range.len())
            .enumerate()
        {
            let area = single_row(list, line);
            let (style, hint) = draw_focus(f, area, theme, index == menu.cursor, true);
            let end = area.width.saturating_sub(9);
            let name_width = if area.width >= 20 { end } else { area.width };
            cell(
                f,
                area,
                LABEL_X,
                name_width.saturating_sub(LABEL_X),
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
            draw_root_line(f, single_row(list, i), theme, row, panel.cursor);
        }
        range
    };
    panel.page.set(range.len().max(1));

    let style = Style::default().fg(theme.dim);
    let feedback_replaces_footer = inner.height == 2 && panel.feedback.is_some();
    if inner.height >= 3 || feedback_replaces_footer {
        let text = panel
            .feedback
            .as_deref()
            .unwrap_or_else(|| row.scope(panel.config_backed));
        cell(
            f,
            single_row(inner, capacity),
            1,
            width.saturating_sub(2),
            text,
            style,
        );
    }
    if inner.height >= 2 && !feedback_replaces_footer {
        let text = match (
            panel.menu.is_some(),
            width >= 37,
            theme.glyphs.prompt == ">",
        ) {
            (false, true, false) => "↑/↓ move · Enter edit · Esc close",
            (true, true, false) => "↑/↓ move · Enter apply · Esc back",
            (false, true, true) => "Up/Down move / Enter edit / Esc close",
            (true, true, true) => "Up/Down move / Enter apply / Esc back",
            (false, false, _) => "Esc close  Enter edit",
            (true, false, _) => "Esc back  Enter apply",
        };
        cell(
            f,
            single_row(inner, usize::from(inner.height - 1)),
            1,
            width.saturating_sub(1),
            text,
            style,
        );
    }
    Some(Hit {
        area: list,
        start: range.start,
        shown: range.len(),
        feedback: None,
    })
}

#[cfg(test)]
mod tests {
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::KeyModifiers;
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
    fn unicode_model_continuation_aligns_and_clicks_as_model_at_sixty_columns() {
        let screen = screen();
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
        assert_eq!(buffer[(shortcut_x, model_y)].symbol(), "/");

        panel.select(hit.start + usize::from(continuation_y - hit.area.y));
        assert_eq!(
            key(&mut panel, KeyCode::Enter),
            SettingsAction::Command("/model".into())
        );
    }

    #[test]
    fn short_scrolled_view_maps_clicks_and_esc_backs_out_of_a_choice() {
        let screen = screen();
        let mut panel = SettingsPanel::new(true, vec!["balanced".into(), "custom".into()]);
        let mut terminal = Terminal::new(TestBackend::new(60, 6)).unwrap();
        key(&mut panel, KeyCode::End);
        let hit = paint(&mut terminal, &screen, &panel);
        assert!(hit.start > 0);
        panel.select(hit.start); // Sidebar, one row above the selected Bell.
        assert_eq!(key(&mut panel, KeyCode::Enter), SettingsAction::None);
        paint(&mut terminal, &screen, &panel);
        key(&mut panel, KeyCode::Down);
        assert_eq!(key(&mut panel, KeyCode::Esc), SettingsAction::None);
        assert_eq!(key(&mut panel, KeyCode::Enter), SettingsAction::None);
        paint(&mut terminal, &screen, &panel);
        key(&mut panel, KeyCode::Down);
        assert_eq!(
            key(&mut panel, KeyCode::Enter),
            SettingsAction::Set(Setting::Sidebar, "off".into())
        );
        assert_eq!(key(&mut panel, KeyCode::Esc), SettingsAction::Close);
    }
}
