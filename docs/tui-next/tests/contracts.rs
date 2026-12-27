use kazi_ui_preview::{
    draw,
    kit::{cols, fit, Role, Sheet},
    native::Preview,
    theme::{self, THEMES},
    CATALOG, SIZES,
};
use ratatui::{backend::TestBackend, style::Color, Terminal};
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
        for &(w, h) in &SIZES {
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
                            || matches!(target.as_str(), "@back" | "@theme"),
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
        assert_eq!(
            progress.parts.iter().any(|t| t.action == "WorkspaceRail"),
            w >= 116
        );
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
