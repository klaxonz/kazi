use kazi_ui_preview::dock::session;
use kazi_ui_preview::{
    dock, draw, draw_with_layout,
    kit::{cols, fit, Role, Sheet},
    native::Preview,
    theme::{self, THEMES},
    ConversationLayout, CATALOG, PORTRAIT, SIZES,
};
use ratatui::{
    backend::TestBackend,
    style::{Color, Modifier},
    Terminal,
};
use std::{collections::HashSet, path::PathBuf};

fn scenes() -> Vec<(&'static str, &'static str)> {
    CATALOG
        .lines()
        .map(|line| {
            let v: Vec<_> = line.split('\t').collect();
            assert_eq!(v.len(), 4);
            assert!(v.iter().all(|s| !s.is_empty()));
            (v[0], v[1])
        })
        .collect()
}
fn action(id: &str, key: &str) -> Option<String> {
    draw(id, 120, 34, false)
        .keys
        .into_iter()
        .find(|t| t.0 == key)
        .map(|t| t.1)
}
fn luminance(v: u32) -> f64 {
    let channel = |shift: u32| {
        let c = f64::from((v >> shift) & 255) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
}

#[test]
fn all_production_snapshots_are_represented() {
    let catalog = scenes();
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../tui");
    let mut count = 0;
    for file in path.read_dir().unwrap() {
        let name = file.unwrap().file_name();
        let filename = name.to_str().unwrap();
        if let Some(id) = filename.strip_suffix("-60x20.txt") {
            assert!(
                catalog
                    .iter()
                    .any(|&(s, group)| s == id && !group.starts_with('~')),
                "Missing {id}"
            );
            count += 1;
        }
    }
    // Untracked production snapshots may not be present in a fresh clone.
    assert!(count > 0);
    println!("Checked {count} current reference scenes.");
}

#[test]
fn all_frames_are_well_formed_and_legible() {
    let catalog = scenes();
    let ids: HashSet<_> = catalog.iter().map(|v| v.0).collect();
    assert_eq!(ids.len(), catalog.len());
    let mut pairs = HashSet::new();
    let mut components = HashSet::new();
    let mut destinations = HashSet::new();
    let mut frames = 0;
    for &(id, group) in &catalog {
        if let Some(page) = group.strip_prefix('~') {
            assert!(ids.contains(page));
        }
        for (w, h) in SIZES.into_iter().chain(PORTRAIT) {
            for ascii in [false, true] {
                let s = draw(id, w, h, ascii);
                frames += 1;
                let mut covered = HashSet::new();
                for t in &s.hits {
                    for x in t.area.x..t.area.right() {
                        for y in t.area.y..t.area.bottom() {
                            assert!(
                                covered.insert((x, y)),
                                "ambiguous click {id} {w}x{h} at {x},{y}"
                            );
                        }
                    }
                }
                for t in &s.parts {
                    assert!(!t.area.is_empty());
                    components.insert(t.action.clone());
                }
                for target in s
                    .hits
                    .iter()
                    .map(|t| &t.action)
                    .chain(s.keys.iter().map(|t| &t.1))
                {
                    assert!(
                        ids.contains(target.as_str())
                            || matches!(
                                target.as_str(),
                                "@back"
                                    | "@theme"
                                    | session::EFFORT
                                    | session::OPEN_MODEL
                                    | session::OPEN_MODE
                                    | session::APPLY
                            )
                            || dock::panels(&s).contains(&target.as_str()),
                        "unknown action {target} from {id}"
                    );
                    destinations.insert(target.to_owned());
                }
                for c in s
                    .grid
                    .content
                    .iter()
                    .filter(|c| !c.symbol().trim().is_empty())
                {
                    let (Color::Indexed(f), Color::Indexed(b)) = (c.fg, c.bg) else {
                        panic!("no token {id} {}", c.symbol())
                    };
                    if ascii {
                        assert!(c.symbol().chars().all(|ch|ch.is_ascii()||matches!(ch,'\u{3000}'..='\u{303f}'|'\u{4e00}'..='\u{9fff}'|'\u{ff00}'..='\u{ffef}')),"{id} unsupported ASCII symbol {}",c.symbol());
                    }
                    if f != Role::Rule as u8 && f < Role::ArtLow as u8 {
                        pairs.insert((f as usize, b as usize));
                    }
                }
                for row in s.grid.content.chunks_exact(w as usize) {
                    let mut x = 0;
                    while x < row.len() {
                        x += usize::from(cols(row[x].symbol()).max(1));
                    }
                    assert_eq!(x, row.len(), "{id}: split wide cell");
                }
            }
        }
    }
    for (id, group) in &catalog {
        if group.starts_with('~') {
            assert!(destinations.contains(*id), "unreachable: {id}");
        }
    }
    let mut min: f64 = 100.;
    for theme in THEMES {
        for &(f, b) in &pairs {
            let x = luminance(theme[f]);
            let y = luminance(theme[b]);
            let ratio = (x.max(y) + 0.05) / (x.min(y) + 0.05);
            min = min.min(ratio);
            assert!(ratio >= 4.5, "low contrast {f}/{b}: {ratio}");
        }
    }
    println!("{frames} frames, {} components, {} foreground/background pairs, lowest text contrast {min:.3}", components.len(),pairs.len());
}

#[test]
fn no_implicit_approval_and_no_stale_scope() {
    for (id, deny, once, reason) in [
        ("approval", "denied", "progress", "reason"),
        ("risk", "risk_declined", "published", "risk_reason"),
    ] {
        assert_eq!(action(id, "Enter"), None);
        for k in ["n", "Esc"] {
            assert_eq!(action(id, k).as_deref(), Some(deny));
        }
        assert_eq!(action(id, "y").as_deref(), Some(once));
        assert_eq!(action(id, "r").as_deref(), Some(reason));
        assert_eq!(action(reason, "Esc").as_deref(), Some(id));
        let mut node = id.to_string();
        for target in [once, once, deny, reason] {
            node = action(&node, "Down").unwrap();
            assert_eq!(action(&node, "Enter").as_deref(), Some(target));
        }
    }
    for id in ["conflict", "review_none", "none_two", "undo", "exit_draft"] {
        assert_eq!(action(id, "Enter"), None);
    }
    assert_eq!(
        action("review_changes", "Space").as_deref(),
        Some("review_other")
    );
    assert_eq!(
        action("review_other", "Enter").as_deref(),
        Some("saved_second")
    );
    assert_eq!(
        action("review_one", "Enter").as_deref(),
        Some("saved_first")
    );
    assert_eq!(action("conflict", "o").as_deref(), Some("saved_first"));
    assert_eq!(action("diff_two", "n").as_deref(), Some("diff_plain_two"));
    assert_eq!(action("diff_plain_two", "n").as_deref(), Some("diff_two"));
}

#[test]
fn rendering_to_ratatui_preserves_styles_and_anchor_positions() {
    for (w, h) in SIZES {
        let mut term = Terminal::new(TestBackend::new(w + 6, h + 4)).unwrap();
        for (i, _) in THEMES.iter().enumerate() {
            for id in [
                "idle",
                "progress",
                "reading",
                "long",
                "approval",
                "diff",
                "session_switch",
            ] {
                let s = draw(id, w, h, i == 4);
                term.draw(|f| {
                    f.render_widget(
                        Preview {
                            sheet: &s,
                            theme: i,
                        },
                        f.area(),
                    )
                })
                .unwrap();
                let buf = term.backend().buffer();
                for y in 0..h {
                    let mut x = 0;
                    while x < w {
                        let expected = &s.grid[(x, y)];
                        let actual = &buf[(x + 3, y + 2)];
                        assert_eq!(actual.symbol(), expected.symbol(), "{id} @ {x},{y}");
                        if let Color::Indexed(c) = expected.fg {
                            assert_eq!(actual.fg, theme::resolve(c, i));
                        }
                        if let Color::Indexed(c) = expected.bg {
                            assert_eq!(actual.bg, theme::resolve(c, i));
                        }
                        assert_eq!(actual.modifier, expected.modifier);
                        x += cols(expected.symbol()).max(1);
                    }
                }
            }
        }
    }
}

#[test]
fn cell_width_and_breakpoints() {
    assert_eq!(fit("保留文件", 5, false), "保留…");
    assert_eq!(fit("foo", 0, true), "");
    assert_eq!(fit("保留", 2, true), ".");
    let mut s = Sheet::new(60, 20, false);
    s.bar(0, 0, 60, 40000, 50000, Role::Focus);
    s.bar(0, 1, 60, 350, 0, Role::Focus);
    for (w, h) in [
        (109, 34),
        (110, 34),
        (115, 34),
        (116, 34),
        (139, 40),
        (140, 40),
        (270, 72),
    ] {
        let progress = draw("progress", w, h, false);
        assert!(!progress.parts.iter().any(|t| t.action == "WorkspaceRail"));
        for name in ["PlanLine", "QueueLine"] {
            assert!(progress.parts.iter().any(|p| p.action == name));
        }
        let sidebar = draw("sidebar", w, h, false);
        assert_eq!(
            sidebar.parts.iter().any(|t| t.action == "WorkspaceRail"),
            w >= 116
        );
        for (frame, other) in [(&progress, "sidebar"), (&sidebar, "progress")] {
            assert_eq!(
                frame
                    .keys
                    .iter()
                    .any(|(k, to)| k == "Ctrl+B" && to == other),
                w >= 116
            );
        }
        let review = draw("review_changes", w, h, false);
        let area = |name: &str| review.parts.iter().find(|t| t.action == name).unwrap().area;
        assert_eq!(area("FileList").y == area("Patch").y, w >= 110);
        let text = review
            .grid
            .content
            .iter()
            .map(|c| c.symbol())
            .collect::<String>();
        assert_eq!(text.contains("Proposed"), w >= 140);
    }
}

fn lines(sheet: &Sheet) -> Vec<String> {
    sheet
        .grid
        .content
        .chunks_exact(sheet.area().width as usize)
        .map(|row| {
            // A wide glyph occupies two cells. Only its first cell has text.
            let mut x = 0;
            let mut text = String::new();
            while x < row.len() {
                text.push_str(row[x].symbol());
                x += usize::from(cols(row[x].symbol()).max(1));
            }
            text
        })
        .collect()
}

#[test]
fn review_scope_and_decision_targets_follow_visible_content() {
    for (w, h) in SIZES {
        for ascii in [false, true] {
            for (id, scope, delta, state, submit) in [
                ("review_changes", 2, "+5", "Included", Some("approval")),
                ("review_other", 1, "+2", "Excluded", Some("saved_second")),
                ("review_one", 1, "+3", "Excluded", Some("saved_first")),
                ("one_first", 1, "+3", "Included", Some("saved_first")),
                ("other_two", 1, "+2", "Included", Some("saved_second")),
                ("none_two", 0, "", "Excluded", None),
                ("review_none", 0, "", "Excluded", None),
            ] {
                let sheet = draw(id, w, h, ascii);
                let rows = lines(&sheet);
                let summary = rows.iter().find(|v| v.contains("of 2 selected")).unwrap();
                assert!(summary.contains(&format!("{scope} of 2 selected")));
                if scope == 0 {
                    assert!(!summary.contains('+'));
                    assert!(!rows.iter().any(|v| v.contains("Enter Apply")));
                } else {
                    assert!(summary.contains(delta));
                    assert!(rows
                        .iter()
                        .any(|v| v.contains(&format!("Apply {scope} file"))));
                }
                assert!(rows.iter().any(|v| v.contains(state)));
                assert_eq!(
                    sheet
                        .keys
                        .iter()
                        .find(|(key, _)| key == "Enter")
                        .map(|t| t.1.as_str()),
                    submit
                );
            }
            for id in [
                "risk",
                "approval",
                "risk_allow",
                "allow_all",
                "risk_reason",
                "conflict",
                "undo",
                "exit_draft",
            ] {
                let sheet = draw(id, w, h, ascii);
                let rows = lines(&sheet);
                for t in &sheet.hits {
                    assert!(!matches!(
                        t.action.as_str(),
                        "idle" | "settings" | "session_switch" | "palette"
                    ));
                    if matches!(
                        t.action.as_str(),
                        "published" | "progress" | "saved_first" | "undone"
                    ) {
                        let line = &rows[t.area.y as usize];
                        assert!(
                            t.area.right() <= cols(line.trim_end()),
                            "trailing whitespace is actionable: {id} {line}"
                        );
                    }
                }
                if matches!(id, "approval" | "risk") {
                    assert!(!sheet.keys.iter().any(|(k, _)| k == "Enter"));
                    let text = rows.join("\n");
                    for cue in [
                        "Allow once",
                        "this session",
                        "No default",
                        "Esc Deny",
                        "~/Code/kazi",
                    ] {
                        assert!(text.contains(cue), "{id} {w} missing {cue}");
                    }
                }
            }
        }
    }
}

#[test]
fn keep_one_active_surface_and_stable_reading_columns() {
    for (w, h) in SIZES {
        let home = draw("idle", w, h, false);
        let editor = |s: &Sheet| {
            s.parts
                .iter()
                .find(|p| p.action == "Composer")
                .unwrap()
                .area
        };
        let anchor = editor(&home);
        let base = home
            .parts
            .iter()
            .find(|p| p.action == "StatusLine")
            .unwrap()
            .area;
        let input = home
            .hits
            .iter()
            .find(|h| h.action == "draft" && h.area.y == base.bottom())
            .unwrap()
            .area;
        assert_eq!(base.y + 1, input.y);
        assert_eq!(anchor.height, 2);
        assert!(lines(&home)[(base.y - 1) as usize].contains("Example"));
        for id in [
            "draft",
            "progress",
            "sidebar",
            "progress_output",
            "progress_tools",
            "completed",
            "denied",
        ] {
            let s = draw(id, w, h, false);
            let r = editor(&s);
            assert_eq!(
                (r.x, r.y, r.height),
                (anchor.x, anchor.y, anchor.height),
                "{id} {w}"
            );
            let rows = lines(&s);
            let status = s
                .parts
                .iter()
                .find(|p| p.action == "StatusLine")
                .unwrap()
                .area;
            assert_eq!((status.x, status.y), (base.x, base.y));
            assert_eq!(status.y + 2, h);
            assert!(!rows[(status.y + 1) as usize].contains("Shortcuts"));
            if id != "draft" {
                let part = |name| s.parts.iter().find(|p| p.action == name).unwrap().area;
                let prompt = part("UserTurn");
                let reply = part("Reply");
                let left = r.x + 2;
                assert_eq!(
                    rows[prompt.y as usize]
                        .trim_start_matches([' ', '›'])
                        .find("Fix the flaky"),
                    Some(0)
                );
                assert_eq!(s.grid[(left, prompt.y)].symbol(), "F");
                assert_eq!(s.grid[(r.x, prompt.y)].symbol(), "›");
                assert_eq!(s.grid[(left, prompt.y)].bg, Role::Base.token());
                assert!(s.grid[(left, prompt.y)].modifier.contains(Modifier::BOLD));
                assert_eq!(prompt.height, 1);
                assert_eq!(reply.y, prompt.bottom() + 1);
                assert_eq!(s.grid[(left - 1, reply.y)].symbol(), " ");
                assert!(s.grid[(left, reply.y)]
                    .symbol()
                    .starts_with(char::is_uppercase));
                assert!(!rows[reply.y as usize].contains("kazi"));
                for child in ["Receipt", "CommandOutput"] {
                    if let Some(panel) = s.parts.iter().find(|p| p.action == child) {
                        assert_eq!((panel.area.x, panel.area.width), (r.x, r.width));
                    }
                }
            }
            if id.starts_with("progress") {
                let text = rows.join("\n");
                assert_eq!(text.matches("8.2s").count(), 1);
                assert_eq!(text.matches("cargo test --lib").count(), 1);
                assert!(!text.contains("passed"));
                let command = s
                    .parts
                    .iter()
                    .find(|p| p.action == "CommandOutput")
                    .unwrap()
                    .area;
                assert!(command.bottom() <= r.y);
                assert!(s.keys.iter().all(|(key, _)| key != "Enter"));
            }
        }
        for id in [
            "working",
            "working_tools",
            "approval",
            "risk",
            "review_changes",
            "search",
            "mentions",
        ] {
            let s = draw(id, w, h, false);
            assert!(!s.parts.iter().any(|p| p.action == "Composer"));
        }
        for id in [
            "commands",
            "arguments",
            "mentions",
            "palette",
            "search",
            "prompts",
            "nohits",
        ] {
            let s = draw(id, w, h, false);
            let saved = s
                .parts
                .iter()
                .find(|p| p.action == "SavedDraft")
                .unwrap()
                .area;
            assert_eq!(saved.height, 1);
            assert!(lines(&s)[saved.y as usize].contains("Show me the diff"));
            assert!(s
                .keys
                .iter()
                .any(|(k, v)| k == "Esc" && v == "restored_draft"));
        }
    }
}

#[test]
fn transcript_uses_real_line_heights_and_separates_turns() {
    let mut seen_continuation = false;
    let mut seen_followup = false;
    let mut wrapped_question = false;
    for (w, h) in SIZES
        .into_iter()
        .chain([(61, 25), (93, 33), (137, 35), (173, 46)])
    {
        for ascii in [false, true] {
            for (id, group) in scenes() {
                if group != "~long" && id != "long" && id != "browse" && id != "copied" {
                    continue;
                }
                let s = draw(id, w, h, ascii);
                let editor = s
                    .parts
                    .iter()
                    .find(|p| p.action == "Composer")
                    .unwrap()
                    .area;
                let content = s
                    .parts
                    .iter()
                    .filter(|p| {
                        matches!(
                            p.action.as_str(),
                            "UserTurn" | "Reply" | "Code" | "ToolRows"
                        )
                    })
                    .collect::<Vec<_>>();
                assert_eq!(content[0].action, "UserTurn");
                let count = content.iter().filter(|p| p.action == "UserTurn").count();
                assert!(count >= 2, "{id} {w}x{h}, only {count} turns");
                if id == "long" {
                    let minimum = match (w, h) {
                        (120, 34) => 4,
                        (80, 24) | (100, 30) => 3,
                        (140, 40) => 5,
                        (210, 57) => 8,
                        _ => 2,
                    };
                    assert!(count >= minimum, "{w}x{h}: {count} < {minimum}");
                    assert_eq!(content.last().unwrap().action, "Code");
                    assert!(lines(&s).iter().any(|line| line
                        .contains("cargo test --lib -- context::pinned context::compact")));
                }
                for item in &content {
                    let r = item.area;
                    assert_eq!((r.x, r.width), (editor.x, editor.width));
                    assert!(r.bottom() < editor.y);
                    let question = item.action == "UserTurn";
                    wrapped_question |= question && r.height > 1;
                    for y in r.y..r.bottom() {
                        if question {
                            let mark = if y > r.y {
                                " "
                            } else if ascii {
                                ">"
                            } else {
                                "›"
                            };
                            assert_eq!(s.grid[(r.x, y)].symbol(), mark);
                            assert_eq!(s.grid[(r.x + 1, y)].bg, Role::Base.token());
                            assert!(s.grid[(r.x + 2, y)].modifier.contains(Modifier::BOLD));
                        }
                        if item.action == "Reply" {
                            assert_eq!(s.grid[(r.x, y)].symbol(), " ");
                            assert_eq!(s.grid[(r.x + 1, y)].bg, Role::Base.token());
                        }
                        assert_ne!(
                            s.grid[(editor.x + 2, y)].symbol(),
                            " ",
                            "indent {id} {w}x{h} row {y}"
                        );
                        let text = (r.x..r.right())
                            .map(|x| s.grid[(x, y)].symbol())
                            .collect::<String>();
                        assert!(
                            !text.contains("You ")
                                && !text.contains("kazi ")
                                && !text.contains('…'),
                            "{text}"
                        );
                    }
                }
                for pair in content.windows(2) {
                    let (prev, next) = (pair[0], pair[1]);
                    let gap = if next.action == "UserTurn" { 2 } else { 1 };
                    seen_continuation |= prev.action == "Reply" && next.action == "Reply";
                    seen_followup |= prev.action == "Reply" && next.action == "UserTurn";
                    assert_eq!(
                        prev.area.bottom() + gap,
                        next.area.y,
                        "{id} {w}x{h} {} to {}",
                        prev.action,
                        next.action
                    );
                    for y in prev.area.bottom()..next.area.y {
                        for x in editor.x..editor.right() - 1 {
                            assert_eq!(s.grid[(x, y)].symbol(), " ");
                            assert_eq!(s.grid[(x, y)].bg, Role::Base.token());
                        }
                    }
                }
            }
        }
    }
    assert!(wrapped_question && seen_continuation && seen_followup);
}

#[test]
fn layout_switches_keep_the_current_turn_and_distinct_targets() {
    use ConversationLayout::{Plain, Previous, Work, WorkTests};
    let catalog = scenes();
    let last_question = |s: &Sheet| {
        let q = s
            .parts
            .iter()
            .rfind(|p| p.action == "UserTurn")
            .unwrap()
            .area;
        (q.y..q.bottom())
            .flat_map(|y| (q.x + 2..q.right() - 2).map(move |x| s.grid[(x, y)].symbol()))
            .collect::<String>()
            .split_whitespace()
            .collect::<String>()
    };
    let mut count = 0;
    for (w, h) in
        SIZES
            .into_iter()
            .chain(PORTRAIT)
            .chain([(60, 25), (93, 33), (112, 26), (116, 26)])
    {
        for &(id, group) in &catalog {
            if id != "long" && group != "~long" {
                continue;
            }
            for ascii in [false, true] {
                let plain = draw(id, w, h, ascii);
                let anchor = last_question(&plain);
                assert!(!anchor.is_empty());
                for view in ConversationLayout::ALL.into_iter().chain([WorkTests]) {
                    let s = draw_with_layout(id, w, h, ascii, view);
                    count += 1;
                    assert_eq!(last_question(&s), anchor, "{id} {view:?} {w}x{h}");
                    let mut covered = HashSet::new();
                    for t in &s.hits {
                        for y in t.area.y..t.area.bottom() {
                            for x in t.area.x..t.area.right() {
                                assert!(
                                    covered.insert((x, y)),
                                    "overlapping actions {id} {view:?} {w}x{h} {x},{y}"
                                );
                            }
                        }
                    }
                    let has =
                        |k: &str, v: &str| s.keys.iter().any(|(key, value)| key == k && value == v);
                    if matches!(view, Work | WorkTests) {
                        assert!(has("d", if view == Work { "diff" } else { "diff_two" }));
                        assert_eq!(
                            has("Tab", if view == Work { "@tests" } else { "@fixture" }),
                            w >= 112 && h >= 26
                        );
                    } else {
                        assert!(!s.parts.iter().any(|p| p.action == "WorkspaceRail"));
                    }
                    let q = s
                        .parts
                        .iter()
                        .find(|p| p.action == "UserTurn")
                        .unwrap()
                        .area;
                    if view == Previous {
                        assert_eq!(s.grid[(q.x + 1, q.y)].bg, Role::Panel.token());
                    }
                    if view == Plain {
                        assert_eq!(s.grid, plain.grid);
                    }
                    if matches!(id, "long" | "long_draft") {
                        assert!(lines(&s).iter().any(|line| line
                            .contains("cargo test --lib -- context::pinned context::compact")));
                    } else {
                        assert!(has("End", "long"));
                    }
                }
            }
        }
    }
    assert_eq!(count, (SIZES.len() + PORTRAIT.len() + 4) * 9 * 2 * 5);
}

#[test]
fn replay_keeps_the_input_and_search_on_one_baseline() {
    for (w, h) in SIZES
        .into_iter()
        .chain(PORTRAIT)
        .chain([(60, 25), (93, 33), (116, 26)])
    {
        let part = |s: &Sheet, name: &str| s.parts.iter().find(|p| p.action == name).unwrap().area;
        let input = part(&draw("long", w, h, false), "Composer");
        let mut anchor = None;
        for id in ["run_suite", "run_log", "suite_stopped", "suite_passed"] {
            let s = draw(id, w, h, false);
            assert_eq!(part(&s, "Composer"), input);
            let reply = s.parts.iter().rfind(|p| p.action == "Reply").unwrap().area;
            if id != "run_log" {
                let prompt = s
                    .parts
                    .iter()
                    .rfind(|p| p.action == "UserTurn")
                    .unwrap()
                    .area;
                assert_eq!(*anchor.get_or_insert(prompt), prompt, "{id} {w}x{h}");
            }
            let block = part(
                &s,
                match id {
                    "suite_stopped" => "Notice",
                    "suite_passed" => "Receipt",
                    _ => "CommandOutput",
                },
            );
            assert_eq!(block.y, reply.bottom() + 1);
            assert!(block.bottom() < input.y);
            let text = lines(&s).join("\n");
            assert!(text.contains("保持并行"));
            assert_eq!(text.contains("全部通过"), id == "suite_passed");
            assert_eq!(text.contains("running 48 tests"), id == "run_log");
        }
        for (state, turn) in [
            ("find_group", "long_2"),
            ("find_serial", "long_6"),
            ("find_parallel", "long_8"),
        ] {
            let s = draw(state, w, h, false);
            assert_eq!(part(&s, "Query"), input);
            let hit = s
                .grid
                .content
                .iter()
                .filter(|c| {
                    c.modifier.contains(Modifier::UNDERLINED) && !c.symbol().trim().is_empty()
                })
                .map(|c| c.symbol())
                .collect::<String>();
            assert_eq!(hit, "并行");
            assert!(s.keys.iter().any(|(k, d)| k == "Enter" && d == turn));
            assert!(s.keys.iter().any(|(k, d)| k == "Esc" && d == "@back"));
        }
    }
    assert_eq!(action("run_suite", "Tab").as_deref(), Some("run_log"));
    assert_eq!(action("run_log", "Esc").as_deref(), Some("suite_stopped"));
    assert_eq!(action("suite_stopped", "r").as_deref(), Some("run_suite"));
}

#[test]
fn prompt_and_shortcuts_share_one_surface_without_moving_a_turn() {
    let region = |s: &Sheet, name: &str| s.parts.iter().find(|p| p.action == name).unwrap().area;
    for (w, h) in SIZES
        .into_iter()
        .chain(PORTRAIT)
        .chain([(60, 24), (60, 25), (93, 33)])
    {
        for ascii in [false, true] {
            let plain = draw("long", w, h, ascii);
            let prompt = region(&plain, "Composer");
            let status = region(&plain, "StatusLine");
            let input = status.y + 1;
            let choices = status.y - 1;
            assert_eq!(prompt.height, 2);
            assert_eq!((prompt.x, prompt.right()), (3, w - 3));
            let left = if ascii { "+" } else { "╭" };
            let right = if ascii { "+" } else { "╮" };
            assert_eq!(plain.grid[(2, status.y)].symbol(), left);
            assert_eq!(plain.grid[(w - 3, status.y)].symbol(), right);
            assert_eq!(prompt.y, status.y);
            assert_eq!(status.x, prompt.x + 2);
            assert_eq!(status.bottom() + 1, h);
            let draft = draw("long_draft", w, h, ascii);
            assert_eq!(region(&draft, "StatusLine"), status);
            assert_eq!(region(&draft, "Composer"), prompt);
            let mut first = 0;
            for (row, (a, b)) in plain
                .grid
                .content
                .chunks_exact(w.into())
                .zip(draft.grid.content.chunks_exact(w.into()))
                .enumerate()
            {
                if a != b {
                    assert!(
                        [input, choices].contains(&(row as u16)),
                        "draft changed row {row}"
                    );
                    first += 1;
                }
            }
            assert_eq!(first, 2); // Only the send action and entered text change.
            assert!(lines(&draft)[0].contains('?'));
            let meta = &lines(&plain)[status.y as usize];
            let header = &lines(&plain)[0];
            let place = if w >= 88 { meta } else { header };
            assert!(place.contains("~/Code/kazi") && place.contains("main"));
            assert_ne!(meta.contains("main"), header.contains("main"));
            if !ascii {
                assert!(place.contains("📁 ~/Code/kazi  ⑂ main"), "{place}");
            }
            assert!(meta.contains("审阅") && !meta.contains("写入前审阅"));
            for hidden in ["magpie/", "30.7k", "上下文"] {
                assert!(!meta.contains(hidden));
            }
            if status.width >= 108 {
                assert_eq!(meta.contains('━'), !ascii);
            }
            assert!(lines(&plain)
                .iter()
                .any(|line| line.contains("7.5s") && line.contains("$0.0004")));
            assert!(lines(&plain)[usize::from(choices)].trim().is_empty());
            let idle = &lines(&plain)[usize::from(input)];
            assert!(!["继续提问", "快捷键", "命令", "文件"]
                .iter()
                .any(|word| idle.contains(word)));
            for id in [
                "long",
                "long_7",
                "run_suite",
                "run_log",
                "suite_stopped",
                "suite_passed",
                "find_group",
                "find_serial",
                "find_parallel",
            ] {
                let mut s = draw(id, w, h, ascii);
                let before = s.grid.clone();
                let text = lines(&s);
                let row = &text[status.y as usize];
                let searching = id.starts_with("find_");
                assert_eq!(region(&s, "StatusLine"), status);
                let typing = &text[input as usize];
                let actions = &text[choices as usize];
                assert_eq!(actions.contains("停止"), id.starts_with("run_"));
                assert_eq!(actions.contains("End"), id == "long_7");
                assert_eq!(s.grid[(status.x, choices)].bg, Role::Base.token());
                let expected = if searching {
                    "查"
                } else if id.starts_with("run_") {
                    "补"
                } else {
                    " "
                };
                assert_eq!(s.grid[(status.x, input)].symbol(), expected);
                if searching {
                    assert!(row.contains("切换") && row.contains("定位") && row.contains("退出"));
                    assert_eq!(dock::expand(&mut s), None);
                    continue;
                }
                let effort = if ascii { "均衡" } else { "◐" };
                for field in ["deepseek-chat", effort, "审阅", "128k", "24%"] {
                    assert!(row.contains(field), "{id} {field} {row}");
                }
                assert!(!row.contains("命令") && !row.contains("测试") && !row.contains("改动"));
                assert!(!typing.contains("停止") && !typing.contains("End"));
                assert_eq!(dock::expand(&mut s), Some(choices));
                for (i, (a, b)) in before.content.iter().zip(&s.grid.content).enumerate() {
                    if a != b {
                        let (x, y) = (i as u16 % w, i as u16 / w);
                        assert!(
                            [choices, input].contains(&y)
                                && (status.x..status.right()).contains(&x)
                        );
                    }
                }
                assert_eq!(&lines(&s)[status.y as usize], row);
                let after = &lines(&s)[choices as usize];
                assert_eq!(after.contains("测试"), !id.starts_with("run_"));
                let bottom = &lines(&s)[input as usize];
                for label in ["命令", "文件", "收起"] {
                    assert!(bottom.contains(label), "{bottom}");
                }
                for label in ["改动", "查找"] {
                    assert!(after.contains(label), "{id} {w} {after}");
                }
                assert!(!after.contains("deepseek-chat"));
                if !id.starts_with("run_") {
                    assert!(after.contains("Shift+Tab") && after.contains("Ctrl+P"));
                }
                let legend = ratatui::layout::Rect {
                    y: choices,
                    ..status
                };
                let mut taken = HashSet::new();
                for hit in s.hits.iter().filter(|t| t.area.intersects(legend)) {
                    assert_eq!(hit.area.intersection(legend), hit.area);
                    assert!(s.keys.iter().any(|(_, target)| target == &hit.action));
                    for x in hit.area.x..hit.area.right() {
                        assert!(taken.insert(x), "overlapping hint at {x}");
                    }
                }
                assert!(s
                    .keys
                    .iter()
                    .any(|(k, t)| k == "Esc" && t == dock::SHORTCUTS));
            }
        }
    }
}

#[test]
fn picker_only_changes_the_input_and_preserves_its_actions() {
    for (w, h) in SIZES
        .into_iter()
        .chain(PORTRAIT)
        .chain([(60, 24), (60, 25), (93, 33)])
    {
        for ascii in [false, true] {
            let mut s = draw("long", w, h, ascii);
            let status = s
                .parts
                .iter()
                .find(|p| p.action == "StatusLine")
                .unwrap()
                .area;
            let stable = s.grid.clone();
            let panels = dock::panels(&s);
            for &name in &panels {
                let range = dock::show(&mut s, name).unwrap();
                assert_eq!(range, status.y - 1..status.y + 2);
                for (y, (a, b)) in stable
                    .content
                    .chunks_exact(w.into())
                    .zip(s.grid.content.chunks_exact(w.into()))
                    .enumerate()
                {
                    if !range.contains(&(y as u16)) || y == status.y as usize {
                        assert_eq!(a, b);
                    }
                }
                if name == dock::SHORTCUTS {
                    continue;
                }
                let mut covered = HashSet::new();
                for hit in &s.hits {
                    assert!(range.contains(&hit.area.y));
                    for x in hit.area.x..hit.area.right() {
                        assert!(
                            covered.insert((x, hit.area.y)),
                            "collision in {name} {w}x{h}"
                        );
                    }
                }
                for (key, target) in &s.keys {
                    if target.starts_with('@') {
                        assert!(
                            panels.contains(&target.as_str())
                                || matches!(
                                    target.as_str(),
                                    "@theme"
                                        | dock::CANCEL
                                        | session::EFFORT
                                        | session::OPEN_MODEL
                                        | session::OPEN_MODE
                                        | session::APPLY
                                )
                        );
                    }
                    if key == "Esc" {
                        assert_eq!(target, dock::CANCEL);
                    }
                }
                assert!(s.keys.iter().any(|(k, _)| k == "Enter"));
                assert!(s.keys.iter().any(|(k, _)| k == "Esc"));
                let close = if name == session::BUDGET {
                    "收起"
                } else {
                    "取消"
                };
                assert!(lines(&s)[(status.y - 1) as usize].contains(close));
            }
        }
    }
}

#[test]
fn local_configuration_preserves_the_transcript_and_capacity() {
    for w in [
        60, 67, 73, 74, 80, 88, 94, 98, 100, 103, 107, 108, 109, 120, 140, 160, 210,
    ] {
        for ascii in [false, true] {
            let mut s = draw("long", w, 32, ascii);
            let original = lines(&s);
            let mut settings = session::Choice::default();
            for (i, provider) in session::MODELS.iter().enumerate() {
                for (j, policy) in session::MODES.iter().enumerate() {
                    settings.commit(provider);
                    settings.commit(policy);
                    let r = settings.paint(&mut s).unwrap();
                    let after = lines(&s);
                    let y = r.y as usize;
                    assert_eq!(&original[..y], &after[..y]);
                    assert_eq!(&original[y + 1..], &after[y + 1..]);
                    assert_eq!(after[y].contains("直连"), i == 1);
                    assert!(!after[y].contains("30.7k") && !after[y].contains("magpie/"));
                    for item in [
                        if i == 2 { "qwen3" } else { "deepseek-chat" },
                        ["审阅", "只读", "计划", "编辑", "自动批准"][j],
                        "128k",
                        "24%",
                    ] {
                        assert!(after[y].contains(item), "{w} {i} {j} {item}: {}", after[y]);
                    }
                    let mut taken = HashSet::new();
                    for hit in s.hits.iter().filter(|h| h.area.intersects(r)) {
                        for x in hit.area.x..hit.area.right() {
                            assert!(taken.insert(x), "overlap at {x}");
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn preset_switch_only_changes_the_selected_label() {
    use dock::session::{apply_preset, DIALS, EFFORT, PRESETS};
    for w in 60..=210 {
        for ascii in [false, true] {
            let mut s = draw("long", w, 32, ascii);
            let before = s.grid.clone();
            let r = s.hits.iter().find(|h| h.action == EFFORT).unwrap().area;
            assert!(s
                .keys
                .iter()
                .any(|(key, t)| key == "Shift+Tab" && t == EFFORT));
            let values = if ascii { PRESETS } else { DIALS };
            assert_eq!(r.width, if ascii { 4 } else { 1 });
            for (i, label) in values.iter().enumerate() {
                apply_preset(&mut s, i);
                assert!(lines(&s)[r.y as usize].contains(label));
                for (j, (a, b)) in s.grid.content.iter().zip(&before.content).enumerate() {
                    if a != b {
                        assert!(r.contains(((j as u16) % w, (j as u16) / w).into()));
                    }
                }
            }
            apply_preset(&mut s, 0);
            assert_eq!(s.grid, before);
        }
    }
}

#[test]
fn paging_back_never_loses_a_turn() {
    for (w, h) in SIZES {
        let mut current = "long".to_owned();
        let mut seen = HashSet::new();
        let mut all_prompts = HashSet::new();
        loop {
            assert!(seen.insert(current.clone()), "cycle at {current}");
            let frame = draw(&current, w, h, false);
            let rows = lines(&frame);
            for p in frame.parts.iter().filter(|p| p.action == "UserTurn") {
                let text = rows[p.area.y as usize..p.area.bottom() as usize].join("");
                all_prompts.insert(text.trim_matches([' ', '│']).to_owned());
            }
            let Some((_, prev)) = frame.keys.iter().find(|(key, _)| key == "Up") else {
                break;
            };
            let prior = draw(prev, w, h, false);
            assert!(prior
                .keys
                .iter()
                .any(|(key, dest)| key == "Down" && dest == &current));
            assert!(prior
                .keys
                .iter()
                .any(|(key, dest)| key == "End" && dest == "long"));
            current = prev.clone();
        }
        assert_eq!(all_prompts.len(), 9, "{w}x{h}");
    }
}

#[test]
fn cursor_navigation_is_reversible_and_does_not_commit() {
    for id in [
        "settings",
        "models",
        "session_switch",
        "tasks",
        "permissions",
        "scope",
        "search",
        "mentions",
        "commands",
        "arguments",
        "palette",
        "prompts",
    ] {
        let next = action(id, "Down").unwrap();
        assert_ne!(next, id);
        assert_eq!(action(&next, "Up").as_deref(), Some(id));
        let prev = action(id, "Up").unwrap();
        assert_eq!(action(&prev, "Down").as_deref(), Some(id));
    }
    assert_eq!(action("model_current", "Enter"), None);
    assert_eq!(action("mention_tui", "Tab").as_deref(), Some("file_two"));
    assert_eq!(
        action("search_answer", "Ctrl+E").as_deref(),
        Some("reading")
    );
    assert_eq!(
        action("prompt_pinned", "Tab").as_deref(),
        Some("pinned_draft")
    );
}

#[test]
fn shared_layout_survives_thresholds_between_presets() {
    for w in [
        60, 73, 74, 77, 78, 99, 100, 109, 110, 115, 116, 139, 140, 211,
    ] {
        for h in [20, 24, 25, 26, 28, 29, 30, 32, 40] {
            for (id, _) in scenes() {
                let s = std::panic::catch_unwind(|| draw(id, w, h, false))
                    .unwrap_or_else(|_| panic!("layout failure: {id} {w}x{h}"));
                for t in s.parts.iter().chain(&s.hits) {
                    assert!(
                        t.area.right() <= w && t.area.bottom() <= h,
                        "{id} {w}x{h} {:?}",
                        t.area
                    );
                }
            }
        }
    }
}

#[test]
fn output_toggle_reveals_more_log_lines_at_every_size() {
    for (w, h) in SIZES {
        for base in ["progress", "sidebar"] {
            let log_count = |id: &str| {
                lines(&draw(id, w, h, false))
                    .iter()
                    .filter(|line| {
                        line.contains("test context::") || line.contains("running 48 tests")
                    })
                    .count()
            };
            assert!(
                log_count(&format!("{base}_output")) > log_count(base),
                "{base} {w}x{h}"
            );
        }
    }
}
