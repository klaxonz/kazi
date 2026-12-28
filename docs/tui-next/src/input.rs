//! One anchored list for discovery, completion and transcript search.
use crate::{conversation::*, kit::*, shell::*};

pub fn dock(s: &mut Sheet, id: &str) {
    let r = page(s, "fix-flaky-test");
    let tall = r.height >= 24;
    let y = r.y;
    let x = r.x;
    let completed = id.ends_with("_draft") || matches!(id, "file_two" | "file_three");
    let search = id.starts_with("prompt") || id.starts_with("search") || id == "nohits";
    let edit = editor_area(s, r);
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
        "pinned_draft" => "Run the pinned message tests",
        "budget_draft" => "Which tests cover the context budget?",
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
    let y = question(s, r, y, question_text);
    answer(
        s,
        r,
        y,
        if search {
            "The first visible sentence stays in place."
        } else {
            "We've used 24% of the 128k token budget."
        },
    );
    if completed {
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
        editor(
            s,
            edit,
            path,
            "draft",
            &[
                (
                    "Enter",
                    if path.starts_with('/') { "Run" } else { "Send" },
                    to,
                ),
                (
                    "Esc",
                    "Back",
                    if id == "restored_draft" {
                        "@back"
                    } else {
                        "restored_draft"
                    },
                ),
                ("@", "Files", "mentions"),
            ],
        );
        return;
    }
    let (title, query, opts, states): (&str, &str, &[Action], &[&str]) = match id {
        "commands" | "cmd_two" | "cmd_three" | "cmd_four" => (
            "Command",
            "/c",
            &[
                ("/context", "Inspect context usage", "context_draft"),
                ("/compact", "Summarize older messages", "compact_draft"),
                ("/copy", "Copy last answer", "copy_draft"),
                ("/cost", "Usage and cost", "cost_draft"),
            ],
            &["commands", "cmd_two", "cmd_three", "cmd_four"],
        ),
        "arguments" | "args_two" => (
            "Argument",
            "/permission re",
            &[
                ("review", "Review edits before writing", "command_draft"),
                ("read-only", "Block edits and commands", "readonly_draft"),
            ],
            &["arguments", "args_two"],
        ),
        "mentions" | "mention_tui" | "mention_cli" => (
            "Files",
            "Review @test",
            &[
                ("src/agent/context/tests.rs", "Rust", "file_draft"),
                ("src/agent/tui/tests.rs", "Rust", "file_two"),
                ("tests/cli.rs", "Rust", "file_three"),
            ],
            &["mentions", "mention_tui", "mention_cli"],
        ),
        "palette" | "palette_permission" | "palette_settings" => (
            "Command",
            "",
            &[
                ("/model", "Choose a model", "model_draft"),
                ("/permission", "Set permission mode", "arguments"),
                ("/settings", "Interface preferences", "settings_draft"),
            ],
            &["palette", "palette_permission", "palette_settings"],
        ),
        "prompts" | "prompt_pinned" | "prompt_budget" => (
            "Find",
            "",
            &[
                ("What happens when the window shrinks?", "12m", "reading"),
                ("Run the pinned message tests", "18m", "browse"),
                ("Which tests cover the context budget?", "23m", "recovered"),
            ],
            &["prompts", "prompt_pinned", "prompt_budget"],
        ),
        "search_user" | "search" | "search_answer" | "search_last" => (
            "Find",
            "pinned",
            &[
                ("Run the pinned message tests", "Prompt", "browse"),
                ("test context::pinned ... ok", "Tool", "shell"),
                ("The pinned message test passed.", "Answer", "reading"),
                ("Pinned messages stay in context.", "Answer", "browse"),
            ],
            &["search_user", "search", "search_answer", "search_last"],
        ),
        _ => ("Find", "unstaged hunks", &[], &[]),
    };
    let group = states.first().copied().unwrap_or("nohits");
    let cursor = if states.is_empty() {
        0
    } else {
        s.cursor(id, states)
    };
    let n = opts.len().max(2) as u16;
    // The query takes over the typing area. The old draft only needs one line.
    let saved = band(r, r.bottom() - crate::layout::footer_rows(s.area()) - 1, 1);
    let top = saved.y - n - if tall { 4 } else { 3 };
    let area = band(r, top, saved.y - top);
    s.fill(area, Panel);
    let p = inset(area, 1);
    let y = top + u16::from(tall);
    let x = x + 2;
    let a = s.bold(x, y, Focus, title);
    let a = s.text(a + 2, y, Text, query);
    s.text(a, y, Focus, "▏");
    if group == "mentions" {
        s.text(a + 1, y, Sub, "now");
    } else if query.is_empty() {
        s.text(
            a + 1,
            y,
            Muted,
            if search {
                "Recent questions"
            } else {
                "Filter commands"
            },
        );
    }
    if !opts.is_empty() {
        s.end(
            inset(p, 1),
            y,
            Muted,
            &format!("{} / {}", cursor + 1, opts.len()),
        );
    }
    if search && !opts.is_empty() {
        s.hit(
            row(r, y),
            if group == "prompts" {
                "search"
            } else {
                "nohits"
            },
        );
    }
    s.part(row(r, y), "Query");
    let y = y + 2;
    if opts.is_empty() {
        s.text(x, y, Sub, "No matches. Try a shorter phrase.");
        s.part(band(p, y, 1), "EmptyState");
    } else {
        for (i, &(value, hint, target)) in opts.iter().enumerate() {
            let yy = y + i as u16;
            if cursor == i {
                s.fill(row(p, yy), Selected);
                s.text(p.x + 1, yy, Focus, "›");
            }
            let a = p.x + 3;
            let tone = if cursor == i { Text } else { Sub };
            if matches!(group, "search_user" | "mentions") {
                let needle = if search { "pinned" } else { "test" };
                let pos = value.to_ascii_lowercase().find(needle).unwrap();
                let a = s.text(a, yy, tone, &value[..pos]);
                let a = s.mark(a, yy, Focus, &value[pos..pos + needle.len()]);
                s.text(a, yy, tone, &value[pos + needle.len()..]);
            } else {
                s.text(a, yy, tone, value);
            }
            // Bind short descriptions to their command, even at 210 columns.
            let offset = match group {
                "prompts" => 42,
                "mentions" => 31,
                "search_user" => 36,
                _ => 16,
            };
            s.text(a + offset, yy, Muted, hint);
            s.hit(row(p, yy), target);
        }
        s.part(band(p, y, n), "ChoiceList");
        s.key("Enter", opts[cursor].2);
    }
    let a = s.text(x, saved.y, Muted, "Draft");
    s.text(a + 2, saved.y, Sub, path);
    s.hit(saved, "restored_draft");
    s.part(saved, "SavedDraft");
    let last = r.bottom() - 1;
    let close = ("Esc", "Back", "restored_draft");
    let selected = opts.get(cursor).map_or("", |item| item.2);
    match group {
        "prompts" => {
            let reuse = ["prompt_draft", "pinned_draft", "budget_draft"][cursor];
            s.actions(
                r,
                last,
                &[("Enter", "Jump", selected), ("Tab", "Reuse", reuse), close],
            );
        }
        "search_user" => s.actions(
            r,
            last,
            &[
                (
                    "Enter",
                    "Jump",
                    if cursor == 1 { "browse" } else { selected },
                ),
                ("Ctrl+E", "Open", selected),
                ("Ctrl+U", "Clear", "prompts"),
                close,
            ],
        ),
        "nohits" => s.actions(r, last, &[("Ctrl+U", "Clear", "prompts"), close]),
        "mentions" => s.actions(r, last, &[("Tab", "Insert", selected), close]),
        _ => {
            let next = states[(cursor + 1) % states.len()];
            let label = if selected == "arguments" {
                "Choose mode"
            } else {
                "Insert"
            };
            s.actions(
                r,
                last,
                &[("Enter", label, selected), ("Tab", "Next", next), close],
            );
        }
    }
}
