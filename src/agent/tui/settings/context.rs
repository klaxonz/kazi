//! Staged edits. Use the same validation and effective budget as the agent.
use super::super::{overlay::Overlay, SessionState};
use super::*;
use crate::config::compaction::{self, Method, Mode, Policy};

impl Screen {
    pub(in crate::agent::tui) fn edit_context(&mut self, sess: &SessionState) {
        let route = self.active_model_id();
        if let Some(Overlay::Settings(panel)) = &mut self.overlay {
            panel.feedback = None;
            panel.context = Some(Box::new(Editor::new(sess, route, self.max_context)));
            self.overlay_hit.set(None);
        }
    }

    pub(in crate::agent::tui) fn save_context(&mut self, sess: &mut SessionState) -> bool {
        let route = self.active_model_id();
        let Some(Overlay::Settings(panel)) = &mut self.overlay else {
            return false;
        };
        let Some(editor) = &mut panel.context else {
            return false;
        };
        if editor.exact && route != editor.route {
            editor.error = Some("Active model changed. Reopen settings.".into());
            return false;
        }
        if let Err(error) = editor.save(sess) {
            editor.error = Some(error);
            return false;
        }
        let label = if panel.config_backed {
            "Context saved"
        } else {
            "Context applied for this session"
        };
        let inherited = editor.exact
            && editor.reset
            && editor
                .route
                .as_ref()
                .is_some_and(|key| sess.cfg.compaction.routes.contains_key(key));
        let scope = if inherited {
            "Current (base)"
        } else {
            editor.scope()
        };
        panel.feedback = Some(format!("{label} · {scope}"));
        panel.context = None;
        self.overlay_hit.set(None);
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    Enabled,
    Mode,
    Trigger,
    Target,
    Recent,
    Continue,
    Prepare,
    Idle,
    Delay,
    Minimum,
    Methods,
    Timeout,
}
const FIELDS: [Field; 12] = [
    Field::Enabled,
    Field::Mode,
    Field::Trigger,
    Field::Target,
    Field::Recent,
    Field::Continue,
    Field::Prepare,
    Field::Idle,
    Field::Delay,
    Field::Minimum,
    Field::Methods,
    Field::Timeout,
];
const METHODS: [&[Method]; 4] = [
    &[Method::Summary],
    &[Method::Structured],
    &[Method::Summary, Method::Structured],
    &[Method::Structured, Method::Summary],
];

impl Field {
    fn label(self) -> &'static str {
        match self {
            Self::Enabled => "Auto-compact",
            Self::Mode => "Mode",
            Self::Trigger => "Trigger",
            Self::Target => "Target",
            Self::Recent => "Keep recent",
            Self::Continue => "Auto-continue",
            Self::Prepare => "Prepare",
            Self::Idle => "Idle",
            Self::Delay => "Idle seconds",
            Self::Minimum => "Idle minimum",
            Self::Methods => "Methods",
            Self::Timeout => "Timeout",
        }
    }

    fn hint(self, policy: &Policy) -> &'static str {
        match self {
            Self::Enabled => "Off still allows /compact [force].",
            Self::Mode | Self::Trigger if policy.mode == Mode::Auto => {
                "Headroom 10% (min 8192, max 20%)."
            }
            Self::Mode if policy.mode == Mode::Tokens => "Fixed counts across models.",
            Self::Mode => "Percent of the input budget.",
            Self::Trigger => "Compact at or above this usage.",
            Self::Target => "Must be below the trigger.",
            Self::Recent => "Keep recent text unchanged.",
            Self::Continue => "Resume the task after a summary.",
            Self::Prepare => "Prepare near the trigger.",
            Self::Idle => "Compact while waiting for input.",
            Self::Delay => "Wait after the last activity.",
            Self::Minimum => "Usage needed for idle compaction.",
            Self::Methods => "Try methods in order, once each.",
            Self::Timeout => "Time limit per attempt.",
        }
    }

    fn number(self, p: &mut Policy) -> Option<&mut u64> {
        match self {
            Self::Trigger if p.mode != Mode::Auto => Some(&mut p.trigger),
            Self::Target => Some(&mut p.target),
            Self::Recent => Some(&mut p.keep_recent),
            Self::Delay => Some(&mut p.idle_seconds),
            Self::Minimum => Some(&mut p.idle_min_tokens),
            Self::Timeout => Some(&mut p.timeout_seconds),
            _ => None,
        }
    }

    fn value(self, p: &Policy) -> String {
        let toggle = |on| if on { "On".into() } else { "Off".into() };
        let unit = if p.mode == Mode::Tokens {
            " tokens"
        } else {
            "%"
        };
        match self {
            Self::Enabled => toggle(p.enabled),
            Self::Mode => format!("{:?}", p.mode),
            Self::Trigger if p.mode == Mode::Auto => "Calculated".into(),
            Self::Trigger => format!("{}{unit}", p.trigger),
            Self::Target => format!("{}{unit}", p.target),
            Self::Recent => format!("{} tokens", p.keep_recent),
            Self::Continue => toggle(p.auto_continue),
            Self::Prepare => toggle(p.prepare),
            Self::Idle => toggle(p.idle),
            Self::Delay => p.idle_seconds.to_string(),
            Self::Minimum => format!("{} tokens", p.idle_min_tokens),
            Self::Methods => p
                .methods
                .iter()
                .map(|m| format!("{m:?}"))
                .collect::<Vec<_>>()
                .join(" > "),
            Self::Timeout => format!("{} s", p.timeout_seconds),
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct Editor {
    route: Option<String>,
    inherited: String,
    fallback: Result<Policy, String>,
    base_exact: bool,
    global: Policy,
    current: Policy,
    exact: bool,
    draft: Policy,
    reset: bool,
    cursor: usize,
    input: Option<String>,
    pub(super) error: Option<String>,
    budget: Cell<u64>,
    page: Cell<usize>,
}

impl Editor {
    fn new(sess: &SessionState, route: Option<String>, budget: u64) -> Self {
        let settings = &sess.cfg.compaction;
        let key = route.as_deref().unwrap_or_default();
        let selected = settings.resolve(key, budget);
        let mut inherited = settings.clone();
        inherited.routes.remove(key);
        // Removing an exact override from a profile can reveal the same
        // key in the base file. Preview that value before touching disk.
        let base = match sess.config_file.as_deref() {
            Some(path)
                if selected.source == key
                    && crate::config::model_settings::active_path(path) != path =>
            {
                crate::config::load_profiled(Some(path), None)
                    .map(|(mut cfg, _)| cfg.compaction.routes.remove(key))
                    .map_err(|_| "Cannot preview reset. Check the base config.".to_string())
            }
            _ => Ok(None),
        };
        let base_exact = matches!(base, Ok(Some(_)));
        let fallback = base.map(|p| p.unwrap_or_else(|| inherited.resolve(key, budget).policy));
        Self {
            route,
            fallback,
            base_exact,
            inherited: selected.source,
            current: selected.policy,
            global: settings.default.clone(),
            exact: false,
            draft: settings.default.clone(),
            reset: false,
            cursor: 0,
            input: None,
            error: None,
            budget: Cell::new(budget),
            page: Cell::new(1),
        }
    }

    fn scope(&self) -> &'static str {
        if self.exact {
            "Current"
        } else {
            "Global"
        }
    }

    fn save(&self, sess: &mut SessionState) -> Result<(), String> {
        self.draft.validate()?;
        let route = self.route.as_deref().filter(|_| self.exact);
        let value = (!self.reset || !self.exact).then_some(&self.draft);
        if let Some(path) = &sess.config_file {
            compaction::save(path, route, value)?;
            if value.is_none() && crate::config::model_settings::active_path(path) != path.as_path()
            {
                let (cfg, _) = crate::config::load(Some(path))
                    .map_err(|_| "Override removed. Check config before reloading.".to_owned())?;
                sess.cfg.compaction = cfg.compaction;
                return Ok(());
            }
        }
        let settings = &mut sess.cfg.compaction;
        match route {
            Some(key) if self.reset => {
                settings.routes.remove(key);
            }
            Some(key) => {
                settings.routes.insert(key.to_owned(), self.draft.clone());
            }
            None => settings.default = self.draft.clone(),
        }
        Ok(())
    }

    pub(super) fn select(&mut self, index: usize) {
        if self.input.is_none() && index < FIELDS.len() {
            self.cursor = index;
            self.error = None;
        }
    }

    pub(super) fn move_cursor(&mut self, delta: isize) {
        self.select(
            self.cursor
                .saturating_add_signed(delta)
                .min(FIELDS.len() - 1),
        );
    }

    pub(super) fn key(&mut self, key: KeyEvent) -> SettingsAction {
        let field = FIELDS[self.cursor];
        let press = key.kind == KeyEventKind::Press;
        self.error = None;
        if let Some(input) = &mut self.input {
            match key.code {
                KeyCode::Char(c) if c.is_ascii_digit() => input.push(c),
                KeyCode::Backspace => {
                    input.pop();
                }
                KeyCode::Esc => self.input = None,
                KeyCode::Enter if press => {
                    if let Ok(n) = input.parse() {
                        *field.number(&mut self.draft).expect("numeric field") = n;
                        self.input = None;
                        self.reset = false;
                    } else {
                        self.error = Some("Enter a valid whole number".into());
                    }
                }
                _ => {}
            }
            return SettingsAction::None;
        }
        match key.code {
            KeyCode::Up => self.move_cursor(-1),
            KeyCode::Down => self.move_cursor(1),
            KeyCode::PageUp => self.move_cursor(-(self.page.get() as isize)),
            KeyCode::PageDown => self.move_cursor(self.page.get() as isize),
            KeyCode::Home => self.select(0),
            KeyCode::End => self.select(FIELDS.len() - 1),
            _ if !press => {}
            KeyCode::Esc => return SettingsAction::Close,
            KeyCode::Tab => {
                let original = if self.exact {
                    &self.current
                } else {
                    &self.global
                };
                if self.route.is_none() {
                    self.error = Some("No active model".into());
                } else if self.reset || &self.draft != original {
                    self.error =
                        Some("Save with F6 or cancel with Esc before switching scope".into());
                } else {
                    self.exact = !self.exact;
                    self.draft = if self.exact {
                        self.current.clone()
                    } else {
                        self.global.clone()
                    };
                }
            }
            KeyCode::F(6) => return SettingsAction::SaveContext,
            KeyCode::F(7) => {
                self.draft = if self.exact {
                    match &self.fallback {
                        Ok(policy) => policy.clone(),
                        Err(error) => {
                            self.error = Some(error.clone());
                            return SettingsAction::None;
                        }
                    }
                } else {
                    Policy::default()
                };
                self.reset = true;
            }
            KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right => {
                self.change(field, key.code == KeyCode::Left)
            }
            _ => {}
        }
        SettingsAction::None
    }

    fn change(&mut self, field: Field, reverse: bool) {
        let p = &mut self.draft;
        if field.number(p).is_some() {
            self.input = Some(String::new());
            return;
        }
        let step = |i: usize, n: usize| (i + if reverse { n - 1 } else { 1 }) % n;
        match field {
            Field::Enabled => p.enabled = !p.enabled,
            Field::Continue => p.auto_continue = !p.auto_continue,
            Field::Prepare => p.prepare = !p.prepare,
            Field::Idle => p.idle = !p.idle,
            Field::Mode => {
                let modes = [Mode::Auto, Mode::Percent, Mode::Tokens];
                let i = modes.iter().position(|m| *m == p.mode).unwrap();
                let next = modes[step(i, modes.len())];
                let budget = self.budget.get().max(1);
                if next == Mode::Tokens {
                    let resolved = p.resolve(budget);
                    p.trigger = resolved.trigger;
                    p.target = resolved.target;
                } else if p.mode == Mode::Tokens {
                    let percent =
                        |n: u64| (u128::from(n) * 100 / u128::from(budget)).min(99) as u64;
                    p.trigger = percent(p.trigger).max(2);
                    p.target = percent(p.target).clamp(
                        1,
                        if next == Mode::Auto {
                            79
                        } else {
                            p.trigger - 1
                        },
                    );
                }
                p.mode = next;
            }
            Field::Methods => {
                let i = METHODS
                    .iter()
                    .position(|v| *v == p.methods)
                    .unwrap_or_default();
                p.methods = METHODS[step(i, METHODS.len())].to_vec();
            }
            Field::Trigger => return,
            _ => unreachable!("numeric field"),
        }
        self.reset = false;
    }

    pub(super) fn shortcuts(&self, width: u16, expanded: bool) -> &'static str {
        if self.input.is_some() {
            if expanded {
                "Enter apply · Esc cancel\nBackspace erase a digit"
            } else {
                "Enter apply · Esc cancel"
            }
        } else if width >= 56 {
            if expanded {
                "Enter edit · Tab scope · F6 save · F7 reset · Esc back\n↑/↓ move · PgUp/PgDn page · Left/Right change"
            } else {
                "Enter edit · Tab scope · F6 save · F7 reset · Esc back"
            }
        } else if expanded {
            "Enter edit · Tab scope\nF6 save · F7 reset · Esc back\n↑/↓ move · PgUp/PgDn page"
        } else {
            "Enter edit · Tab scope\nF6 save · F7 reset · Esc back"
        }
    }

    pub(super) fn draw(&self, f: &mut Frame, area: Rect, screen: &Screen) -> Option<Hit> {
        let theme = screen.theme;
        self.budget.set(screen.max_context);
        ui::surface(f, area, theme, ui::Role::Base);
        let keys = self.shortcuts(area.width, screen.menu_keys);
        let layout = ui::Collection::draw(
            f,
            area,
            theme,
            ui::ListSpec {
                title: "Context management",
                meta: self.scope(),
                filter: false,
                preview: if area.height >= 20 { 6 } else { 4 },
                footer: keys.lines().count() as u16,
            },
        );
        let list = layout.list;
        let range = window(
            FIELDS.len(),
            usize::from(list.height),
            self.cursor..self.cursor + 1,
        );
        self.page.set(range.len().max(1));
        let mut policy = self.draft.clone();
        if let Some(n) = self.input.as_ref().and_then(|s| s.parse().ok()) {
            *FIELDS[self.cursor]
                .number(&mut policy)
                .expect("numeric field") = n;
        }
        for (offset, index) in range.clone().enumerate() {
            let field = FIELDS[index];
            let r = single_row(list, offset);
            let active = index == self.cursor;
            let (style, dim) = draw_focus(f, r, theme, active, true);
            let value = if let Some(input) = self.input.as_ref().filter(|_| active) {
                format!("{input}_")
            } else {
                field.value(&policy)
            };
            cell(
                f,
                r,
                LABEL_X,
                VALUE_X - LABEL_X - 1,
                field.label(),
                if active { style } else { dim },
            );
            cell(f, r, VALUE_X, r.width, &value, style);
        }
        let mut lines = Vec::new();
        let detail = layout.detail;
        let mut add = |text: &str, style: Style| {
            for part in wrap_identifier(text, usize::from(detail.width).max(1), 3) {
                lines.push(Line::styled(part, style));
            }
        };
        let dim = Style::default().fg(theme.dim);
        let warn = Style::default().fg(theme.warn);
        let budget = screen.max_context;
        let resolved = policy.resolve(budget);
        let invalid = policy.validate().err();
        if let Some(error) = self.error.as_ref().or(invalid.as_ref()) {
            add(error, warn);
        } else {
            add(
                &format!("Trigger {} · Target {}", resolved.trigger, resolved.target),
                theme.heading_style(),
            );
            if self.reset {
                add(
                    if self.exact && self.base_exact {
                        "Inherit base model on save"
                    } else if self.exact {
                        "Remove override on save"
                    } else {
                        "Restore defaults on save"
                    },
                    warn,
                );
            }
            if let Some(message) = resolved.warning {
                add(&message, warn);
            }
        }
        if self.exact {
            if let Some(route) = &self.route {
                add(&super::super::theme::sanitize_terminal(route), theme.body());
            }
        } else if self.inherited != "global" {
            add("Overridden for current model", warn);
        }
        add(&format!("Input budget {budget} tokens"), dim);
        add(FIELDS[self.cursor].hint(&policy), theme.body());
        if layout.split && self.exact && !self.reset {
            add(&format!("Based on {}", self.inherited), dim);
        }
        f.render_widget(Paragraph::new(lines), detail);
        for (index, line) in keys
            .lines()
            .take(usize::from(layout.footer.height))
            .enumerate()
        {
            ui::draw_shortcuts(f, single_row(layout.footer, index), theme, line);
        }
        Some(Hit {
            area: list,
            start: range.start,
            shown: range.len(),
            step: 1,
            feedback: None,
            footer: layout.footer,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resetting_a_route_restores_the_prefix_without_touching_global() {
        let mut sess = SessionState {
            cfg: Default::default(),
            provider: None,
            model: None,
            session_name: "session".into(),
            config_file: None,
            jobs: None,
        };
        let route = "p/vendor/m";
        sess.cfg.compaction.routes.insert(
            "p/vendor/*".into(),
            Policy {
                target: 55,
                ..Default::default()
            },
        );
        let mut editor = Editor::new(&sess, Some(route.to_owned()), 100_000);
        let press = |e: &mut Editor, code| e.key(KeyEvent::new(code, KeyModifiers::NONE));
        press(&mut editor, KeyCode::Tab);
        press(&mut editor, KeyCode::Down);
        press(&mut editor, KeyCode::Right);
        assert_eq!(editor.draft.mode, Mode::Tokens);
        assert_eq!(
            (editor.draft.trigger, editor.draft.target),
            (80_000, 55_000)
        );
        press(&mut editor, KeyCode::Tab);
        assert!(editor.exact && editor.error.is_some());
        editor.save(&mut sess).unwrap();
        assert_eq!(sess.cfg.compaction.routes[route], editor.draft);
        let mut editor = Editor::new(&sess, Some(route.to_owned()), 100_000);
        press(&mut editor, KeyCode::Tab);
        press(&mut editor, KeyCode::F(7));
        assert_eq!(editor.draft.target, 55);
        assert!(sess.cfg.compaction.routes.contains_key(route));
        editor.save(&mut sess).unwrap();
        assert!(!sess.cfg.compaction.routes.contains_key(route));
        assert_eq!(sess.cfg.compaction.resolve(route, 100_000).target, 55_000);
        assert_eq!(sess.cfg.compaction.default, Policy::default());
    }
}
