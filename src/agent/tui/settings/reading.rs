//! Edit a single draft. The preview only uses labelled sample data and
//! never changes the conversation's layout or position while editing.
use super::*;
use crate::config::{Density, Timestamps};

impl Screen {
    pub(in crate::agent::tui) fn save_reading(&mut self, sess: &mut SessionState, prefs: Reading) {
        let Some(status) =
            self.save_display(sess, model_settings::Choice::Reading(prefs), "Reading")
        else {
            return;
        };
        sess.cfg.ui.reading = prefs;
        self.set_reading(prefs);
        let feedback = format!("Reading {status}");
        if let Some(Overlay::Settings(panel)) = &mut self.overlay {
            self.overlay_hit.set(None);
            panel.reading_base = prefs;
            panel.reading = None;
            if !panel.direct {
                panel.set_feedback(feedback);
                return;
            }
            self.close_overlay();
        }
        self.flash(feedback);
    }
}

#[derive(Clone, Copy)]
enum Field {
    Density,
    Time,
    Elapsed,
    Input,
    Output,
    Cache,
    Cost,
    Project,
    Branch,
    Model,
    Usage,
}
const FIELDS: [Field; 11] = [
    Field::Density,
    Field::Time,
    Field::Elapsed,
    Field::Input,
    Field::Output,
    Field::Cache,
    Field::Cost,
    Field::Project,
    Field::Branch,
    Field::Model,
    Field::Usage,
];

impl Field {
    fn label(self) -> &'static str {
        match self {
            Self::Density => "Density",
            Self::Time => "Timestamps",
            Self::Elapsed => "Elapsed",
            Self::Input => "Input tokens",
            Self::Output => "Output tokens",
            Self::Cache => "Cache",
            Self::Cost => "Cost",
            Self::Project => "Project",
            Self::Branch => "Branch",
            Self::Model => "Model",
            Self::Usage => "Usage",
        }
    }

    fn group(self) -> &'static str {
        match self {
            Self::Density | Self::Time => "Layout",
            Self::Elapsed | Self::Input | Self::Output | Self::Cache | Self::Cost => "Answer stats",
            Self::Project | Self::Branch | Self::Model | Self::Usage => "Status bar",
        }
    }

    fn flag(self, prefs: &mut Reading) -> &mut bool {
        match self {
            Self::Elapsed => &mut prefs.stats.elapsed,
            Self::Input => &mut prefs.stats.input,
            Self::Output => &mut prefs.stats.output,
            Self::Cache => &mut prefs.stats.cache,
            Self::Cost => &mut prefs.stats.cost,
            Self::Project => &mut prefs.fields.project,
            Self::Branch => &mut prefs.fields.branch,
            Self::Model => &mut prefs.fields.model,
            Self::Usage => &mut prefs.fields.usage,
            Self::Density | Self::Time => unreachable!(),
        }
    }

    fn value(self, mut prefs: Reading) -> &'static str {
        match self {
            Self::Density => prefs.density.label(),
            Self::Time => prefs.timestamps.label(),
            _ if *self.flag(&mut prefs) => "On",
            _ => "Off",
        }
    }

    fn reset(self, prefs: &mut Reading) {
        let mut defaults = Reading::default();
        match self {
            Self::Density => prefs.density = defaults.density,
            Self::Time => prefs.timestamps = defaults.timestamps,
            _ => *self.flag(prefs) = *self.flag(&mut defaults),
        }
    }

    fn change(self, prefs: &mut Reading) {
        match self {
            Self::Density => prefs.density = prefs.density.next(),
            Self::Time => prefs.timestamps = prefs.timestamps.next(),
            _ => {
                let v = self.flag(prefs);
                *v = !*v;
            }
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct Editor {
    draft: Reading,
    cursor: usize,
    page: Cell<usize>,
    pub(super) error: Option<String>,
}

pub(super) fn shortcuts(width: u16) -> &'static str {
    if width >= 78 {
        "↑/↓ move · Space Change · x Reset · d Defaults · Enter Save · Esc Cancel"
    } else if width >= 64 {
        "Space Change · x Reset · d Defaults · Enter Save · Esc Cancel"
    } else if width >= 38 {
        "Space Change · x Reset · d Defaults\nEnter Save · Esc Cancel"
    } else {
        "Space Change\nx Reset · d Defaults\nEnter Save · Esc Cancel"
    }
}

impl Editor {
    pub(super) fn new(draft: Reading) -> Self {
        Self {
            draft,
            cursor: 0,
            page: Cell::new(1),
            error: None,
        }
    }
    pub(super) fn select(&mut self, index: usize) {
        self.cursor = index.min(FIELDS.len() - 1);
    }
    pub(super) fn move_cursor(&mut self, delta: isize) {
        self.select(self.cursor.saturating_add_signed(delta));
    }
    pub(super) fn key(&mut self, key: KeyEvent) -> SettingsAction {
        if key.kind == KeyEventKind::Release {
            return SettingsAction::None;
        }
        match key.code {
            KeyCode::Up => self.move_cursor(-1),
            KeyCode::Down => self.move_cursor(1),
            KeyCode::PageUp => self.move_cursor(-(self.page.get() as isize)),
            KeyCode::PageDown => self.move_cursor(self.page.get() as isize),
            KeyCode::Home => self.select(0),
            KeyCode::End => self.select(FIELDS.len() - 1),
            _ if key.kind != KeyEventKind::Press => {}
            KeyCode::Char(' ') => {
                FIELDS[self.cursor].change(&mut self.draft);
                self.error = None;
            }
            KeyCode::Char('x') => {
                FIELDS[self.cursor].reset(&mut self.draft);
                self.error = None;
            }
            KeyCode::Char('d') => {
                self.draft = Reading::default();
                self.error = None;
            }
            KeyCode::Enter => return SettingsAction::Reading(self.draft),
            KeyCode::Esc => return SettingsAction::Close,
            _ => {}
        }
        SettingsAction::None
    }

    pub(super) fn draw(
        &self,
        f: &mut Frame,
        area: Rect,
        screen: &Screen,
        config_backed: bool,
    ) -> Option<Hit> {
        let t = screen.theme;
        let keys = shortcuts(area.width);
        ui::surface(f, area, t, ui::Role::Base);
        let layout = ui::Collection::draw(
            f,
            area,
            t,
            ui::ListSpec {
                title: "Reading",
                meta: Row::Reading.scope(config_backed),
                filter: false,
                preview: if area.height >= 18 { 6 } else { 4 },
                footer: keys.lines().count() as u16,
            },
        );
        let choices = ui::Choices::new(layout.list, self.cursor, FIELDS.len(), FIELDS.len());
        self.page.set(choices.shown.max(1));
        let mut group = "";
        for (index, field) in FIELDS
            .iter()
            .enumerate()
            .skip(choices.first)
            .take(choices.shown)
        {
            let r = choices.row(index);
            let active = index == self.cursor;
            let (style, dim) = draw_focus(f, r, t, active, true);
            let value = value_x(r.width);
            cell(
                f,
                r,
                LABEL_X,
                value - LABEL_X - 1,
                field.label(),
                if active { style } else { dim },
            );
            cell(f, r, value, r.width, field.value(self.draft), style);
            if group != field.group() && r.width >= 42 {
                group = field.group();
                cell(f, r, 29, r.width, group, dim);
            }
        }
        let mut detail = layout.detail;
        // In a stacked layout use both vertical margins of the six-row
        // preview so even Normal + stats + status fits at 80x24.
        if !layout.split && area.height >= 18 && detail.height == 4 {
            detail.y -= 1;
            detail.height += 2;
        }
        self.preview(f, detail, screen);
        for (index, line) in keys
            .lines()
            .take(usize::from(layout.footer.height))
            .enumerate()
        {
            ui::draw_shortcuts(f, single_row(layout.footer, index), t, line);
        }
        Some(Hit::choices(choices, layout.footer, None))
    }

    fn preview(&self, f: &mut Frame, area: Rect, screen: &Screen) {
        let t = screen.theme;
        let dim = Style::default().fg(t.dim);
        let sep = t.separator();
        let p = self.draft;
        let (ask, answer) = match p.timestamps {
            Timestamps::Off => ("", ""),
            Timestamps::Brief => ("14:32 ", ""),
            Timestamps::Full => ("2026-01-02 14:32 ", "2026-01-02 14:33 "),
        };
        let mut lines = vec![match &self.error {
            Some(error) => Line::styled(error.clone(), Style::default().fg(t.warn)),
            None => Line::styled(
                format!("Preview{sep}sample conversation"),
                t.heading_style(),
            ),
        }];
        let field = FIELDS[self.cursor];
        let layout = matches!(field, Field::Density | Field::Time);
        if area.height >= 5 || layout {
            lines.push(Line::styled(
                format!("{ask}{} Sync status?", t.glyphs.prompt),
                t.key_style(),
            ));
            if p.density == Density::Normal && area.height >= 4 {
                lines.push(Line::default());
            }
            lines.push(Line::styled(format!("{answer}Up to date."), t.body()));
        }
        let stats = [
            (p.stats.elapsed, "0.4s"),
            (p.stats.input, if t.ascii() { "in 3.1k" } else { "↑3.1k" }),
            (p.stats.output, if t.ascii() { "out 36" } else { "↓36" }),
            (p.stats.cache, "cache 2.3k"),
            (p.stats.cost, "$0.01"),
        ];
        let status = [
            (true, screen.mode.as_str()),
            (p.fields.project, "demo"),
            (p.fields.branch, "main"),
            (p.fields.model, "model"),
            (p.fields.usage, "42%"),
        ];
        for items in [stats, status] {
            let fields: Vec<_> = items
                .into_iter()
                .filter_map(|(show, value)| show.then_some(value))
                .collect();
            if !fields.is_empty() {
                lines.push(Line::styled(fields.join(sep), dim));
            }
        }
        if area.height >= 11 {
            lines.push(Line::default());
            lines.push(Line::styled(field.group(), t.heading_style()));
            let note = match field {
                Field::Density => "Compact keeps less space between messages.",
                Field::Time => "Brief marks turns. Full dates each message.",
                Field::Elapsed | Field::Input | Field::Output | Field::Cache | Field::Cost => {
                    "Show available values below the answer."
                }
                _ => "Permission and warning messages stay visible.",
            };
            lines.extend(
                wrap_identifier(note, usize::from(area.width).max(1), 3)
                    .into_iter()
                    .map(|part| Line::styled(part, t.body())),
            );
        }
        f.render_widget(Paragraph::new(lines), area);
    }
}
