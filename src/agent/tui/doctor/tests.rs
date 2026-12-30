use super::*;
use ratatui::{backend::TestBackend, Terminal};

fn key(code: KeyCode, mods: M) -> Event {
    Event::Key(KeyEvent::new(code, mods))
}
fn map(s: &str) -> Keymap {
    Keymap::from_config(&toml::from_str(s).unwrap())
}

#[test]
fn input_is_quarantined_and_the_report_only_uses_safe_categories() {
    let t = Theme::default();
    let m = map("[ui.keys]\n'chat.sessions'='Alt+R'\n'reader.search'='Alt+R'");
    let mut panel = Panel::new(&m, t);
    panel.open(View::Input);
    for event in [
        key(KeyCode::Char('r'), M::ALT),
        key(KeyCode::Enter, M::NONE),
        key(KeyCode::Char('j'), M::CONTROL),
        key(KeyCode::Char('c'), M::CONTROL),
        key(KeyCode::F(11), M::NONE),
        key(KeyCode::Right, M::ALT),
        key(KeyCode::Char('隐'), M::NONE),
        key(KeyCode::Char('密'), M::NONE),
        key(KeyCode::Backspace, M::NONE),
        Event::Paste("sk-sample-key\r\nC:\\private\\file".into()),
    ] {
        assert!(!panel.event(event, &m, t));
        assert!(panel.view == View::Input);
    }
    let log = panel.events.join("\n");
    for part in [
        "Alt+R",
        "chat.sessions",
        "reader.search",
        "Ctrl+J",
        "New line",
        "Ctrl+C",
        "chat.dashboard",
        "Paste",
        "2 lines",
        "Backspace",
    ] {
        assert!(log.contains(part), "{log}");
    }
    assert!(!panel.event(key(KeyCode::Esc, M::NONE), &m, t));
    panel.open(View::Preview);
    assert!(panel.report.contains("CJK") && panel.report.contains("Multiline paste"));
    assert!(!panel.report.contains("Ctrl+C"));
    for raw in ["sk-sample", "private", "隐", "密"] {
        assert!(!log.contains(raw) && !panel.report.contains(raw));
    }
    assert!(!panel.preview_shown.get());
    let mut term = Terminal::new(TestBackend::new(40, 16)).unwrap();
    term.draw(|f| panel.draw(f, f.area(), t)).unwrap();
    assert!(panel.preview_shown.get());
    assert!(!panel.event(key(KeyCode::Esc, M::NONE), &m, t));
    assert!(!panel.event(key(KeyCode::Char('r'), M::NONE), &m, t));
    assert!(panel.report.is_empty() && panel.events.is_empty() && panel.seen.is_empty());
    assert!(panel.event(key(KeyCode::Esc, M::NONE), &m, t));
}

#[test]
fn conflicts_are_diagnosed_without_echoing_untrusted_config_values() {
    let m = map("[ui.keys]\n'chat.sessions'='Ctrl+F'");
    let mut p = Panel::new(&m, Theme::default());
    p.open(View::Preview);
    assert!(
        p.report.contains("Conflict")
            && p.report.contains("chat.search")
            && p.report.contains("/keys reset")
    );
    for cfg in [
        "[ui.keys]\n'chat.sessions'='my-secret-value'",
        "[ui.keys]\n'my-secret-value'='Ctrl+F'",
    ] {
        let mut panel = Panel::new(&map(cfg), Theme::default());
        panel.open(View::Preview);
        assert!(panel.report.contains("Limited"));
        assert!(!panel.report.contains("my-secret-value"));
    }
}

#[test]
fn copy_requires_a_visible_preview_and_only_sends_the_reviewed_text() {
    let t = Theme::default();
    let m = Keymap::default();
    let mut p = Panel::new(&m, t);
    let c = KeyCode::Char('c');
    let no_copy = |_: &str| panic!("unexpected clipboard operation");
    assert!(!p.apply(c, &m, t, no_copy));
    p.open(View::Preview);
    assert!(!p.apply(c, &m, t, no_copy));
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|f| p.draw(f, f.area(), t)).unwrap();
    let mut received = None;
    p.apply(c, &m, t, |text| {
        received = Some(text.to_owned());
        Ok("test".into())
    });
    assert_eq!(received.as_ref(), Some(&p.report));
    assert!(p.notice.contains("Report sent"));
    p.apply(c, &m, t, |_| {
        Err("Private path or arbitrary system error".into())
    });
    assert!(!p.notice.contains("Private"));
    assert!(p.notice.contains("Shift+drag"));
    p.open(View::Input);
    assert!(!p.event(key(c, M::NONE), &m, t));
    assert!(p.view == View::Input && p.notice.is_empty());
}
