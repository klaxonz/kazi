use crate::{conversation::*, kit::*, shell::*};

pub const FOLLOW_UPS: [&str; 3] = ["Update test notes", "Run clippy", "Summarize the results"];
pub const REQUEST: &str = "Fix the flaky test and run the suite.";

const STEPS: [&str; 4] = [
    "Reproduce failure",
    "Isolate fixtures",
    "Run test suite",
    "Review results",
];
pub(crate) const FILES: [(&str, &str, &str); 2] =
    [("fixtures.rs", "+3", "−1"), ("tests.rs", "+2", "−1")];

fn rail(s: &mut Sheet, r: Rect, hide: &str, count: usize, queue: &str) {
    s.fill(r, Panel);
    let p = inset(r, 2);
    let x = p.x;
    let y = p.y + 1;
    let gap = if r.height >= 28 { 3 } else { 2 };
    s.bold(x, y, Text, "Plan");
    s.end(p, y, Muted, "2/4 done");
    s.bar(x, y + 1, p.width, 2, 4, Focus);
    for (i, step) in STEPS.iter().enumerate() {
        let yy = y + 3 + i as u16;
        let (sign, c) = match i {
            0 | 1 => ("✓", Good),
            2 => ("›", Focus),
            _ => ("○", Muted),
        };
        s.text(x, yy, c, sign);
        if i == 2 {
            s.bold(x + 3, yy, Focus, step);
        } else {
            s.text(x + 3, yy, Muted, step);
        }
    }
    s.hit(band(p, y, 7), "plan");
    let y = y + 6 + gap;
    s.bold(x, y, Text, "Changes");
    s.end(p, y, Muted, "2 files");
    file_rows(s, p, y + 2, FileView::Sidebar);
    let y = y + 3 + gap;
    s.bold(x, y, Text, "Queue");
    s.end(p, y, Muted, "Alt+Up");
    for (i, v) in FOLLOW_UPS.iter().take(count).enumerate() {
        let yy = y + 2 + i as u16;
        s.text(x, yy, Muted, &(i + 1).to_string());
        s.text(x + 3, yy, Sub, v);
    }
    s.hit(band(p, y, 2 + count as u16), queue);
    let bottom = p.bottom() - 2;
    s.text(x, bottom, Muted, "Ctrl+B  Hide sidebar");
    s.hit(row(p, bottom), hide);
    s.part(r, "WorkspaceRail");
}

#[derive(PartialEq)]
enum FileView {
    Sidebar,
    Proposed,
    Written,
}

fn file_rows(s: &mut Sheet, r: Rect, y: u16, view: FileView) {
    for (i, (file, add, del)) in FILES.iter().enumerate() {
        let yy = y + i as u16;
        let mut x = r.x;
        if view != FileView::Sidebar {
            x = s.text(x, yy, Muted, "src/agent/context/");
        }
        s.text(x, yy, Sub, file);
        let stats = if view == FileView::Sidebar {
            r.right() - 6
        } else {
            r.x + 34
        };
        s.text(stats, yy, Good, add);
        s.text(stats + 4, yy, Bad, del);
        if r.width >= 82 {
            let change = [
                "Create a directory per test",
                "Keep it alive until the test ends",
            ][i];
            s.text(stats + 10, yy, Muted, change);
        }
        let targets = if view == FileView::Proposed {
            ["review_changes", "review_two"]
        } else {
            ["diff", "diff_two"]
        };
        s.hit(row(r, yy), targets[i]);
    }
}

fn command(s: &mut Sheet, r: Rect, done: bool, target: &str) {
    let p = inset(r, 2);
    let x = r.x;
    // A small expansion must buy another line of output before padding.
    let expanded = !done && !target.ends_with("_output");
    let pad = u16::from(r.height >= if expanded { 8 } else { 6 });
    let y = p.y + pad;
    s.fill(r, Panel);
    let color = if done { Good } else { Focus };
    s.text(x, y, color, "$");
    let end = s.bold(x + 2, y, Text, "cargo test --lib");
    if !done {
        s.text(
            end + 3,
            y,
            Muted,
            if target.ends_with("_output") {
                "Ctrl+O Output"
            } else {
                "Ctrl+O Less output"
            },
        );
    }
    s.end(p, y, color, if done { "✓ 12.4s" } else { "Running  8.2s" });
    let mut lines = vec![
        "running 48 tests",
        "test context::setup ... ok",
        "test context::compact ... ok",
        "test context::pinned ... ok",
        "test context::fixture ... ok",
    ];
    if done {
        lines.push("test result: ok. 48 passed, 0 failed");
    }
    let shown = usize::from(r.height - 1 - 2 * pad);
    for (n, line) in lines
        .iter()
        .skip(lines.len().saturating_sub(shown))
        .enumerate()
    {
        let yy = y + 1 + n as u16;
        if let Some(left) = line.strip_suffix("ok") {
            let end = s.text(x + 2, yy, Muted, left);
            s.text(end, yy, Good, "ok");
        } else {
            s.text(x + 2, yy, Sub, line);
        }
    }
    s.hit(r, target);
    s.part(r, "CommandOutput");
}

pub fn finished_command(s: &mut Sheet, r: Rect) {
    command(s, r, true, "completed");
}

fn report(s: &mut Sheet, r: Rect) {
    s.fill(r, Panel);
    let p = inset(r, 2);
    let x = p.x;
    let y = p.y + u16::from(r.height >= 7);
    let end = s.bold(x, y, Good, "✓ 48 passed");
    s.text(end + 3, y, Sub, "cargo test --lib");
    s.end(p, y, Muted, "12.4s");
    s.hit(row(p, y), "shell");
    let gap = if r.height >= 8 { 2 } else { 1 };
    file_rows(s, p, y + gap, FileView::Written);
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

// The status row is always present. A detail row displaces only other
// optional detail, never the pending action or the editor.
fn history(s: &mut Sheet, r: Rect, review: bool, open: bool, target: &str) {
    let x = r.x;
    let y = r.y;
    let summary = if review {
        "Read 3 files  ·  1 search"
    } else {
        "Read 3 files  ·  1 search  ·  Edited 2 files"
    };
    s.text(x, y, Muted, if open { "▾" } else { "▸" });
    let end = s.text(x + 2, y, Sub, if open { "Activity" } else { summary });
    if !review {
        let toggle = if open { "Tab Hide steps" } else { "Tab Steps" };
        if end + 3 + cols(toggle) <= r.right() {
            s.text(end + 3, y, Muted, toggle);
        }
    }
    s.part(row(r, y), "ToolGroup");
    s.hit(row(r, y), target);
    s.key("Tab", target);
    if open {
        let rows = [
            ("Read", "fixtures.rs, tests.rs, mod.rs", "84ms"),
            ("Find", "shared_dir", "7 matches"),
            ("Edit", "fixtures.rs, tests.rs", "+5 −2"),
        ];
        let count = if review { 2 } else { 3 };
        for (i, (verb, obj, meta)) in rows.iter().take(count).enumerate() {
            let yy = y + 1 + i as u16;
            s.text(x + 2, yy, Muted, verb);
            s.text(x + 8, yy, Sub, obj);
            s.end(r, yy, Muted, meta);
        }
        s.part(band(r, y + 1, count as u16), "ToolRows");
    }
}

fn proposal(s: &mut Sheet, r: Rect) {
    s.fill(r, Panel);
    s.rail(r, Warn);
    let p = inset(r, 2);
    let y = p.y + u16::from(r.height >= 5);
    let x = s.bold(p.x, y, Text, "2 proposed changes");
    s.text(x + 3, y, Muted, "Nothing written");
    s.actions(
        p,
        y + if r.height >= 5 { 2 } else { 1 },
        &[
            ("Enter", "Review changes", "review_changes"),
            ("Esc", "Discard", "no_write"),
        ],
    );
    s.part(band(r, y, 1), "ReviewNotice");
}

fn plan_line(s: &mut Sheet, r: Rect, review: bool) {
    let x = s.text(
        r.x,
        r.y,
        Muted,
        if review { "1/4 done" } else { "2/4 done" },
    );
    s.text(
        x + 3,
        r.y,
        Sub,
        if review {
            "Isolate fixtures"
        } else {
            "Run test suite"
        },
    );
    s.end(r, r.y, Muted, "/plan");
    s.hit(r, if review { "working_plan" } else { "plan" });
    s.part(r, "PlanLine");
}

pub fn workspace(s: &mut Sheet, id: &str) {
    let added = id.starts_with("added_");
    let id = id.strip_prefix("added_").unwrap_or(id);
    let count = if added { 3 } else { 2 };
    let queue = if added { "queue_added" } else { "queue_live" };
    let stopped = if added {
        "added_followups"
    } else {
        "followups"
    };
    let state = |name: &str| {
        if added {
            format!("added_{name}")
        } else {
            name.to_owned()
        }
    };
    let review = id.starts_with("working");
    let active = id.starts_with("progress") || id.starts_with("sidebar");
    let tools = id.ends_with("_tools");
    let output = id.ends_with("_output");
    let can_split = s.area().width >= crate::layout::SIDEBAR && s.area().height >= 26;
    let split = can_split && id.starts_with("sidebar");
    let page = page(s, "fix-flaky-test");
    let roomy = page.height >= 26;
    let base = if review {
        "working"
    } else if id.starts_with("sidebar") {
        "sidebar"
    } else {
        "progress"
    };
    let other = state(&id.replace(base, if split { "progress" } else { "sidebar" }));
    let main = if split {
        let (left, right) = crate::layout::with_sidebar(page, s.area().width);
        rail(s, right, &other, count, queue);
        left
    } else {
        page
    };
    let edit = editor_area(s, main);
    let mut y = main.y;
    y = question(s, main, y, REQUEST);
    let cause = "One test deleted files the other still needed.";
    let change = "Each test now has its own temp directory.";
    // Keep the diagnosis in context when we can still show the output
    // and every pending action. A short viewport prioritizes the update.
    let show_cause = roomy && (active || id == "completed");
    let summary = match id {
        "denied" => "Tests skipped. Both file changes are saved.",
        "completed" => "The flaky test passed with its own fixture.",
        _ if review => cause,
        _ => change,
    };
    y = answer(s, main, y, if show_cause { cause } else { summary });
    if show_cause && id == "completed" {
        y = answer(s, main, y, summary);
    }
    if (active || review) && !split {
        plan_line(s, row(inset(main, INSET), y), review);
        y += 2;
    }
    let thread = band(main, y, edit.y - y);
    let last = main.bottom() - 1;
    if id == "completed" {
        report(s, band(thread, y, 8.min(thread.height.saturating_sub(1))));
    } else if id == "denied" {
        s.actions(
            inset(thread, INSET),
            y,
            &[("d", "View changes", "diff"), ("t", "Tasks", "tasks")],
        );
    } else {
        let toggle = if tools {
            base.to_string()
        } else {
            format!("{base}_tools")
        };
        let toggle = state(&toggle);
        history(
            s,
            Rect {
                width: thread.width - INSET,
                ..thread
            },
            review,
            tools,
            &toggle,
        );
        y += if !tools {
            2
        } else if review {
            4
        } else {
            5
        };
        if review {
            // One place to act. A second, inactive composer suggests you can type.
            if roomy {
                file_rows(s, inset(thread, INSET), y, FileView::Proposed);
            }
            let height = if roomy { 5 } else { 3 };
            let top = (y + if roomy { 3 } else { 0 }).min(last - height - 1);
            let notice = band(main, top, height);
            proposal(s, notice);
            s.actions(
                main,
                notice.bottom() + 1,
                &[(
                    "Tab",
                    if tools { "Hide steps" } else { "Show steps" },
                    &toggle,
                )],
            );
            s.part(row(main, notice.bottom() + 1), "StatusLine");
            return;
        }
        if show_cause {
            y = answer(s, main, y, change);
        }
        let end = if split {
            edit.y - 1
        } else {
            let yy = edit.y - if roomy { 2 } else { 1 };
            let q = inset(main, INSET);
            s.bold(q.x, yy, Sub, &format!("{count} queued"));
            s.text(q.x + 11, yy, Muted, FOLLOW_UPS[0]);
            s.end(q, yy, Muted, "Alt+Up");
            s.hit(row(main, yy), queue);
            s.part(row(main, yy), "QueueLine");
            yy
        };
        let expand = if output {
            base.to_string()
        } else {
            format!("{base}_output")
        };
        let expand = state(&expand);
        // Spend the gap above expanded output on the log in a short window.
        if output && end < y + 5 {
            y -= 1;
        }
        let max_h = end - y;
        let h = if output {
            8
        } else if max_h >= 7 {
            6
        } else {
            3
        };
        command(s, band(thread, y, h.min(max_h)), false, &expand);
        let mut actions = vec![
            (
                "Ctrl+O",
                if output { "Less output" } else { "Output" },
                expand.as_str(),
            ),
            (
                "Tab",
                if tools { "Hide steps" } else { "Steps" },
                toggle.as_str(),
            ),
        ];
        if can_split {
            s.key("Ctrl+B", &other);
            if !split {
                actions.push(("Ctrl+B", "Sidebar", other.as_str()));
            }
        }
        actions.push(("Esc", "Stop", stopped));
        s.key("Alt+Up", queue);
        editor(s, edit, "", "busy", &actions);
    }
    if !active {
        editor(
            s,
            edit,
            "",
            "idle",
            &[
                ("Ctrl+F", "Find", "prompts"),
                ("@", "Files", "mentions"),
                ("F1", "Help", "help"),
            ],
        );
    }
}
