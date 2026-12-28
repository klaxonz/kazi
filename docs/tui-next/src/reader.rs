use crate::{conversation::*, kit::*, shell::*};

fn code(s: &mut Sheet, r: Rect, numbered: bool, full: bool) {
    let p = inset(r, 2);
    let x = p.x;
    let y = p.y;
    s.fill(r, Panel);
    s.bold(x, y, Info, "rust");
    if full {
        s.end(p, y, Muted, "Match 1 / 4");
    } else {
        s.link(p.right() - 12, y, Sub, "Open", "reader");
        s.link(p.right() - 4, y, Sub, "Copy", "copied");
    }
    let y = y + if r.height > 6 { 2 } else { 1 };
    let lines = if full {
        &[
            "fn pinned(rows: &[Row]) -> bool {",
            "    rows.iter().any(|row| row.pinned)",
            "}",
            "",
            "#[test]",
            "fn keeps_pinned() {",
            "    assert!(pinned(&rows));",
            "}",
        ][..]
    } else {
        &["if let Some(row) = rows.last() {", "    show(row);", "}"][..]
    };
    for (i, line) in lines.iter().enumerate() {
        let y = y + i as u16;
        let mut a = x;
        if numbered {
            s.text(x, y, Muted, &(i + 1).to_string());
            a += 4;
        }
        if let Some(rest) = line.strip_prefix("fn ") {
            let (name, args) = rest.split_once('(').unwrap();
            a = s.text(a, y, Focus, "fn ");
            let a = if i == 0 {
                s.mark(a, y, Info, name)
            } else {
                s.text(a, y, Info, name)
            };
            s.text(a, y, Sub, &format!("({args}"));
        } else if let Some(rest) = line.strip_prefix("if let ") {
            a = s.text(a, y, Focus, "if let ");
            s.text(a, y, Text, rest);
        } else {
            s.text(a, y, if i == 4 { Warn } else { Sub }, line);
        }
    }
    s.part(r, "Code");
}
pub fn reading(s: &mut Sheet, id: &str) {
    if matches!(id, "reader" | "code_plain") {
        let r = title(s, "Code", "context/tests.rs", "@back");
        code(s, band(r, r.y, 12), id != "code_plain", true);
        footer(
            s,
            r,
            &[
                (
                    "n",
                    "Numbers",
                    if id == "reader" {
                        "code_plain"
                    } else {
                        "reader"
                    },
                ),
                ("c", "Copy", "copied"),
                ("Esc", "Back", "@back"),
            ],
        );
        return;
    }
    let r = page(s, "context-budget");
    let tall = r.height >= 24;
    let x = r.x + INSET;
    let y = r.y;
    question(s, r, y, "缩小终端时，如何保留阅读位置？");
    if tall {
        s.text(x, y + 2, Sub, "先记下消息编号和段落内的位置。");
        s.text(x, y + 3, Sub, "窗口变化后重新折行，再对齐原文。");
        s.text(x, y + 5, Good, "✓");
        s.text(x + 3, y + 5, Sub, "切换主题，检查阅读位置");
        s.text(x, y + 6, Muted, "○");
        s.text(x + 3, y + 6, Text, "缩小窗口，核对中英文混排与代码缩进");
    }
    let y = y + if tall { 8 } else { 3 };
    if r.width >= 70 {
        for (i, (title, path, expected)) in [
            ("场景", "文件", "预期结果"),
            ("缩放", "transcript/render.rs", "同一条消息"),
            ("返回", "tui/reader.rs", "保留原始草稿"),
        ]
        .iter()
        .enumerate()
        {
            let yy = y + i as u16 + u16::from(i > 0);
            let c = if i == 0 { Muted } else { Sub };
            s.text(x, yy, c, title);
            s.text(x + 14, yy, c, path);
            s.text(x + 48, yy, c, expected);
        }
        s.rule(r, y + 1);
        s.part(band(r, y, 4), "DataTable");
    } else {
        s.text(x, y, Sub, "缩放   transcript/render.rs");
        s.text(x, y + 1, Muted, "结果   同一条消息");
        s.text(x, y + 2, Sub, "返回   tui/reader.rs");
        s.text(x, y + 3, Muted, "结果   保留原始草稿");
        s.part(band(r, y, 4), "DataTable");
    }
    let y = y + 5;
    code(s, band(r, y, if tall { 6 } else { 5 }), true, false);
    let actions = [
        ("b", "Open code", "reader"),
        ("c", "Copy", "copied"),
        ("Esc", "Back", "@back"),
    ];
    if tall {
        let edit = editor_area(s, r);
        let area = if edit.y > y + 6 {
            edit
        } else {
            band(r, r.bottom() - 5, 5)
        };
        editor(s, area, "", "idle", &actions);
    } else {
        s.actions(r, r.bottom() - 1, &actions);
    }
}

pub fn browse(s: &mut Sheet, id: &str) {
    let preview = id == "preview";
    let resumed = id == "resumed";
    let copied = id == "copied";
    let r = page(
        s,
        if preview {
            "Preview"
        } else if resumed {
            "gateway-retry"
        } else {
            "context-budget"
        },
    );
    let x = r.x;
    let y = r.y;
    if preview || resumed {
        s.bold(
            x,
            y,
            if preview { Warn } else { Focus },
            if preview {
                "Read-only preview"
            } else {
                "Session resumed"
            },
        );
        s.end(
            r,
            y,
            Muted,
            if preview {
                "gateway-retry   ·   1 match"
            } else {
                "2 messages"
            },
        );
        let prompt = "Check the gateway timeout.";
        let next = question(s, r, y + 2, prompt);
        if preview {
            let (prefix, _) = prompt.split_once("timeout").unwrap();
            s.highlight(Rect::new(
                x + INSET + cols(prefix),
                y + 2,
                cols("timeout"),
                1,
            ));
        }
        answer(
            s,
            r,
            next,
            "The primary provider timed out.\nThe backup replied after 320 ms.",
        );
        if preview {
            footer(
                s,
                r,
                &[
                    ("Enter", "Resume", "resumed"),
                    ("F4", "Branch", "branch_point"),
                    ("Esc", "Back", "@back"),
                ],
            );
        } else {
            editor(
                s,
                editor_area(s, r),
                "",
                "idle",
                &[
                    ("Ctrl+F", "Find", "search"),
                    ("Ctrl+R", "Sessions", "sessions"),
                ],
            );
        }
        return;
    }
    let edit = editor_area(s, r);
    let y = question(s, r, y, "Run the pinned message tests.");
    let tool = row(r, y);
    if !copied {
        s.fill(tool, Selected);
    }
    s.bold(r.x, y, Focus, "›");
    s.text(r.x + INSET, y, Sub, "cargo test --lib pinned");
    s.end(inset(r, INSET), y, Good, "✓ 140ms");
    s.part(tool, "ToolRows");
    s.hit(tool, "shell");
    let y = answer(
        s,
        r,
        y + MESSAGE_GAP + 1,
        "The test passed. Pinned messages are retained.",
    );
    let y = question(
        s,
        r,
        y + TURN_GAP - MESSAGE_GAP,
        "What happens when the window shrinks?",
    );
    answer(s, r, y, "The first visible sentence stays in place.");
    let dock = crate::dock::Dock::new(s, edit, "Composer");
    dock.prompt(
        s,
        "Ask a follow-up",
        if copied { "Show me the diff." } else { "" },
    );
    let status = dock.status;
    if copied {
        s.bold(status.x, status.y, Good, "✓ Copied");
        crate::dock::right(s, status, ("Enter", "Send", "progress"));
        s.key("Esc", "@back");
        s.part(row(status, status.y), "Notice");
    } else {
        for i in r.y..edit.y - 1 {
            s.text(
                r.right() - 1,
                i,
                if i >= r.y + 5 && i < r.y + 9 {
                    Sub
                } else {
                    Rule
                },
                "│",
            );
        }
        s.key("i", "draft");
        s.key("y", "copied");
        s.hit(dock.input, "draft");
        crate::dock::hint(s, status.x, status.y, ("Enter", "Open", "shell"));
        let start = s.end(status, status.y, Focus, "↓ 42 new");
        let latest = Rect::new(start, status.y, 8, 1);
        s.hit(latest, "completed");
        s.key("Ctrl+End", "completed");
        s.part(latest, "Latest");
    }
}

pub fn info(s: &mut Sheet, id: &str) {
    if id == "diagnostic" {
        let r = title(s, "Error details", "HTTP 404", "@back");
        let x = r.x;
        let y = r.y;
        s.bold(x, y, Bad, "Model unavailable");
        s.text(x, y + 2, Muted, "Provider    magpie");
        s.text(x, y + 3, Muted, "Model       deepseek-chat");
        let panel = band(r, y + 5, 6);
        s.fill(panel, Panel);
        for (i, t) in [
            "{",
            "  \"code\": \"model_disabled\",",
            "  \"message\": \"Model disabled by provider.\"",
            "}",
        ]
        .iter()
        .enumerate()
        {
            s.text(x + 2, y + 6 + i as u16, Sub, t);
        }
        s.part(panel, "RawOutput");
        footer(
            s,
            r,
            &[
                ("m", "Models", "models"),
                ("c", "Copy", "copied"),
                ("Esc", "Back", "@back"),
            ],
        );
    } else if id == "performance" {
        let r = title(s, "Usage", "Current session", "@back");
        let x = r.x;
        let y = r.y;
        let wide = r.width >= 78;
        use crate::dock::session::{tokens, LIMIT, PERCENT, USED};
        s.bold(x, y, Text, "Context used");
        s.end(
            r,
            y,
            Sub,
            &format!("{} / {}  ·  {PERCENT}%", tokens(USED), tokens(LIMIT)),
        );
        if r.height > 20 {
            s.text(
                x,
                y + 3,
                Muted,
                &format!("{} tokens remaining", tokens(LIMIT - USED)),
            );
        }
        s.bar(x, y + 2, r.width, PERCENT, 100, Focus);
        s.part(band(r, y, 3), "Meter");
        let y = y + if r.height > 20 { 6 } else { 4 };
        for (i, (name, ok, first, rate, cost)) in [
            ("Model", "Success", "First", "Speed", "Cost"),
            (
                crate::dock::session::MODEL,
                "3 / 3",
                "320ms",
                "70 t/s",
                crate::dock::session::TOTAL_COST,
            ),
            ("ollama/qwen3", "1 / 1", "1.2s", "24 t/s", "Unpriced"),
            ("magpie/primary", "0 / 1", "-", "-", "Unpriced"),
        ]
        .iter()
        .enumerate()
        {
            let yy = y + i as u16 * 2;
            let c = if i == 0 { Muted } else { Text };
            if i == 0 {
                s.rule(r, yy + 1);
            }
            s.text(x, yy, c, name);
            s.text(x + 19, yy, c, ok);
            s.text(x + if wide { 36 } else { 29 }, yy, c, first);
            if wide {
                s.text(x + 48, yy, c, rate);
            }
            s.end(r, yy, c, cost);
        }
        s.part(band(r, y, 7), "DataTable");
        footer(s, r, &[("m", "Models", "models"), ("Esc", "Back", "@back")]);
    } else {
        let cmds = id == "help_commands";
        let r = title(
            s,
            "Help",
            if cmds {
                "Commands"
            } else {
                "Keyboard shortcuts"
            },
            "@back",
        );
        let table: &[Action] = if cmds {
            &[
                ("/model", "Change your model", "models"),
                ("/permission", "Review permissions", "permissions"),
                ("/plan", "Show steps", "plan"),
                ("/tasks", "Browse task history", "tasks"),
                ("/jobs", "View background jobs", "jobs"),
                ("/diff", "Review changes", "diff"),
                ("/queue", "Edit waiting messages", "queue"),
                ("/rewind", "Go back to a question", "rewind"),
                ("/undo", "Restore files", "undo"),
                ("/settings", "Edit interface settings", "settings"),
            ]
        } else {
            &[
                ("Ctrl+R", "Switch sessions", "session_switch"),
                ("Ctrl+K", "Search commands", "palette"),
                ("Ctrl+F", "Find in conversation", "prompts"),
                ("Ctrl+B", "Toggle workspace", "progress"),
                ("Ctrl+P", "Change permissions", "permissions"),
                ("Ctrl+O", "Toggle tool details", "expanded"),
                ("Ctrl+T", "Cycle themes", "@theme"),
                ("Alt+Up", "Manage follow-ups", "queue"),
                ("F2", "Open settings", "settings"),
                ("Esc", "Go back", "@back"),
            ]
        };
        let step = if r.height > 23 { 2 } else { 1 };
        for (i, &(key, label, action)) in table.iter().enumerate() {
            let yy = r.y + i as u16 * step;
            s.bold(r.x, yy, Focus, key);
            s.text(r.x + 18, yy, Sub, label);
            if r.width >= 78 {
                s.end(r, yy, Muted, "›");
            }
            s.hit(row(r, yy), action);
        }
        s.part(band(r, r.y, step * 10), "KeyMap");
        footer(
            s,
            r,
            &[
                (
                    "Tab",
                    if cmds { "Shortcuts" } else { "Commands" },
                    if cmds { "help" } else { "help_commands" },
                ),
                ("Esc", "Back", "@back"),
            ],
        );
    }
}
