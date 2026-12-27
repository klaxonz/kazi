use crate::{kit::*, shell::*};

const STEPS: [&str; 4] = [
    "Reproduce failure",
    "Isolate fixtures",
    "Run test suite",
    "Review changes",
];
const FILES: [(&str, &str, &str); 2] = [("fixtures.rs", "+3", "−1"), ("tests.rs", "+2", "−1")];

pub fn rail(s: &mut Sheet, r: Rect) {
    s.fill(r, Panel);
    let inner = inset(r, 2);
    let x = inner.x;
    let y = r.y + 1;
    s.bold(x, y, Text, "Workspace");
    s.end(inner, y, Muted, "Ctrl+B");
    s.hit(row(inner, y), "focus");
    s.rule(inner, y + 2);
    s.bold(x, y + 4, Sub, "Plan");
    s.end(inner, y + 4, Muted, "2 / 4");
    s.bar(x, y + 5, inner.width, 2, 4, Focus);
    for (i, v) in STEPS.iter().enumerate() {
        let yy = y + 7 + i as u16;
        let (prefix, color) = match i {
            0 | 1 => ("✓", Good),
            2 => ("›", Focus),
            _ => ("○", Muted),
        };
        s.text(x, yy, color, prefix);
        if i == 2 {
            s.bold(x + 3, yy, Focus, v);
        } else {
            s.text(x + 3, yy, Muted, v);
        }
    }
    s.hit(band(inner, y + 4, 7), "plan");
    s.bold(x, y + 13, Sub, "Changes");
    s.end(inner, y + 13, Muted, "2 files");
    for (i, (file, add, del)) in FILES.iter().enumerate() {
        let yy = y + 15 + i as u16;
        s.text(x, yy, Text, file);
        s.text(inner.right() - 6, yy, Good, add);
        s.end(inner, yy, Bad, del);
        s.hit(row(inner, yy), if i == 0 { "diff" } else { "diff_two" });
    }
    s.bold(x, y + 19, Sub, "Queue");
    s.end(inner, y + 19, Muted, "2 waiting");
    for (i, v) in ["Update test notes", "Run clippy"].iter().enumerate() {
        let yy = y + 21 + i as u16;
        s.text(x, yy, Muted, if i == 0 { "1" } else { "2" });
        s.text(x + 3, yy, Text, v);
    }
    s.hit(band(inner, y + 19, 4), "queue_live");
    s.part(r, "WorkspaceRail");
}

pub fn command(s: &mut Sheet, r: Rect, done: bool) {
    let p = inset(r, 2);
    let x = p.x;
    let y = p.y + u16::from(r.height > 4);
    s.fill(r, Panel);
    s.text(x, y, Muted, "$");
    s.bold(x + 2, y, Text, "cargo test --lib");
    s.end(
        p,
        y,
        if done { Good } else { Focus },
        if done { "✓  12.4s" } else { "⠋  8.2s" },
    );
    let height = if r.height > 4 { r.height - 2 } else { r.height };
    let lines = if done {
        [
            "running 48 tests",
            "test context::compact ... ok",
            "test context::pinned ... ok",
            "test context::fixture ... ok",
            "test result: ok. 48 passed, 0 failed",
        ]
    } else {
        [
            "running 48 tests",
            "test context::setup ... ok",
            "test context::compact ... ok",
            "test context::pinned ... ok",
            "test context::fixture ... ok",
        ]
    };
    for (n, line) in lines.iter().skip(6 - height as usize).enumerate() {
        let yy = y + 1 + n as u16;
        if let Some(left) = line.strip_suffix("ok") {
            let a = s.text(x + 2, yy, Muted, left);
            s.text(a, yy, Good, "ok");
        } else {
            s.text(x + 2, yy, Sub, line);
        }
    }
    s.hit(r, if done { "completed" } else { "shell" });
    s.part(r, "CommandOutput");
}

fn report(s: &mut Sheet, r: Rect) {
    s.fill(r, Panel);
    let p = inset(r, 2);
    let x = p.x;
    let y = p.y + u16::from(r.height >= 7);
    let a = s.bold(x, y, Good, "✓ Passed");
    s.text(a + 2, y, Text, "48 tests");
    s.end(p, y, Muted, "Task #12 · 12.4s");
    let gap = if r.height >= 8 { 2 } else { 1 };
    for (i, (file, add, del)) in FILES.iter().enumerate() {
        let yy = y + gap + i as u16;
        s.text(x, yy, Sub, &format!("src/agent/context/{file}"));
        s.text(p.right() - 6, yy, Good, add);
        s.end(p, yy, Bad, del);
        s.hit(row(p, yy), if i == 0 { "diff" } else { "diff_two" });
    }
    s.actions(
        p,
        y + 2 * gap + 1,
        &[
            ("d", "View diff", "diff"),
            ("t", "Tasks", "tasks"),
            ("u", "Undo", "undo"),
        ],
    );
    s.part(r, "Receipt");
}
pub fn workspace(s: &mut Sheet, id: &str) {
    let live = matches!(id, "progress" | "focus" | "working");
    let side = id == "progress" && s.area().width >= crate::layout::SIDEBAR;
    let r = header(s, "fix-flaky-test", false);
    let tall = r.height >= 28;
    let main = if side {
        let (main, right) = crate::layout::with_sidebar(r, s.area().width);
        rail(s, right);
        main
    } else {
        r
    };
    let comfortable = main.height >= 25;
    let edit_h = if comfortable { 5 } else { 3 };
    let edit_y = main.bottom() - edit_h - if comfortable { 2 } else { 1 };
    let mut y = main.y;
    let x = main.x;
    let tight = main.height <= 22;
    if live && !side {
        let a = s.bold(x, y, Focus, if id == "working" { "1 / 4" } else { "2 / 4" });
        s.bar(a + 2, y, 8, if id == "working" { 1 } else { 2 }, 4, Focus);
        s.text(
            a + 12,
            y,
            Sub,
            if id == "working" {
                "Isolate fixtures"
            } else {
                "Run test suite"
            },
        );
        s.end(main, y, Muted, "/plan");
        s.hit(row(main, y), "plan");
        s.part(row(main, y), "PlanLine");
        y += 2;
    }
    let q = if tall { 3 } else { 1 };
    question(s, band(main, y, q), "Fix the flaky test and run the suite.");
    y += q + 1;
    let lines: &[&str] = match id {
        "completed" => &[
            "Each test now has a private directory.",
            "All 48 tests passed, including the regression.",
        ],
        "working" => &["Two tests share a directory. I'll isolate them."],
        "denied" => &["The command was denied. Nothing ran."],
        _ if tight => &["Each test now has its own directory."],
        _ => &[
            "The failure came from a shared directory.",
            "Each test now has its own fixture. I'll run the suite.",
        ],
    };
    answer(s, band(main, y, 3), lines);
    y += lines.len() as u16 + 2;
    if id == "completed" {
        if tall {
            s.text(
                x,
                y,
                Muted,
                "▸  Read 3 files   ·   Edited 2   ·   Ran 1 command",
            );
            s.hit(row(main, y), "shell");
            y += 2;
        }
        report(s, band(main, y, if tall { 8 } else { 5 }));
    } else if id == "denied" {
        s.bold(x, y, Warn, "○ Denied");
        s.text(x + 11, y, Sub, "Command stopped before launch");
        s.actions(
            main,
            y + 2,
            &[("t", "Task history", "tasks"), ("F1", "Help", "help")],
        );
    } else {
        let tool_y = y;
        if tight {
            s.text(
                x,
                y,
                Muted,
                if id == "working" {
                    "✓ Read 3 files  ·  2 proposed changes"
                } else {
                    "✓ Read 3 files  ·  Edited 2 files"
                },
            );
            y += 1;
        } else {
            for (i, (title, detail)) in [
                ("Read", "3 files  ·  fixtures.rs, tests.rs, mod.rs"),
                ("Search", "7 matches for shared_dir"),
                (
                    if id == "working" { "Propose" } else { "Edit" },
                    "fixtures.rs, tests.rs",
                ),
            ]
            .iter()
            .enumerate()
            {
                let yy = y + i as u16;
                s.text(
                    x,
                    yy,
                    if i == 2 && id == "working" {
                        Warn
                    } else {
                        Good
                    },
                    if i == 2 && id == "working" {
                        "○"
                    } else {
                        "✓"
                    },
                );
                s.bold(x + 3, yy, Sub, title);
                s.text(x + 13, yy, Muted, detail);
                if main.width >= 68 {
                    if i == 2 {
                        s.text(main.right() - 6, yy, Good, "+5");
                        s.end(main, yy, Bad, "−2");
                    } else {
                        s.end(main, yy, Muted, if i == 0 { "84ms" } else { "32ms" });
                    }
                }
            }
            y += 3;
        }
        s.part(band(main, tool_y, y - tool_y), "ToolGroup");
        s.hit(band(main, tool_y, y - tool_y), "expanded");
        y += u16::from(!tight);
        if edit_y.saturating_sub(y) >= 15 {
            // Reuse the patch colours and gutter while the full diff is closed.
            let peek = band(main, y, 5);
            s.text(x, y, Sub, "src/agent/context/fixtures.rs");
            s.end(peek, y, Muted, "View patch  ›");
            for (i, v) in [
                "-    shared_tempdir()",
                "+    tempfile::Builder::new()",
                "+        .prefix(\"kazi-\")",
                "+        .tempdir().unwrap()",
            ]
            .iter()
            .enumerate()
            {
                let yy = y + 1 + i as u16;
                s.fill(row(peek, yy), if i == 0 { DelBg } else { AddBg });
                s.text(x + 2, yy, Muted, ["19", "19", "20", "21"][i]);
                s.text(x + 6, yy, if i == 0 { Bad } else { Good }, v);
            }
            s.hit(
                peek,
                if id == "working" {
                    "review_changes"
                } else {
                    "diff"
                },
            );
            s.part(peek, "Patch");
            y += 6;
        }
        if id == "working" {
            let box_h = if tall { 5 } else { 3 };
            let b = band(main, y, box_h);
            s.fill(b, Panel);
            s.rail(b, Warn);
            let yy = y + u16::from(tall);
            s.bold(x + 2, yy, Warn, "Review required");
            s.text(x + 20, yy, Sub, "2 files · Nothing written");
            s.link(
                x + 2,
                yy + if tall { 2 } else { 1 },
                Focus,
                "Enter  Review changes  ›",
                "review_changes",
            );
            s.key("Enter", "review_changes");
            s.part(b, "ReviewNotice");
        } else {
            command(s, band(main, y, if tall { 6 } else { 3 }), false);
            if !side {
                let queue_y = edit_y - if tall { 2 } else { 1 };
                let a = s.bold(x, queue_y, Sub, "2 queued");
                s.text(a + 2, queue_y, Muted, "Update test notes");
                s.end(main, queue_y, Muted, "Alt+Up");
                s.hit(row(main, queue_y), "queue_live");
                s.part(row(main, queue_y), "QueueLine");
            }
            s.key("Ctrl+B", if side { "focus" } else { "progress" });
            s.key("Alt+Up", "queue_live");
        }
    }
    composer(
        s,
        band(main, edit_y, edit_h),
        "",
        if id == "working" {
            "review"
        } else if live {
            "busy"
        } else {
            "idle"
        },
    );
    let last = main.bottom() - 1;
    if live {
        if id == "working" {
            s.key("Enter", "review_changes");
        }
        let title = if id == "working" {
            "○ Waiting for review"
        } else {
            "⠋ Running tests"
        };
        s.bold(x, last, if id == "working" { Warn } else { Focus }, title);
        if id != "working" {
            s.text(x + 18, last, Muted, "8.2s");
        }
        let action = "Esc Stop";
        s.link(main.right() - cols(action), last, Sub, action, "followups");
        s.key("Esc", "followups");
        s.key("Ctrl+O", "shell");
    } else {
        s.actions(
            main,
            last,
            &[
                ("Ctrl+F", "Find", "prompts"),
                ("Ctrl+R", "Sessions", "session_switch"),
                ("F2", "Settings", "settings"),
            ],
        );
    }
    s.part(row(main, last), "StatusLine");
}
