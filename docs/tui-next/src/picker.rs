use crate::{kit::*, shell::*};

/// Labels, consequences and targets are content. The list and inspector make
/// one layout decision for history, settings, tasks and recovery alike.
struct Picker<'a> {
    title: &'a str,
    meta: &'a str,
    query: &'a str,
    options: &'a [Action<'a>],
    cursor: usize,
    detail: &'a [&'a str],
    tone: Role,
    actions: &'a [Action<'a>],
}
fn picker(s: &mut Sheet, p: Picker<'_>) {
    let page = measure(decision_header(s, "fix-flaky-test"), 112);
    let top = page.y + page.height.saturating_sub(26) / 3;
    s.bold(page.x, top, Text, p.title);
    s.end(page, top, Muted, p.meta);
    s.key("Esc", "@back");
    let r = band(page, top + 2, page.bottom() - top - 2);
    let wide = s.area().width >= crate::layout::SPLIT;
    let tall = r.height >= 24;
    let y = r.y;
    let left_w = if wide {
        (u32::from(r.width) * 48 / 100) as u16
    } else {
        r.width
    };
    let left = Rect::new(r.x, y, left_w, r.height - if tall { 5 } else { 3 });
    let mut top = y;
    if !p.query.is_empty() {
        s.fill(row(left, y), Field);
        let a = s.bold(left.x + 2, y, Focus, "/");
        s.text(a + 2, y, Sub, p.query);
        s.part(row(left, y), "Query");
        top += 2;
    }
    let step = if tall { 2 } else { 1 };
    for (i, item) in p.options.iter().enumerate() {
        s.option(left, top + i as u16 * step, i == p.cursor, *item);
    }
    let height = p.options.len() as u16 * step;
    s.part(band(left, top, height), "ChoiceList");
    let panel = if wide {
        let needed = (p.detail.len() as u16 + 5).max(top + height - y);
        Rect::new(
            left.right() + 3,
            y,
            r.width - left.width - 3,
            needed.min(left.height),
        )
    } else {
        band(
            r,
            top + height + 1,
            p.detail.len() as u16 + if tall { 4 } else { 2 },
        )
    };
    s.fill(panel, Panel);
    let inner = inset(panel, 2);
    let start = inner.y + if tall { 2 } else { 1 };
    for (i, value) in p.detail.iter().enumerate() {
        let yy = start + i as u16 + u16::from(tall && i > 0);
        let value = fit(value, inner.width, s.ascii);
        if i == 0 {
            s.bold(inner.x, yy, p.tone, &value);
        } else if let Some((before, after)) = value.split_once("timeout") {
            let a = s.text(inner.x, yy, Sub, before);
            let a = s.mark(a, yy, Focus, "timeout");
            s.text(a, yy, Sub, after);
        } else {
            s.text(inner.x, yy, Sub, &value);
        }
    }
    s.part(panel, "SelectionDetail");
    // Keep the action line near the content and stable as details change.
    let end = panel.bottom().max(top + height);
    let foot = (end + 2)
        .max(y + if tall { 14 } else { 11 })
        .min(r.bottom() - 1);
    if foot >= end + 2 {
        s.rule(r, foot - 1);
    }
    s.actions(r, foot, p.actions);
}
const BACK: Action = ("Esc", "Back", "@back");
const CANCEL: Action = ("Esc", "Cancel", "@back");

pub fn lists(s: &mut Sheet, id: &str) {
    let p = match id {
        "session_switch" | "session_current" | "session_gateway" | "session_build" => {
            let states = [
                "session_switch",
                "session_current",
                "session_gateway",
                "session_build",
            ];
            let cursor = s.cursor(id, &states);
            Picker {
                title: "Sessions",
                meta: "This project  ·  4",
                query: "Find by title or text",
                options: &[
                    ("  context-budget", "Previous", "session_switch"),
                    ("★ fix-flaky-test", "Current", "session_current"),
                    ("  gateway-retry", "Draft", "session_gateway"),
                    ("  build-pipeline", "2 paused", "session_build"),
                ],
                cursor,
                detail: match cursor {
                    0 => &[
                        "context-budget",
                        "18 messages",
                        "Keep pinned messages on compaction.",
                    ],
                    1 => &[
                        "fix-flaky-test",
                        "Current session",
                        "Isolate the test directory.",
                    ],
                    2 => &[
                        "gateway-retry",
                        "Unsent draft",
                        "Review the timeout policy.",
                    ],
                    _ => &[
                        "build-pipeline",
                        "2 paused tasks",
                        "Check accounts and payments.",
                    ],
                },
                tone: Focus,
                actions: match cursor {
                    0 => &[
                        ("Enter", "Resume", "browse"),
                        ("/", "Find", "sessions"),
                        BACK,
                    ],
                    1 => &[
                        ("Enter", "Return", "@back"),
                        ("/", "Find", "sessions"),
                        BACK,
                    ],
                    2 => &[
                        ("Enter", "Resume", "resumed"),
                        ("F3", "Preview", "preview"),
                        ("F4", "Branch", "branch_point"),
                        ("/", "Find", "sessions"),
                        BACK,
                    ],
                    _ => &[
                        ("Enter", "View queue", "queue"),
                        ("/", "Find", "sessions"),
                        BACK,
                    ],
                },
            }
        }
        "sessions" => Picker {
            title: "Search sessions",
            meta: "2 matches",
            query: "timeout▏",
            options: &[
                ("gateway-retry", "Message", "preview"),
                ("build-pipeline", "Message", "tasks"),
            ],
            cursor: 0,
            detail: &[
                "gateway-retry",
                "Check the gateway timeout.",
                "",
                "The backup replied after 320 ms.",
            ],
            tone: Focus,
            actions: &[
                ("Enter", "Resume", "resumed"),
                ("F3", "Preview", "preview"),
                ("F4", "Branch", "branch_point"),
                BACK,
            ],
        },
        "branch_point" => Picker {
            title: "Branch from gateway-retry",
            meta: "New session",
            query: "",
            options: &[
                ("01  Check the retry limits.", "", ""),
                ("02  Verify the payment timeout.", "", "branch_draft"),
                ("03  Compare fallback regions.", "", ""),
                ("Continue after the last answer", "", ""),
            ],
            cursor: 1,
            detail: &[
                "Keep the first turn",
                "Question 2 becomes a draft.",
                "Original chat and files stay unchanged.",
            ],
            tone: Focus,
            actions: &[("Enter", "Create branch", "branch_draft"), CANCEL],
        },
        "rewind" => Picker {
            title: "Rewind",
            meta: "1 / 2   Choose a question",
            query: "Filter questions",
            options: &[
                ("01  Trace the failure.", "", ""),
                ("02  Isolate fixtures.", "2 files", "scope"),
                ("03  Run the suite.", "", ""),
            ],
            cursor: 1,
            detail: &[
                "Before question 2",
                "2 later turns  ·  2 tracked files",
                "Check the files on disk before deciding.",
            ],
            tone: Warn,
            actions: &[("Enter", "Review scope", "scope"), CANCEL],
        },
        "scope" | "files_only" | "both" => {
            let cursor = if id == "scope" {
                0
            } else if id == "files_only" {
                1
            } else {
                2
            };
            s.key("Down", ["files_only", "both", "scope"][cursor]);
            s.key("Up", ["both", "scope", "files_only"][cursor]);
            Picker {
                title: "Rewind",
                meta: "2 / 2   Before question 2",
                query: "",
                options: &[
                    ("Chat only", "Keep files", "scope"),
                    ("Files only", "Keep chat", "files_only"),
                    ("Files and chat", "Both", "both"),
                ],
                cursor,
                detail: match cursor {
                    0 => &[
                        "Chat copy saved before rewind",
                        "Keep      fixtures.rs",
                        "Keep      tests.rs",
                        "Pause the queue and restore the draft.",
                    ],
                    1 => &[
                        "Keep the entire conversation",
                        "Restore   fixtures.rs",
                        "Remove    tests.rs",
                        "Only tracked changes can be restored.",
                    ],
                    _ => &[
                        "Restore files before chat",
                        "Restore   fixtures.rs",
                        "Remove    tests.rs",
                        "Pause the queue. Keep a chat copy.",
                    ],
                },
                tone: Warn,
                actions: &[("Enter", "Confirm", "rewound"), ("Esc", "Back", "rewind")],
            }
        }
        "working_plan" => Picker {
            title: "Plan",
            meta: "1 of 4 complete",
            query: "",
            options: &[
                ("✓  Reproduce failure", "Done", ""),
                ("   Isolate fixtures", "In review", "review_changes"),
                ("○  Run test suite", "Next", ""),
                ("○  Review results", "", ""),
            ],
            cursor: 1,
            detail: &["Isolate fixtures", "2 files proposed. Nothing written."],
            tone: Warn,
            actions: &[("Enter", "Review changes", "review_changes"), BACK],
        },
        "plan" => Picker {
            title: "Plan",
            meta: "2 of 4 complete",
            query: "",
            options: &[
                ("✓  Reproduce failure", "Done", "groups"),
                ("✓  Isolate fixtures", "Done", "diff"),
                ("   Run test suite", "Active", "progress_output"),
                ("○  Review results", "Next", "completed"),
            ],
            cursor: 2,
            detail: &[
                "Run test suite",
                "$ cargo test --lib",
                "48 tests  ·  8.2s elapsed",
            ],
            tone: Focus,
            actions: &[("Enter", "View output", "progress_output"), BACK],
        },
        "jobs" => Picker {
            title: "Background jobs",
            meta: "1 running",
            query: "",
            options: &[
                ("⠋  #04  Run tests", "8.2s", "progress_output"),
                ("✓  #03  Build docs", "4.3s", "completed"),
            ],
            cursor: 0,
            detail: &[
                "Running  ·  #04",
                "$ cargo test --lib",
                "~/Code/kazi",
                "test context::pinned ... ok",
            ],
            tone: Focus,
            actions: &[("Enter", "View output", "progress_output"), BACK],
        },
        "tasks" | "task_check" | "task_trace" | "task_gateway" => {
            let states = ["tasks", "task_check", "task_trace", "task_gateway"];
            let cursor = s.cursor(id, &states);
            Picker {
                title: "Task history",
                meta: "4 tasks",
                query: "Filter by goal or #number",
                options: &[
                    ("✓  #12  Isolate fixtures", "12.4s", "tasks"),
                    ("✗  #11  Run checks", "Failed", "task_check"),
                    ("✓  #10  Trace compaction", "1.4s", "task_trace"),
                    ("○  #09  Inspect gateway", "Stopped", "task_gateway"),
                ],
                cursor,
                detail: match cursor {
                    0 => &[
                        "#12  ·  Checks passed",
                        "2 files changed    +5  −2",
                        "cargo test --lib",
                        "48 passed  ·  0 failed",
                    ],
                    1 => &[
                        "#11  ·  Check failed",
                        "cargo test --lib",
                        "Expected 2 messages, found 1.",
                    ],
                    2 => &["#10  ·  Completed", "Pinned messages stay in context."],
                    _ => &["#09  ·  Stopped", "2 follow-ups paused."],
                },
                tone: [Good, Bad, Good, Warn][cursor],
                actions: match cursor {
                    0 => &[
                        ("Enter", "Details", "completed"),
                        ("d", "Diff", "diff"),
                        BACK,
                    ],
                    1 => &[("Enter", "Details", "receipt"), BACK],
                    2 => &[("Enter", "Read", "reading"), BACK],
                    _ => &[("Enter", "View queue", "followups"), BACK],
                },
            }
        }
        "permissions" | "perm_review" | "perm_read" | "perm_plan" | "perm_yolo" => {
            let states = [
                "perm_plan",
                "permissions",
                "perm_review",
                "perm_read",
                "perm_yolo",
            ];
            let cursor = s.cursor(id, &states);
            Picker {
                title: "Permissions",
                meta: "Session only",
                query: "",
                options: &[
                    ("Plan", "", "perm_plan"),
                    ("Edit", "", "permissions"),
                    ("Review", "Current", "perm_review"),
                    ("Read-only", "", "perm_read"),
                    ("YOLO", "", "perm_yolo"),
                ],
                cursor,
                detail: match cursor {
                    0 => &["Plan before editing", "No file writes or commands."],
                    1 => &["Apply edits immediately", "Commands still need approval."],
                    2 => &["Review edits before saving", "Commands also need approval."],
                    3 => &[
                        "Inspect without changing files",
                        "No file writes or commands.",
                    ],
                    _ => &[
                        "No prompts for commands",
                        "Allows writes and command execution.",
                        "Use only in an isolated workspace.",
                    ],
                },
                tone: if cursor == 4 { Warn } else { Focus },
                actions: &[("Enter", "Apply", "mode_applied"), CANCEL],
            }
        }
        "models" | "model_current" | "model_default" => {
            let cursor = s.cursor(id, &["model_current", "models", "model_default"]);
            Picker {
                title: "Models",
                meta: "This session",
                query: "Provider or model",
                options: &[
                    ("magpie / deepseek-chat", "Current", "model_current"),
                    ("ollama / qwen3", "Backup", "models"),
                    ("deepseek / deepseek-chat", "Default", "model_default"),
                ],
                cursor,
                detail: match cursor {
                    0 => &[
                        "Model unavailable",
                        "Disabled by magpie.",
                        "Choose another model to retry.",
                    ],
                    1 => &[
                        "Ready  ·  qwen3",
                        "Local  ·  ollama",
                        "Switching alone won't retry the task.",
                    ],
                    _ => &[
                        "Ready  ·  deepseek-chat",
                        "Remote  ·  deepseek",
                        "Switching alone won't retry the task.",
                    ],
                },
                tone: if cursor == 0 { Bad } else { Good },
                actions: match cursor {
                    0 => &[("e", "Details", "diagnostic"), CANCEL],
                    1 => &[
                        ("Enter", "Switch", "model_selected"),
                        ("Ctrl+R", "Switch & retry", "recovered"),
                        CANCEL,
                    ],
                    _ => &[
                        ("Enter", "Switch", "default_selected"),
                        ("Ctrl+R", "Switch & retry", "recovered"),
                        CANCEL,
                    ],
                },
            }
        }
        "settings" | "settings_model" | "settings_theme" | "settings_tools" | "settings_rail" => {
            let cursor = s.cursor(
                id,
                &[
                    "settings_model",
                    "settings",
                    "settings_theme",
                    "settings_tools",
                    "settings_rail",
                ],
            );
            Picker {
                title: "Settings",
                meta: "",
                query: "",
                options: &[
                    ("Model", "deepseek-chat", "settings_model"),
                    ("Permissions", "Review", "settings"),
                    ("Theme", "Ctrl+T", "settings_theme"),
                    ("Tool previews", "Compact", "settings_tools"),
                    ("Sidebar", "Ctrl+B", "settings_rail"),
                ],
                cursor,
                detail: match cursor {
                    0 => &[
                        "Model  ·  This session",
                        "magpie / deepseek-chat",
                        "Choose a provider and model.",
                    ],
                    1 => &[
                        "Review  ·  This session",
                        "Review files before writing.",
                        "Approve commands separately.",
                    ],
                    2 => &["Theme  ·  Interface", "Change the palette in place."],
                    3 => &[
                        "Compact  ·  Interface",
                        "Group finished calls.",
                        "Keep failed checks visible.",
                    ],
                    _ => &[
                        "Sidebar  ·  Interface",
                        "Plan, changes and queued tasks.",
                        "Requires at least 116 columns.",
                    ],
                },
                tone: Focus,
                actions: match cursor {
                    0 => &[("Enter", "Choose model", "models"), BACK],
                    1 => &[("Enter", "Permissions", "perm_review"), BACK],
                    2 => &[("Enter", "Next theme", "@theme"), BACK],
                    3 => &[("Enter", "Preview group", "groups"), BACK],
                    _ => &[("Enter", "View workspace", "sidebar"), BACK],
                },
            }
        }
        "receipt" => Picker {
            title: "Task #11",
            meta: "Finished  ·  2.4s",
            query: "",
            options: &[
                ("Draft a fix", "", "fix_draft"),
                ("Inspect task record", "", "tasks"),
                ("Review the diff", "", "diff"),
            ],
            cursor: 0,
            detail: &[
                "✗ Check failed",
                "$ cargo test --lib",
                "Expected 2 messages, found 1.",
                "No file changes recorded.",
            ],
            tone: Bad,
            actions: &[("Enter", "Draft a fix", "fix_draft"), BACK],
        },
        _ => unreachable!(),
    };
    picker(s, p);
}

pub fn confirm(s: &mut Sheet, id: &str) {
    let exit = id == "exit_draft";
    let r = measure(decision_header(s, "fix-flaky-test"), 76);
    let panel = center(r, r.width, if r.height >= 24 { 16 } else { 12 });
    let inner = inset(panel, 3);
    let y = panel.y + if panel.height > 12 { 2 } else { 1 };
    let x = inner.x;
    s.fill(panel, Panel);
    s.rail(panel, Warn);
    if exit {
        s.bold(x, y, Warn, "Quit kazi?");
        s.text(
            x,
            y + 2,
            Text,
            "Your draft and 1 queued message are unsaved.",
        );
        s.text(
            x,
            y + 3,
            Sub,
            "Saving enables local autosave for this chat.",
        );
        s.actions(inner, y + 5, &[("Esc", "Stay", "followups")]);
        s.actions(
            inner,
            y + 6,
            &[("Ctrl+S", "Save locally and quit", "saved")],
        );
        s.actions(
            inner,
            y + 7,
            &[("Ctrl+C", "Discard unsent work", "discarded")],
        );
    } else {
        s.bold(x, y, Warn, "Undo 2 file changes?");
        s.text(
            x,
            y + 2,
            Sub,
            "fix-flaky-test   ·   Task #12   ·   This run",
        );
        s.text(x, y + 4, Info, "Restore   src/agent/context/fixtures.rs");
        s.text(x, y + 5, Info, "Restore   src/agent/context/tests.rs");
        s.text(x, y + 7, Text, "This keeps the conversation.");
        s.actions(
            inner,
            panel.bottom() - 2,
            &[("y", "Confirm undo", "undone"), CANCEL],
        );
    }
    s.part(band(inner, y, 4), "Confirm");
}
pub fn result(s: &mut Sheet, id: &str) {
    let (title, detail, cta) = match id {
        "compacted" => (
            "Context compacted",
            "Pinned messages and your draft are still here.",
            "restored_draft",
        ),
        "saved_first" => (
            "Applied 1 of 2 files",
            "Changed fixtures.rs only. Skipped tests.rs.",
            "review_changes",
        ),
        "saved_second" => (
            "Applied 1 of 2 files",
            "Changed tests.rs only. Skipped fixtures.rs.",
            "review_changes",
        ),
        "no_write" => ("Changes discarded", "No file was written.", "working"),
        "risk_declined" => (
            "Push denied",
            "No command ran. Remote commits are unchanged.",
            "idle",
        ),
        "saved" => (
            "Session saved locally",
            "Resume from this folder with kazi -c.",
            "session_switch",
        ),
        "discarded" => (
            "Session closed",
            "The unsent draft and waiting task were discarded.",
            "idle",
        ),
        "undone" => (
            "Files restored",
            "The conversation is still available.",
            "completed",
        ),
        "rewound" => (
            "Rewind complete",
            "The task queue remains paused.",
            "rewind",
        ),
        "mode_applied" => (
            "Permission selected",
            "Only this example session changes.",
            "settings",
        ),
        "default_selected" => (
            "Model selected",
            "deepseek / deepseek-chat  ·  No tasks resent.",
            "models",
        ),
        "model_selected" => (
            "Model selected",
            "ollama / qwen3  ·  No tasks resent.",
            "models",
        ),
        "published" => (
            "Command allowed",
            "The example ends here. No remote was contacted.",
            "idle",
        ),
        _ => unreachable!(),
    };
    let r = measure(header(s, "Session", false), 72);
    let panel = center(r, r.width, 9);
    s.fill(panel, Panel);
    let x = panel.x + 2;
    let y = panel.y + 2;
    s.bold(
        x,
        y,
        if matches!(id, "risk_declined" | "no_write" | "discarded") {
            Warn
        } else {
            Good
        },
        title,
    );
    s.text(x, y + 2, Sub, detail);
    s.part(band(panel, y, 3), "Notice");
    s.actions(
        inset(panel, 2),
        y + 5,
        &[("Enter", "Continue", cta), ("Esc", "Back", "@back")],
    );
}
