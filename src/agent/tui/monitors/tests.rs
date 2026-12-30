use std::time::Duration;

use ratatui::{
    backend::TestBackend,
    crossterm::event::{KeyEvent, KeyModifiers, MouseEvent},
    Terminal,
};
use unicode_width::UnicodeWidthStr;

use super::*;
use crate::agent::tui::{tests::frame_rows, Theme};

fn draw(panel: &Panel, width: u16, height: u16) -> Vec<String> {
    let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
    term.draw(|f| panel.draw(f, Theme::default())).unwrap();
    frame_rows(&term)
}

fn key(panel: &mut Panel, code: K) -> Action {
    panel.event(&Event::Key(code.into()))
}

fn click(panel: &mut Panel, rows: &[String], label: &str) -> Action {
    let (y, line) = rows
        .iter()
        .enumerate()
        .rev()
        .find(|(_, r)| r.contains(label))
        .unwrap_or_else(|| panic!("Missing {label} in {rows:?}"));
    let x = line[..line.find(label).unwrap()].width();
    panel.event(&Event::Mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        row: y as u16,
        column: x as u16,
        modifiers: KeyModifiers::NONE,
    }))
}

fn snapshot(id: u64, state: &str) -> Snapshot {
    Snapshot {
        id,
        state: state.into(),
        spec: Spec {
            source: Source::Log("日志/app.log".into(), "error".into()),
            interval: Duration::from_secs(2),
            lifetime: Duration::from_secs(3600),
            limit: 120,
        },
        count: 1,
        latest: "one alert".into(),
        next: "in 2s".into(),
        reason: if state == "Stopped" { "cancelled" } else { "" }.into(),
        history: vec!["First event".into()],
    }
}

#[test]
fn review_before_start_and_never_repeat() {
    let mut panel = Panel::open("C:/项目一", "first", "loop", "5m ci --count 9", vec![]);
    draw(&panel, 20, 6);
    assert!(matches!(key(&mut panel, K::Char('y')), Action::Stay));
    let rows = draw(&panel, 80, 24);
    let page = rows.join("\n");
    for label in [
        "Start loop?",
        "C:/项目一",
        "first",
        "5m",
        "9 checks or 1h",
        "Read-only network",
        "gh run list --branch",
        "gh run view",
        "No model calls",
        "Stops on terminal exit",
        "y Start",
        "Esc Cancel",
    ] {
        assert!(page.contains(label), "{label}: {page}");
    }
    let mut repeat = KeyEvent::from(K::Char('y'));
    repeat.kind = KeyEventKind::Repeat;
    assert!(matches!(panel.event(&Event::Key(repeat)), Action::Stay));
    assert!(matches!(key(&mut panel, K::Enter), Action::Stay));
    assert!(matches!(
        panel.event(&Event::Paste("y".into())),
        Action::Stay
    ));
    assert!(matches!(
        click(&mut panel, &rows, "y Start"),
        Action::Start(Spec {
            source: Source::Ci,
            ..
        })
    ));
    assert!(matches!(key(&mut panel, K::Char('y')), Action::Stay));
    panel.fail("permission denied".into());
    assert!(draw(&panel, 80, 24)
        .join("\n")
        .contains("permission denied"));
    assert!(matches!(key(&mut panel, K::Esc), Action::Close));
}

#[test]
fn controls_keep_the_displayed_check_id_across_refresh() {
    let mut panel = Panel::open("A", "test", "watch", "app.log", vec![]);
    panel.started(2);
    panel.refresh(vec![snapshot(1, "Paused"), snapshot(2, "Running")]);
    let rows = draw(&panel, 120, 34);
    panel.refresh(vec![snapshot(2, "Running"), snapshot(1, "Paused")]);
    assert!(matches!(
        click(&mut panel, &rows, "p Pause"),
        Action::Control(2, Control::Pause)
    ));
    let rows = draw(&panel, 120, 34);
    click(&mut panel, &rows, "#1 Paused");
    assert!(matches!(click(&mut panel, &rows, "c Cancel"), Action::Stay));
    let rows = draw(&panel, 40, 16);
    assert!(matches!(
        click(&mut panel, &rows, "r Resume"),
        Action::Control(1, Control::Resume)
    ));
    panel.refresh(vec![snapshot(2, "Running"), snapshot(1, "Running")]);
    draw(&panel, 40, 16);
    key(&mut panel, K::Char('c'));
    let rows = draw(&panel, 40, 16);
    assert!(rows.join("\n").contains("Cancel check #1?"));
    panel.refresh(vec![snapshot(2, "Running"), snapshot(1, "Stopped")]);
    assert!(matches!(
        click(&mut panel, &rows, "y Confirm"),
        Action::Stay
    ));
    let page = draw(&panel, 80, 24).join("\n");
    for expected in [
        "Latest",
        "Next",
        "Count",
        "Reason",
        "cancelled",
        "History",
        "First event",
    ] {
        assert!(page.contains(expected), "{expected}: {page}");
    }
    assert!(!page.contains("c Cancel"));
    key(&mut panel, K::Up);
    draw(&panel, 40, 16);
    key(&mut panel, K::Char('c'));
    assert!(matches!(key(&mut panel, K::Char('y')), Action::Stay));
    draw(&panel, 40, 16);
    assert!(matches!(
        key(&mut panel, K::Char('y')),
        Action::Control(2, Control::Cancel)
    ));
}

#[test]
fn missing_id_and_bad_syntax_never_target_another_check() {
    for (verb, args) in [("jobs", "checks 77"), ("loop", "4d ci")] {
        let mut panel = Panel::open("A", "B", verb, args, vec![snapshot(1, "Running")]);
        let page = draw(&panel, 80, 24).join("\n");
        assert!(!page.contains("p Pause"), "{page}");
        for c in ['p', 'r', 'c', 'y'] {
            assert!(matches!(key(&mut panel, K::Char(c)), Action::Stay));
        }
    }
}

#[test]
fn narrow_pages_scroll_to_final_limit_and_oldest_entry() {
    let mut panel = Panel::open(
        "项目",
        "B",
        "watch",
        "log logs/app.log --match 'error here'",
        vec![],
    );
    let rows = draw(&panel, 40, 16);
    assert!(rows.join("\n").contains("error here"));
    click(&mut panel, &rows, "PgDn");
    assert!(draw(&panel, 40, 16).join("\n").contains("terminal exit"));
    let mut entry = snapshot(4, "Stopped");
    entry.history.extend((0..30).map(|i| format!("change {i}")));
    let mut panel = Panel::open("A", "B", "jobs", "checks 4", vec![entry]);
    draw(&panel, 40, 16);
    key(&mut panel, K::End);
    assert!(draw(&panel, 40, 16).join("\n").contains("First event"));
}
