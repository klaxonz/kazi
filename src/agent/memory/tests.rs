use std::fs;
use std::path::PathBuf;

use super::storage::Store;
use super::*;

#[test]
fn scope_and_turn_precedence_is_the_same_in_the_list_and_request() {
    let mut global = draft("配色 = global-blue", "/remember");
    global.scope = Scope::Global;
    let mut local = draft("这个项目的 UI 修改要沿用现有主题配色", "Natural request");
    assert_eq!(local.topic, "ui.palette");
    let length = draft("format = concise", "/remember");
    let entries = vec![global.clone(), length.clone(), local.clone()];
    assert_eq!(status(&entries, &global, ""), "Project wins");
    let context = prompt(&entries, "");
    assert!(context.contains(&local.text));
    assert!(!context.contains("global-blue"));
    for turn in [
        "本次更换 UI 配色",
        "这次配色用红色",
        "this time, use a dark palette",
        "ui.palette = gray",
    ] {
        assert_eq!(status(&entries, &local, turn), "This turn", "{turn}");
        let context = prompt(&entries, turn);
        assert!(context.contains(&length.text));
        assert!(!context.contains(&local.text) && !context.contains(&global.text));
    }
    assert!(prompt(&entries, "这次只看文档").contains(&local.text));
    assert!(prompt(&entries, "本次忽略所有偏好").is_empty());
    let mut turn = Turn {
        entries: entries.clone(),
        ..Default::default()
    };
    turn.amend("调整按钮");
    assert!(turn.prompt.contains(&local.text));
    turn.amend("这次配色改为黑白");
    assert!(!turn.prompt.contains(&local.text));
    assert!(turn.prompt.contains(&length.text));
    local.enabled = false;
    let entries = [local.clone(), global.clone()];
    assert_eq!(status(&entries, &local, ""), "Disabled");
    assert!(prompt(&entries, "").contains(&global.text));
    local.enabled = true;
    local.expires = Some("2000-02-29".into());
    let entries = [local.clone(), global.clone()];
    assert_eq!(status(&entries, &local, ""), "Expired");
    assert!(prompt(&entries, "").contains(&global.text));
}

#[test]
fn duplicate_keys_are_proposals_and_unrelated_preferences_remain_independent() {
    let a = draft("language = Chinese", "/remember");
    let b = draft("Language = English", "/remember");
    let c = draft("Keep important examples", "/remember");
    let d = draft("Keep a changelog", "/remember");
    let entries = vec![a.clone(), c.clone()];
    assert_eq!(duplicate(&entries, &b), Some(&a));
    assert!(duplicate(&entries, &d).is_none());
    assert!(draft("Answer in Markdown", "test").topic.is_empty());
    let short = draft("ui = compact", "test");
    assert_eq!(status(&[], &short, "This time build locally"), "Active");
    assert_eq!(status(&[], &short, "This time UI = large"), "This turn");
    assert_eq!(
        duplicate(&entries, &draft("Keep   important examples", "request")),
        Some(&c)
    );
    assert_eq!(
        prompt(&entries, "This time language = French")
            .matches(&a.text)
            .count(),
        0
    );
    assert_eq!(
        prompt(&[a.clone(), a.clone()], "next")
            .matches(&a.text)
            .count(),
        1
    );
    assert!(prompt(&[], "next").is_empty());
    assert_eq!(expiry("1970-01-01"), Some(0));
    assert_eq!(expiry("1970-01-02"), Some(1));
    for invalid in [
        "0000-01-01",
        "1900-02-29",
        "2026-13-01",
        "2026-01-00",
        "2026-2-2",
        "2025-02-29",
    ] {
        assert!(expiry(invalid).is_none(), "{invalid}");
    }
}

struct Projects {
    home: PathBuf,
    state: PathBuf,
    a: PathBuf,
    b: PathBuf,
}

impl Projects {
    fn new(name: &str) -> Self {
        let home = crate::agent::tests::scratch().join(format!("private-{name}"));
        let a = home.join("one/kazi");
        let b = home.join("two/kazi");
        let state = home.join("state");
        fs::create_dir_all(a.join("src/nested")).unwrap();
        fs::create_dir(a.join(".git")).unwrap();
        fs::create_dir_all(&b).unwrap();
        fs::write(a.join("AGENTS.md"), "untouched").unwrap();
        Self { home, state, a, b }
    }
}

impl Drop for Projects {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.home);
    }
}

#[test]
fn private_changes_are_atomic_scoped_and_require_the_previously_reviewed_record() {
    let p = Projects::new("scope");
    let a = Store::at(&p.a.join("src/nested"), &p.state).unwrap();
    let b = Store::at(&p.b, &p.state).unwrap();
    assert!(a.load().unwrap().is_empty());
    assert!(!p.state.exists());
    let first = draft("language = English", "request");
    a.change(None, Some(first.clone())).unwrap();
    assert_eq!(
        Store::at(&p.a, &p.state).unwrap().load().unwrap(),
        std::slice::from_ref(&first)
    );
    assert!(b.load().unwrap().is_empty());
    assert!(b.change(Some(&first), None).is_err());
    assert!(b.change(None, Some(first.clone())).is_err());
    let mut edit = draft("language = Chinese", "/remember");
    assert!(a.change(None, Some(edit.clone())).is_err());
    edit.id = first.id;
    edit.scope = Scope::Global;
    a.change(Some(&first), Some(edit.clone())).unwrap();
    assert!(a.change(Some(&first), None).is_err());
    assert_eq!(b.load().unwrap(), [edit.clone()]);
    let mut disabled = edit.clone();
    disabled.enabled = false;
    b.change(Some(&edit), Some(disabled.clone())).unwrap();
    assert!(a.change(Some(&edit), Some(first)).is_err());
    assert_eq!(a.load().unwrap(), [disabled.clone()]);
    assert!(prompt(&a.load().unwrap(), "").is_empty());
    a.change(Some(&disabled), None).unwrap();
    assert!(b.load().unwrap().is_empty());
    assert_eq!(
        fs::read_to_string(p.a.join("AGENTS.md")).unwrap(),
        "untouched"
    );
}

#[test]
fn corrupt_private_files_and_project_paths_are_never_overwritten() {
    let p = Projects::new("unsafe");
    let entry = draft("theme = blue", "test");
    let unsafe_path = p.a.join(".kazi/state");
    let store = Store::at(&p.a.join("src"), &unsafe_path).unwrap();
    assert!(store.change(None, Some(entry.clone())).is_err());
    assert!(!p.a.join(".kazi").exists());
    fs::create_dir_all(unsafe_path.join("personal")).unwrap();
    fs::write(
        unsafe_path.join("personal/memory.json"),
        r#"{"version":1,"entries":[]}"#,
    )
    .unwrap();
    assert!(store.load().is_err());
    let store = Store::at(&p.a, &p.state).unwrap();
    fs::create_dir_all(p.state.join("personal")).unwrap();
    let path = p.state.join("personal/memory.json");
    for invalid in ["{", r#"{"version":9,"entries":[]}"#] {
        fs::write(&path, invalid).unwrap();
        assert!(store.load().is_err());
        assert!(store.change(None, Some(entry.clone())).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), invalid);
    }
    #[cfg(unix)]
    {
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(p.a.join("AGENTS.md"), &path).unwrap();
        assert!(store.change(None, Some(entry)).is_err());
        assert_eq!(
            fs::read_to_string(p.a.join("AGENTS.md")).unwrap(),
            "untouched"
        );
    }
}

#[test]
fn parallel_sessions_preserve_unrelated_edits_and_only_one_competing_update_wins() {
    let p = Projects::new("race");
    let a = Store::at(&p.a, &p.state).unwrap();
    let old = draft("theme = blue", "test");
    a.change(None, Some(old.clone())).unwrap();
    std::thread::scope(|scope| {
        let jobs: Vec<_> = (0..4)
            .map(|n| {
                let store = &a;
                let previous = &old;
                scope.spawn(move || {
                    let own = draft(&format!("item{n} = value"), "test");
                    store.change(None, Some(own)).unwrap();
                    let mut edited = previous.clone();
                    edited.text = format!("theme = changed{n}");
                    store.change(Some(previous), Some(edited)).is_ok()
                })
            })
            .collect();
        assert_eq!(
            jobs.into_iter()
                .map(|j| j.join().unwrap())
                .filter(|won| *won)
                .count(),
            1
        );
    });
    assert_eq!(a.load().unwrap().len(), 5);
}
