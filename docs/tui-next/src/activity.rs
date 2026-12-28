use crate::{
    conversation::*,
    kit::*,
    shell::*,
    work::{finished_command, FOLLOW_UPS, REQUEST},
};

pub fn tools(s: &mut Sheet, id: &str) {
    let r = page(s, "fix-flaky-test");
    let x = r.x + INSET;
    let shell = id == "shell";
    let live = id == "parallel";
    let open = id == "expanded";
    let y = question(
        s,
        r,
        r.y,
        if shell {
            "Run the full test suite."
        } else {
            "Check the failing build and review the patch."
        },
    );
    if shell {
        s.bold(x, y, Good, "Exit 0");
        finished_command(s, band(r, y + 2, 8));
        s.actions(
            r,
            r.bottom() - 1,
            &[
                ("Enter", "View receipt", "completed"),
                ("Esc", "Back", "@back"),
            ],
        );
        return;
    }
    let a = s.bold(x, y, Text, if open { "▾  8 tools" } else { "▸  8 tools" });
    if live {
        s.text(a + 3, y, Focus, "4 running");
        s.text(a + 15, y, Muted, "4 queued");
    } else {
        s.text(a + 3, y, Good, "4 passed");
        s.text(a + 14, y, Bad, "1 failed");
        s.text(a + 25, y, Warn, "3 stopped");
    }
    s.hit(row(r, y), if open { "groups" } else { "expanded" });
    s.part(row(r, y), "ToolGroup");
    let y = y + 2;
    let p = inset(r, 2);
    let x = p.x;
    let mut count = 0;
    for (i, (label, meta)) in [
        ("Read     src/lib.rs", "48ms"),
        ("Read     src/agent.rs", "52ms"),
        ("Find     shared_dir", "61ms"),
        ("Edit     fixtures.rs", "+3 −1"),
        ("Run      cargo check", "Exit 1"),
        ("Run      cargo fmt", "Denied"),
        ("Read     build.log", "Cancelled"),
        ("Run      cargo doc", "Not started"),
    ]
    .iter()
    .enumerate()
    {
        if !live && !open && i < 4 {
            continue;
        }
        let yy = y + count;
        let (color, meta, mark) = if live {
            if i < 4 {
                (Focus, "Running", "⠋")
            } else {
                (Muted, "Queued", "○")
            }
        } else if i < 4 {
            (Good, *meta, "✓")
        } else if i == 4 {
            (Bad, *meta, "✗")
        } else {
            (Warn, *meta, "○")
        };
        s.text(x, yy, color, mark);
        s.text(x + 3, yy, Sub, label);
        s.end(p, yy, color, meta);
        count += 1;
        if !live && i == 4 {
            s.hit(row(p, yy), "receipt");
            if open {
                s.fill(row(p, yy + 1), DelBg);
                s.text(x + 3, yy + 1, Bad, "error[E0425]  shared_dir not found");
                s.hit(row(p, yy + 1), "receipt");
                count += 1;
            }
        }
    }
    s.part(band(p, y, count), "ToolRows");
    let edit = editor_area(s, r);
    if live {
        editor(
            s,
            edit,
            "",
            "busy",
            &[("Esc", "Stop", "followups"), ("v", "See results", "groups")],
        );
    } else {
        editor(
            s,
            edit,
            "",
            "idle",
            &[
                (
                    "Enter",
                    if open { "Collapse" } else { "Expand" },
                    if open { "groups" } else { "expanded" },
                ),
                ("e", "Details", "receipt"),
                ("Esc", "Back", "@back"),
            ],
        );
    }
}

pub fn queue(s: &mut Sheet, id: &str) {
    let extra = id.starts_with("added_");
    let count = if extra { 3 } else { 2 };
    let id = id.strip_prefix("added_").unwrap_or(id);
    let follow = id == "followups";
    let running = id == "queued";
    let r = if follow {
        page(s, "fix-flaky-test")
    } else {
        measure(decision_header(s, "fix-flaky-test"), 86)
    };
    let tall = r.height >= 24;
    let x = r.x;
    let y = r.y;
    if matches!(id, "queue_live" | "queue_added") {
        let added = id == "queue_added";
        s.bold(x, y, Text, "Follow-ups");
        s.end(r, y, Muted, if added { "3 queued" } else { "2 queued" });
        let items = FOLLOW_UPS;
        let len = if added { 3 } else { 2 };
        let top = y + 2;
        for (i, v) in items.iter().enumerate().take(len) {
            let yy = top + i as u16;
            s.text(x, yy, Muted, &format!("{:02}", i + 1));
            s.text(x + 4, yy, Sub, v);
            if i == 2 {
                s.end(r, yy, Good, "✓ Added");
                s.part(row(r, yy), "Notice");
            }
        }
        s.part(band(r, top, len as u16), "ChoiceList");
        if !added {
            let edit = band(r, top + 4, if tall { 5 } else { 4 });
            editor(s, edit, FOLLOW_UPS[2], "busy", &[("Esc", "Back", "@back")]);
        } else {
            s.actions(r, top + 5, &[("Esc", "Back", "@back")]);
        }
        return;
    }
    if follow {
        let y = question(s, r, y, REQUEST);
        let x = r.x + INSET;
        s.bold(x, y, Warn, "○ Task stopped");
        s.text(x, y + 1, Sub, "File changes kept. Follow-ups paused.");
        let edit = editor_area(s, r);
        let list_h = 2 + count as u16;
        let list = band(r, edit.y - list_h - 1, list_h);
        s.fill(list, Panel);
        s.rail(list, Warn);
        s.bold(x, list.y, Warn, &format!("{count} paused"));
        for (i, task) in FOLLOW_UPS.iter().take(count).enumerate() {
            s.text(
                x,
                list.y + 1 + i as u16,
                Text,
                &format!("{}  {task}", i + 1),
            );
        }
        let queue = if extra { "added_queue" } else { "queue" };
        s.part(list, "QueueLine");
        s.hit(list, queue);
        editor(
            s,
            edit,
            "Show me the diff",
            "paused",
            &[("Alt+Up", "Queue", queue), ("Esc", "Back", "@back")],
        );
        return;
    }
    s.bold(x, y, Text, "Follow-ups");
    let retry = if extra { "added_queued" } else { "queued" };
    let queue = if extra { "added_queue" } else { "queue" };
    s.end(
        r,
        y,
        Warn,
        &format!("{} paused", count - usize::from(running)),
    );
    let y = y + 2;
    for (i, task) in FOLLOW_UPS.iter().take(count).enumerate() {
        let status = if i == 0 && running {
            "Running"
        } else if i == 0 {
            "Interrupted"
        } else {
            "Paused"
        };
        s.option(
            r,
            y + i as u16,
            i == 0,
            (&format!("{:02}   {task}", i + 1), status, ""),
        );
    }
    s.part(band(r, y, count as u16), "ChoiceList");
    let y = y + count as u16 + 1;
    s.rule(r, y);
    let y = y + 2;
    s.text(x, y, Muted, "Target");
    s.text(x + 10, y, Sub, "deepseek-chat · balanced · Review");
    s.bold(
        x,
        y + 2,
        if running { Focus } else { Warn },
        if running {
            "⠋ Retrying #1 only"
        } else {
            "▲ Retrying #1 may repeat work."
        },
    );
    s.text(
        x,
        y + 3,
        Sub,
        if extra {
            "The other two tasks stay paused."
        } else {
            "The second task stays paused."
        },
    );
    s.part(band(r, y, 4), "SelectionDetail");
    let foot = y + 5;
    if running {
        s.actions(r, foot, &[("Esc", "Stop", queue)]);
    } else {
        s.actions(
            r,
            foot,
            &[("p", "Retry #1", retry), ("Esc", "Back", "@back")],
        );
    }
}

pub fn problem(s: &mut Sheet, id: &str) {
    let r = page(s, "context-budget");
    let tall = r.height >= 24;
    let x = r.x + INSET;
    let recovered = id == "recovered";
    let retry = id == "retrying";
    let partial = id == "interrupted";
    let y = question(s, r, r.y, "Which tests cover the context budget?");
    if recovered {
        s.text(
            x,
            y,
            Muted,
            "› Model unavailable   ·   HTTP 404   ·   Details",
        );
        s.hit(row(r, y), "diagnostic");
        answer(
            s,
            r,
            y + 2,
            "Run cargo test --lib context.\nThis covers compaction and pinned messages.",
        );
    } else if retry {
        s.bold(x, y, Warn, "Rate limited");
        s.end(inset(r, INSET), y, Muted, "HTTP 429");
        s.bar(x, y + 2, r.width - 2 * INSET, 2, 3, Warn);
        s.text(x, y + 4, Sub, "Retry 2 of 3 in 8 seconds.");
        s.part(band(r, y, 5), "RetryStatus");
    } else {
        let y = if partial {
            answer(s, r, y, "The first two tests cover")
        } else {
            y
        };
        let panel = band(r, y, if tall { 8 } else { 6 });
        s.fill(panel, Panel);
        s.rail(panel, Bad);
        let p = inset(panel, 2);
        let x = p.x;
        s.bold(
            x,
            y + 1,
            Bad,
            if partial {
                "✗ Response interrupted"
            } else {
                "✗ Model unavailable"
            },
        );
        if !partial {
            s.end(p, y + 1, Muted, "HTTP 404");
        }
        let yy = y + if tall { 3 } else { 2 };
        let lines = if partial {
            [
                "Some steps may have finished.",
                "Check the results before running this again.",
            ]
        } else {
            [
                "The provider disabled this model.",
                "Switch models or retry after enabling it.",
            ]
        };
        for (i, v) in lines.iter().enumerate() {
            s.text(x, yy + i as u16, Sub, v);
        }
        s.part(band(panel, y, yy + 2 - y), "FailureNote");
        let primary = if partial {
            ("t", "Review work", "receipt")
        } else {
            ("r", "Retry", "retrying")
        };
        s.actions(
            p,
            panel.bottom() - if tall { 2 } else { 1 },
            &[
                primary,
                ("m", "Model", "models"),
                ("e", "Details", "diagnostic"),
            ],
        );
    }
    let edit = editor_area(s, r);
    if retry {
        editor(
            s,
            edit,
            "",
            "retry",
            &[
                ("Esc", "Stop", "followups"),
                ("v", "See recovery", "recovered"),
            ],
        );
    } else {
        editor(
            s,
            edit,
            "",
            "idle",
            &[("Ctrl+F", "Find", "prompts"), ("F1", "Help", "help")],
        );
    }
}
