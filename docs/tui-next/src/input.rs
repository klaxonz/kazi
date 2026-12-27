//! One anchored list for discovery, completion and transcript search.
use crate::{kit::*, shell::*};

pub fn dock(s: &mut Sheet, id: &str) {
    let r = header(s, "fix-flaky-test", false);
    let tall = r.height >= 24;
    let y = r.y;
    let x = r.x;
    let completed = id.ends_with("_draft") || matches!(id, "file_two" | "file_three");
    let search = matches!(id, "prompts" | "search" | "nohits");
    let h = if tall { 5 } else { 3 };
    let edit = band(r, r.bottom() - h - crate::layout::footer_rows(s.area()), h);
    let path = match id {
        "file_draft" => "Review @src/agent/context/tests.rs now",
        "command_draft" => "/permission review",
        "readonly_draft" => "/permission read-only",
        "file_two" => "Review @src/agent/tui/tests.rs now",
        "file_three" => "Review @tests/cli.rs now",
        "model_draft" => "/model",
        "settings_draft" => "/settings",
        "context_draft" => "/context",
        "compact_draft" => "/compact",
        "copy_draft" => "/copy",
        "cost_draft" => "/cost",
        "prompt_draft" => "What happens when the window shrinks?",
        "restored_draft" => "Show me the diff",
        "fix_draft" => "Fix the message count and rerun cargo test --lib.",
        "branch_draft" => "Verify the payment timeout.",
        _ => "Show me the diff",
    };
    let question_text = if search {
        "What happens when the window shrinks?"
    } else {
        "Check the context budget."
    };
    question(s, band(r, y, if tall { 3 } else { 1 }), question_text);
    let y = y + if tall { 4 } else { 2 };
    answer(
        s,
        band(r, y, 2),
        &[if search {
            "Pinned messages stay in the context."
        } else {
            "The budget is 128k tokens. We've used 24%."
        }],
    );
    if completed {
        composer(s, edit, path, "draft");
        let to = match path {
            "/permission review" => "perm_review",
            "/permission read-only" => "perm_read",
            "/settings" => "settings",
            "/model" => "models",
            "/context" | "/cost" => "performance",
            "/copy" => "copied",
            "/compact" => "compacted",
            "Show me the diff" => "diff",
            _ => "working",
        };
        s.key("Enter", to);
        for hit in &mut s.hits {
            if hit.action == "working" && edit.intersects(hit.area) {
                hit.action = to.to_owned();
            }
        }
        s.actions(
            r,
            r.bottom() - 1,
            &[
                (
                    "Esc",
                    "Back",
                    if id == "restored_draft" {
                        "@back"
                    } else {
                        "restored_draft"
                    },
                ),
                ("Enter", "Continue", to),
            ],
        );
        return;
    }
    let (title, query, opts, cursor): (&str, &str, &[Action], usize) = match id {
        "commands" | "cmd_two" | "cmd_three" | "cmd_four" => (
            "Command",
            "/c",
            &[
                ("/context", "Inspect context usage", "context_draft"),
                ("/compact", "Summarize older messages", "compact_draft"),
                ("/copy", "Copy recent output", "copy_draft"),
                ("/cost", "Show token usage and costs", "cost_draft"),
            ],
            match id {
                "cmd_two" => 1,
                "cmd_three" => 2,
                "cmd_four" => 3,
                _ => 0,
            },
        ),
        "arguments" | "args_two" => (
            "Argument",
            "/permission re",
            &[
                ("review", "Review edits before writing", "command_draft"),
                ("read-only", "Block edits and commands", "readonly_draft"),
            ],
            usize::from(id == "args_two"),
        ),
        "mentions" => (
            "Files",
            "Review @test",
            &[
                ("src/agent/context/tests.rs", "Rust", "file_draft"),
                ("src/agent/tui/tests.rs", "Rust", "file_two"),
                ("tests/cli.rs", "Rust", "file_three"),
            ],
            0,
        ),
        "palette" => (
            "Command",
            "mod",
            &[
                ("/model", "Switch, test or save a model", "model_draft"),
                ("/permission", "Set permission mode", "arguments"),
                (
                    "/settings",
                    "Change interface preferences",
                    "settings_draft",
                ),
            ],
            0,
        ),
        "prompts" => (
            "Find",
            "",
            &[
                ("What happens when the window shrinks?", "12m", "reading"),
                ("Run the pinned message tests", "18m", "browse"),
                ("Which tests cover the context budget?", "23m", "long"),
            ],
            0,
        ),
        "search" => (
            "Find",
            "pinned",
            &[
                ("You      Run the pinned message tests", "1", "browse"),
                ("Tool     test context::pinned ... ok", "2", "shell"),
                ("Answer   The pinned message test passed.", "3", "reading"),
                ("Answer   Pinned messages stay in context.", "4", "long"),
            ],
            1,
        ),
        _ => ("Find", "unstaged hunks", &[], 0),
    };
    let n = opts.len().max(2) as u16;
    let top = edit.y - n - if tall { 4 } else { 2 };
    let area = band(r, top, edit.y - top);
    s.fill(area, Panel);
    let p = inset(area, 1);
    let y = top + u16::from(tall);
    let x = x + 2;
    let a = s.bold(x, y, Focus, title);
    let a = s.text(a + 2, y, Text, query);
    s.text(a, y, Focus, "▏");
    if id == "mentions" {
        s.text(a + 1, y, Sub, "now");
    } else if query.is_empty() {
        s.text(a + 1, y, Muted, "Search this conversation");
    }
    let meta = if opts.is_empty() {
        "0 results".into()
    } else if id == "prompts" {
        "Recent questions".into()
    } else {
        format!("{} / {}", cursor + 1, opts.len())
    };
    s.end(inset(r, 2), y, Muted, &meta);
    if search {
        s.hit(row(r, y), if id == "prompts" { "search" } else { "nohits" });
    }
    s.part(row(r, y), "Query");
    let y = y + if tall { 2 } else { 1 };
    if opts.is_empty() {
        s.text(x, y, Sub, "No matches in this conversation.");
        s.link(x, y + 1, Focus, "Ctrl+U  Clear search", "prompts");
        s.part(band(p, y, 2), "EmptyState");
    } else {
        for (i, item) in opts.iter().enumerate() {
            let yy = y + i as u16;
            if matches!(id, "search" | "mentions") {
                if cursor == i {
                    s.fill(row(p, yy), Selected);
                    s.text(p.x + 1, yy, Focus, "›");
                }
                let needle = if id == "search" { "pinned" } else { "test" };
                let pos = item.0.to_ascii_lowercase().find(needle).unwrap();
                let a = s.text(p.x + 3, yy, Sub, &item.0[..pos]);
                let a = s.mark(a, yy, Focus, &item.0[pos..pos + needle.len()]);
                s.text(a, yy, Sub, &item.0[pos + needle.len()..]);
                s.end(inset(p, 1), yy, Muted, item.1);
                s.hit(row(p, yy), item.2);
            } else {
                s.option(p, yy, cursor == i, *item);
            }
        }
        s.part(band(p, y, n), "ChoiceList");
        s.key("Enter", opts[cursor].2);
    }
    s.fill(edit, Field);
    let a = s.text(x, edit.y + h / 2, Muted, "Draft");
    s.text(a + 2, edit.y + h / 2, Sub, path);
    s.hit(edit, "restored_draft");
    s.part(edit, "SavedDraft");
    let last = r.bottom() - 1;
    let close = ("Esc", "Close", "restored_draft");
    match id {
        "arguments" | "args_two" => s.actions(
            r,
            last,
            &[
                (
                    "Tab",
                    "Next",
                    if cursor == 0 { "args_two" } else { "arguments" },
                ),
                ("Enter", "Insert", opts[cursor].2),
                close,
            ],
        ),
        "commands" | "cmd_two" | "cmd_three" | "cmd_four" => {
            let next = ["cmd_two", "cmd_three", "cmd_four", "commands"][cursor];
            s.actions(
                r,
                last,
                &[
                    ("Tab", "Next", next),
                    ("Enter", "Insert", opts[cursor].2),
                    close,
                ],
            );
            s.key(
                "Up",
                ["cmd_four", "commands", "cmd_two", "cmd_three"][cursor],
            );
            s.key("Down", next);
        }
        "mentions" => s.actions(r, last, &[("Tab", "Insert", "file_draft"), close]),
        "prompts" => s.actions(
            r,
            last,
            &[
                ("Enter", "Jump", "reading"),
                ("Tab", "Reuse", "prompt_draft"),
                ("Ctrl+R", "Sessions", "sessions"),
                close,
            ],
        ),
        "search" => s.actions(
            r,
            last,
            &[
                ("Enter", "Jump", "browse"),
                ("Ctrl+E", "Open", "shell"),
                ("Ctrl+U", "Clear", "prompts"),
                close,
            ],
        ),
        "nohits" => s.actions(r, last, &[("Ctrl+U", "Clear", "prompts"), close]),
        _ => s.actions(r, last, &[("Enter", "Insert", "model_draft"), close]),
    }
}
