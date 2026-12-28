//! Export only local fixture data. No filesystem access in the interactive demo.
use kazi_ui_preview::dock::session;
use kazi_ui_preview::{
    dock, draw_with_layout, kit::*, native::Preview, theme, ConversationLayout, CATALOG, SIZES,
};
use ratatui::crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind, KeyModifiers,
    MouseButton, MouseEventKind,
};
use ratatui::{
    buffer::Buffer,
    style::{Color, Modifier},
};
use serde_json::{json, Value};
use std::io::{self, Write};

fn index(c: Color) -> u8 {
    match c {
        Color::Indexed(n) => n,
        _ => 0,
    }
}
fn rows(b: &Buffer, range: std::ops::Range<u16>) -> Vec<Vec<Value>> {
    let mut rows = vec![];
    for y in range {
        let mut row = vec![];
        let mut x = 0;
        while x < b.area.width {
            let cell = &b[(x, y)];
            let mut text = String::new();
            let start = x;
            // The browser needs an exact start cell on either side of a font
            // change. A single scaled run of ASCII and CJK drifts off-grid.
            let cell_width = cols(cell.symbol()).max(1);
            while x < b.area.width
                && b[(x, y)].style() == cell.style()
                && cols(b[(x, y)].symbol()).max(1) == cell_width
            {
                let symbol = b[(x, y)].symbol();
                text.push_str(symbol);
                x += cell_width;
            }
            let flags = u8::from(cell.modifier.contains(Modifier::BOLD))
                + 2 * u8::from(cell.modifier.contains(Modifier::UNDERLINED));
            row.push(json!([
                text,
                x - start,
                index(cell.fg),
                index(cell.bg),
                flags
            ]));
        }
        rows.push(row);
    }
    rows
}
fn regions(items: &[Target]) -> Vec<Value> {
    items
        .iter()
        .map(|t| {
            let a = t.area;
            json!([a.x, a.y, a.width, a.height, t.action])
        })
        .collect()
}
/// Width and monochrome fallback determine the status row. Export each
/// combination once so the browser can reuse it for every turn and height.
fn choices() -> Value {
    let mut variants = serde_json::Map::new();
    for (w, h) in SIZES {
        for ascii in [false, true] {
            let mut s = kazi_ui_preview::draw("long", w, h, ascii);
            for model in 0..session::MODELS.len() {
                for mode in 0..session::MODES.len() {
                    let r = session::Choice { model, mode }.paint(&mut s).unwrap();
                    let line = rows(&s.grid, r.y..r.bottom()).pop().unwrap();
                    let hits = s
                        .hits
                        .iter()
                        .filter(|h| h.area.intersects(r))
                        .map(|h| json!([h.area.x, h.area.width, h.action]))
                        .collect::<Vec<_>>();
                    variants.insert(
                        format!("{w}/{}/{model}/{mode}", u8::from(ascii)),
                        json!([line, hits]),
                    );
                }
            }
        }
    }
    json!({"variants":variants,"modes":session::MODES,"models":session::MODELS})
}

fn export() -> io::Result<()> {
    let mut out = io::BufWriter::new(io::stdout().lock());
    let mut catalog = Vec::new();
    for line in CATALOG.lines() {
        let fields: Vec<_> = line.split('\t').collect();
        assert_eq!(fields.len(), 4, "{line}");
        catalog.push(fields);
    }
    writeln!(
        out,
        "{}",
        json!({"sizes":SIZES,"portrait":kazi_ui_preview::PORTRAIT,"catalog":catalog,"names":theme::NAMES,"themes":theme::THEMES,"roles":theme::ROLES,
            "layouts": ConversationLayout::ALL.map(ConversationLayout::name), "presets": session::PRESETS, "dials":session::DIALS, "choices":choices()})
    )?;
    for &ascii in &[false, true] {
        for (w, h) in SIZES.into_iter().chain(kazi_ui_preview::PORTRAIT) {
            let portrait = !SIZES.contains(&(w, h));
            for item in &catalog {
                let id = item[0];
                let conversation = id == "long" || item[1] == "~long";
                for layout in ConversationLayout::ALL
                    .into_iter()
                    .chain([ConversationLayout::WorkTests])
                {
                    let mut key = if layout == ConversationLayout::Plain {
                        id.to_string()
                    } else if conversation {
                        format!("{id}~{}", layout.name())
                    } else {
                        continue;
                    };
                    if portrait {
                        key.push_str(&format!("@{h}"));
                    }
                    let mut s =
                        std::panic::catch_unwind(|| draw_with_layout(id, w, h, ascii, layout))
                            .unwrap_or_else(|_| panic!("failed {key} / {w}x{h}, ASCII {ascii}"));
                    let grid = rows(&s.grid, 0..h);
                    let hits = regions(&s.hits);
                    let keys = s.keys.clone();
                    let mut panels = serde_json::Map::new();
                    for name in dock::panels(&s) {
                        let range = dock::show(&mut s, name).unwrap();
                        panels.insert(
                            name.to_owned(),
                            json!([range.start, rows(&s.grid, range), regions(&s.hits), s.keys]),
                        );
                    }
                    writeln!(
                        out,
                        "{}",
                        json!([
                            format!("{key}/{w}/{}", u8::from(ascii)),
                            grid,
                            hits,
                            regions(&s.parts),
                            keys,
                            panels
                        ])
                    )?;
                }
            }
        }
    }
    Ok(())
}

fn demo(terminal: &mut ratatui::DefaultTerminal, start: &str) -> io::Result<()> {
    let catalog: Vec<_> = CATALOG
        .lines()
        .map(|l| {
            let mut fields = l.split('\t');
            let id = fields.next().unwrap();
            let group = fields.next().unwrap();
            (id, group.strip_prefix('~').unwrap_or(id))
        })
        .collect();
    let pages: Vec<_> = catalog
        .iter()
        .filter(|(id, parent)| id == parent)
        .map(|t| t.0)
        .collect();
    let lookup = |id: &str| catalog.iter().find(|t| t.0 == id).copied();
    let mut scene = lookup(start).unwrap_or(catalog[0]);
    let mut theme = 0;
    let mut layout = 0;
    let mut second_file = false;
    let mut panel = "";
    let mut preset = 0;
    let mut choice = session::Choice::default();
    let plain = std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty());
    let mut stack = vec![];
    loop {
        let size = terminal.size()?;
        let (w, h) = (size.width, size.height);
        if w < SIZES[0].0 || h < SIZES[0].1 {
            terminal
                .draw(|f| f.render_widget("Preview needs 60 x 20. Press q to exit.", f.area()))?;
            if let Event::Key(k) = event::read()? {
                if k.code == KeyCode::Char('q') {
                    break;
                }
            }
            continue;
        }
        let mut look = ConversationLayout::ALL[layout];
        if look == ConversationLayout::Work && second_file {
            look = ConversationLayout::WorkTests;
        }
        let mut s = draw_with_layout(scene.0, w, h, plain || theme == 4, look);
        choice.paint(&mut s);
        session::apply_preset(&mut s, preset);
        let panels = dock::panels(&s);
        if panels.contains(&panel) {
            dock::show(&mut s, panel);
        } else {
            panel = "";
        }
        terminal.draw(|f| f.render_widget(Preview { sheet: &s, theme }, f.area()))?;
        let action = match event::read()? {
            Event::Key(k) if k.kind == KeyEventKind::Press => {
                let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
                let name = match k.code {
                    KeyCode::Char('q') => break,
                    KeyCode::Char('c') if ctrl && scene.0 != "exit_draft" => break,
                    KeyCode::F(6) if scene.1 == "long" => {
                        panel = "";
                        layout = (layout + 1) % ConversationLayout::ALL.len();
                        continue;
                    }
                    KeyCode::Left | KeyCode::Right
                        if !s.keys.iter().any(|(key, _)| key == "Left") =>
                    {
                        panel = "";
                        let i = pages.iter().position(|&p| p == scene.1).unwrap();
                        let delta = if k.code == KeyCode::Left {
                            pages.len() - 1
                        } else {
                            1
                        };
                        scene = lookup(pages[(i + delta) % pages.len()]).unwrap();
                        stack.clear();
                        continue;
                    }
                    KeyCode::Char(c) if ctrl => format!("Ctrl+{}", c.to_ascii_uppercase()),
                    KeyCode::BackTab => "Shift+Tab".into(),
                    KeyCode::End if ctrl => "Ctrl+End".into(),
                    KeyCode::Up if k.modifiers.contains(KeyModifiers::ALT) => "Alt+Up".into(),
                    KeyCode::Char(' ') => "Space".into(),
                    KeyCode::Char(c) => c.to_string(),
                    KeyCode::F(n) => format!("F{n}"),
                    other => format!("{other:?}"),
                };
                s.keys
                    .iter()
                    .find(|(key, _)| key == &name)
                    .map(|(_, a)| a.as_str())
            }
            Event::Mouse(m) if m.kind == MouseEventKind::Down(MouseButton::Left) => s
                .hits
                .iter()
                .find(|t| t.area.contains((m.column, m.row).into()))
                .map(|t| t.action.as_str()),
            Event::Mouse(m) if scene.1 == "long" => {
                let key = match m.kind {
                    MouseEventKind::ScrollUp => "Up",
                    MouseEventKind::ScrollDown => "Down",
                    _ => continue,
                };
                s.keys
                    .iter()
                    .find(|(k, _)| k == key)
                    .map(|(_, action)| action.as_str())
            }
            _ => continue,
        };
        match action {
            Some(session::EFFORT) => preset = (preset + 1) % session::PRESETS.len(),
            Some(session::OPEN_MODEL) => panel = session::MODELS[choice.model],
            Some(session::OPEN_MODE) => panel = session::MODES[choice.mode],
            Some(session::APPLY) => {
                choice.commit(panel);
                panel = "";
            }
            Some(dock::CANCEL) => panel = "",
            Some(key) if panels.contains(&key) => {
                panel = if panel == key {
                    ""
                } else {
                    panels.iter().copied().find(|name| *name == key).unwrap()
                };
            }
            Some("@theme") => theme = (theme + 1) % theme::NAMES.len(),
            Some("@fixture") => second_file = false,
            Some("@tests") => second_file = true,
            Some("@back") => {
                panel = "";
                let previous = stack.pop().unwrap_or(catalog[0]);
                scene = if scene.0 == "queue_added" && previous.1 == "progress" {
                    lookup(&format!("added_{}", previous.0)).unwrap_or(previous)
                } else {
                    previous
                };
            }
            Some(id) => {
                if let Some(to) = lookup(id) {
                    panel = "";
                    if to.1 != scene.1 {
                        stack.push(scene);
                    }
                    scene = to;
                }
            }
            None => {}
        }
    }
    Ok(())
}
fn main() -> io::Result<()> {
    let start = std::env::args().nth(1).unwrap_or_else(|| "idle".to_owned());
    if start == "--export" {
        return export();
    }
    let mut terminal = ratatui::init();
    let mouse = ratatui::crossterm::execute!(io::stdout(), EnableMouseCapture).is_ok();
    let result = demo(&mut terminal, &start);
    if mouse {
        let _ = ratatui::crossterm::execute!(io::stdout(), DisableMouseCapture);
    }
    ratatui::restore();
    result
}
