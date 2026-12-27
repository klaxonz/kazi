//! Export only local fixture data. No filesystem access in the interactive demo.
use kazi_ui_preview::{draw, kit::*, native::Preview, theme, CATALOG, SIZES};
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
fn rows(b: &Buffer) -> Vec<Vec<Value>> {
    let mut rows = vec![];
    for y in 0..b.area.height {
        let mut row = vec![];
        let mut x = 0;
        while x < b.area.width {
            let cell = &b[(x, y)];
            let mut text = String::new();
            let start = x;
            while x < b.area.width && b[(x, y)].style() == cell.style() {
                let symbol = b[(x, y)].symbol();
                text.push_str(symbol);
                x += cols(symbol).max(1);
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
        json!({"sizes":SIZES,"catalog":catalog,"names":theme::NAMES,"themes":theme::THEMES,"roles":theme::ROLES})
    )?;
    for &ascii in &[false, true] {
        for (w, h) in SIZES {
            for item in &catalog {
                let id = item[0];
                let s = std::panic::catch_unwind(|| draw(id, w, h, ascii))
                    .unwrap_or_else(|_| panic!("failed {id} / {w}x{h}, ASCII {ascii}"));
                writeln!(
                    out,
                    "{}",
                    json!([
                        format!("{id}/{w}/{}", u8::from(ascii)),
                        rows(&s.grid),
                        regions(&s.hits),
                        regions(&s.parts),
                        s.keys
                    ])
                )?;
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
    let plain = std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty());
    let mut stack = vec![];
    loop {
        let size = terminal.size()?;
        let Some(&(w, h)) = SIZES
            .iter()
            .rev()
            .find(|&&(w, h)| w <= size.width && h <= size.height)
        else {
            terminal
                .draw(|f| f.render_widget("Preview needs 60 x 20. Press q to exit.", f.area()))?;
            if let Event::Key(k) = event::read()? {
                if k.code == KeyCode::Char('q') {
                    break;
                }
            }
            continue;
        };
        let s = draw(scene.0, w, h, plain || theme == 4);
        terminal.draw(|f| f.render_widget(Preview { sheet: &s, theme }, f.area()))?;
        let action = match event::read()? {
            Event::Key(k) if k.kind == KeyEventKind::Press => {
                let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
                let name = match k.code {
                    KeyCode::Char('q') => break,
                    KeyCode::Char('c') if ctrl && scene.0 != "exit_draft" => break,
                    KeyCode::Left | KeyCode::Right => {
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
            Event::Mouse(m) if m.kind == MouseEventKind::Down(MouseButton::Left) => {
                let Some(x) = m.column.checked_sub((size.width - w) / 2) else {
                    continue;
                };
                let Some(y) = m.row.checked_sub((size.height - h) / 2) else {
                    continue;
                };
                s.hits
                    .iter()
                    .find(|t| t.area.contains((x, y).into()))
                    .map(|t| t.action.as_str())
            }
            _ => continue,
        };
        match action {
            Some("@theme") => theme = (theme + 1) % theme::NAMES.len(),
            Some("@back") => scene = stack.pop().unwrap_or(catalog[0]),
            Some(id) => {
                if let Some(to) = lookup(id) {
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
