use super::*;
use crate::agent::tui::tests::{screen_text, test_screen};
use std::{fs, path::PathBuf};

fn config(text: &str) -> Config {
    toml::from_str(text).unwrap()
}
fn from(text: &str) -> Keymap {
    Keymap::from_config(&config(text))
}

#[test]
fn bindings_are_scoped_and_reader_actions_translate_only_once() {
    let map = from(
        "[ui.keys]\n'chat.sessions'='alt+r'\n'reader.search'='ALT+R'\n'reader.next_hit'='Ctrl+F'",
    );
    assert_eq!(map.warning(), None);
    let alt = KeyEvent::new(K::Char('r'), M::ALT);
    assert_eq!(map.key_for("chat.sessions"), Some(alt));
    assert_eq!(map.chat(alt), Some(Action::Sessions));
    assert_eq!(map.chat(KeyEvent::new(K::Char('r'), M::CONTROL)), None);
    assert_eq!(map.command("/resume"), Some("Alt+R"));
    assert_eq!(map.command("/sessions"), Some("Alt+R"));
    assert_eq!(map.command("/model"), Some("Ctrl+T"));
    assert_eq!(
        map.reader(alt),
        Some(KeyEvent::new(K::Char('f'), M::CONTROL))
    );
    assert_eq!(
        map.reader(KeyEvent::new(K::Char('f'), M::CONTROL)),
        Some(KeyEvent::new(K::F(3), M::NONE))
    );
    assert_eq!(map.reader(KeyEvent::new(K::F(3), M::NONE)), None);
    assert_eq!(
        map.reader(KeyEvent::new(K::F(3), M::SHIFT)),
        Some(KeyEvent::new(K::F(3), M::SHIFT))
    );
    assert_eq!(
        map.remap("reader", "Ctrl+F find · F3/Shift+F3 next"),
        "Alt+R find · Ctrl+F/Shift+F3 next"
    );
    assert_eq!(
        map.remap("chat", "查找 Ctrl+F / Ctrl+R · Ctrl+Return"),
        "查找 Ctrl+F / Alt+R · Ctrl+Return"
    );
}

#[test]
fn swapped_shortcuts_in_one_file_stay_distinct_even_in_concatenated_hints() {
    let map = from("[ui.keys.chat]\nsettings='F10'\nprepend='F2'");
    assert!(map.warning().is_none());
    assert_eq!(
        map.chat(KeyEvent::new(K::F(10), M::NONE)),
        Some(Action::Settings)
    );
    assert_eq!(map.remap("chat", "F2/F10 · F20 · F1"), "F10/F2 · F20 · F1");
}

#[test]
fn protected_controls_aliases_and_invalid_keys_leave_the_default_map_intact() {
    for name in [
        "Enter",
        "Esc",
        "Tab",
        "Ctrl+C",
        "Ctrl+A",
        "Ctrl+E",
        "Ctrl+D",
        "Ctrl+X",
        "Ctrl+I",
        "Ctrl+H",
        "Ctrl+M",
        "Ctrl+J",
        "Ctrl+[",
        "Ctrl+Shift+R",
        "Ctrl+Alt+F",
        "Alt+Up",
        "Alt+P",
        "Alt+M",
        "Alt+X",
        "Alt+Left",
        "F1",
        "F11",
        "Shift+F11",
        "F13",
        "x",
        "中文",
        "Ctrl+F",
        "Ctrl+",
        "",
    ] {
        let map = from(&format!(
            "[ui.keys]\n'chat.sessions'='{name}'\n'chat.tasks'='Alt+T'"
        ));
        assert!(
            map.warning().is_some_and(|s| s.contains("/keys reset")),
            "{name}"
        );
        assert_eq!(map.label("chat.sessions"), "Ctrl+R");
        assert_eq!(map.label("chat.tasks"), "F5");
        assert_eq!(
            map.chat(KeyEvent::new(K::Char('r'), M::ALT | M::CONTROL)),
            None
        );
    }
    for raw in [
        "[ui]\nkeys = false",
        "[ui.keys]\n'chat.search'=7",
        "[ui.keys]\n'unknown.action'='Alt+F'",
        "[ui.keys]\n'chat.dashboard'='Alt+D'",
    ] {
        let cfg = config(&format!("[agent]\nmax_rounds=9\n{raw}"));
        assert_eq!(cfg.agent.max_rounds, Some(9));
        assert!(Keymap::from_config(&cfg).warning().is_some());
    }
}

fn path(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("kazi-keys-{name}-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir.join("config.toml")
}
fn session(path: PathBuf) -> SessionState {
    SessionState {
        cfg: Config::default(),
        provider: None,
        model: None,
        session_name: "sess".into(),
        config_file: Some(path),
        jobs: None,
    }
}

#[test]
fn set_restart_switch_conflict_and_reset_use_one_persisted_map() {
    let path = path("persist");
    fs::write(&path, "# keep\r\n[ui]\r\ntheme='nord' # keep this too\r\n").unwrap();
    let mut sess = session(path.clone());
    let mut screen = test_screen();
    screen.keys_command("set chat.sessions Alt+R", &mut sess);
    let source = fs::read_to_string(&path).unwrap();
    assert!(source.contains("theme='nord' # keep this too\r\n"));
    assert!(source.contains("[ui.keys]"));
    assert!(screen_text(&screen).contains("Key saved · chat.sessions · Alt+R"));
    screen.keys_command("set chat.search alt+r", &mut sess);
    let warning = screen_text(&screen);
    assert!(
        warning.contains("Conflict")
            && warning.contains("chat.search")
            && warning.contains("chat.sessions"),
        "{warning}"
    );
    screen.keys_command("set chat.sessions Ctrl+C", &mut sess);
    assert!(screen_text(&screen).contains("Reserved"));
    assert_eq!(fs::read_to_string(&path).unwrap(), source);
    let mut other = test_screen();
    let mut second = session(path.clone());
    other.reload_keymap(&mut second);
    assert_eq!(other.keymap.label("chat.sessions"), "Alt+R");
    other.keys_command("set reader.search Alt+R", &mut second);
    screen.keys_command("reset chat.sessions", &mut sess);
    assert_eq!(screen.keymap.label("reader.search"), "Alt+R");
    assert_eq!(screen.keymap.label("chat.sessions"), "Ctrl+R");
    other.reload_keymap(&mut second);
    assert_eq!(other.keymap.label("chat.sessions"), "Ctrl+R");
    screen.keys_command("reset", &mut sess);
    let cfg = crate::config::load(Some(&path)).unwrap().0;
    assert_eq!(Keymap::from_config(&cfg).label("reader.search"), "Ctrl+F");
    assert_eq!(cfg.ui.theme.as_deref(), Some("nord"));
    let _ = fs::remove_file(path);
}

#[test]
fn malformed_binding_table_can_be_reset_and_io_failure_never_claims_success() {
    let path = path("invalid");
    fs::write(&path, "[ui]\nkeys=42\n").unwrap();
    let mut sess = session(path.clone());
    let mut screen = test_screen();
    screen.reload_keymap(&mut sess);
    assert!(screen_text(&screen).contains("Invalid [ui.keys]"));
    screen.keys_command("reset", &mut sess);
    assert!(screen.keymap.warning().is_none());
    fs::remove_file(&path).unwrap();
    screen.keys_command("set chat.sessions Alt+R", &mut sess);
    assert_eq!(screen.keymap.label("chat.sessions"), "Ctrl+R");
    let output = screen_text(&screen);
    assert!(output.contains("shortcuts unchanged") && !output.contains("Key saved"));
}

#[test]
fn profile_binding_sets_can_be_reset_without_mutating_the_base() {
    let base = path("profile");
    let profile = base.parent().unwrap().join("profiles/work.toml");
    fs::create_dir_all(profile.parent().unwrap()).unwrap();
    let original = "[ui]\ntheme='light'\n[ui.keys]\n'chat.sessions'='Alt+R'\n";
    fs::write(&base, original).unwrap();
    fs::write(&profile, "# work\n").unwrap();
    let read = || {
        Keymap::from_config(
            &crate::config::load_profiled(Some(&base), Some("work"))
                .unwrap()
                .0,
        )
    };
    assert_eq!(read().label("chat.sessions"), "Alt+R");
    model_settings::save(&profile, model_settings::Choice::Keys(&Overrides::new())).unwrap();
    assert_eq!(read().label("chat.sessions"), "Ctrl+R");
    assert_eq!(fs::read_to_string(&base).unwrap(), original);
    assert!(fs::read_to_string(&profile).unwrap().contains("# work"));
    let _ = fs::remove_file(profile);
    let _ = fs::remove_file(base);
}
