use crate::{kit::*, shell::*, work::command};

pub fn tools(s: &mut Sheet, id: &str) {
    let r = header(s, "fix-flaky-test", false);
    let tall = r.height >= 24;
    let x = r.x;
    let y = r.y;
    let shell = id == "shell";
    let live = id == "parallel";
    let open = id == "expanded";
    question(
        s,
        band(r, y, if tall { 3 } else { 1 }),
        if shell {
            "Run the full test suite."
        } else {
            "Check the failing build and review the patch."
        },
    );
    let y = y + if tall { 5 } else { 2 };
    if shell {
        s.bold(x, y, Good, "✓ Finished");
        s.end(r, y, Muted, "Exit 0 · 5 lines");
        command(s, band(r, y + 2, 8), true);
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
    let y = y + if tall { 3 } else { 2 };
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
    let edit_h = if tall { 5 } else { 3 };
    let edit = band(r, r.bottom() - edit_h - if tall { 2 } else { 1 }, edit_h);
    composer(s, edit, "", if live { "busy" } else { "idle" });
    if live {
        s.actions(
            r,
            r.bottom() - 1,
            &[("Esc", "Stop", "followups"), ("v", "See results", "groups")],
        );
    } else {
        s.actions(
            r,
            r.bottom() - 1,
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
    let follow = id == "followups";
    let running = id == "queued";
    let r = header(s, "fix-flaky-test", false);
    let tall = r.height >= 24;
    let x = r.x;
    let y = r.y;
    if matches!(id, "queue_live" | "queue_added") {
        let added = id == "queue_added";
        s.bold(x, y, Text, "Follow-ups");
        s.end(r, y, Focus, if added { "3 waiting" } else { "2 waiting" });
        s.text(x, y + 2, Sub, "Waiting for the current task to finish.");
        let items = [
            "01  Update test notes",
            "02  Run clippy",
            "03  Summarize the results",
        ];
        let len = if added { 3 } else { 2 };
        for (i, v) in items.iter().enumerate().take(len) {
            s.option(
                r,
                y + 4 + i as u16,
                i == len - 1,
                (v, if i == 2 { "Just added" } else { "Waiting" }, ""),
            );
        }
        s.part(band(r, y + 4, len as u16), "ChoiceList");
        s.text(x, y + 8, Muted, "Target");
        s.text(x + 10, y + 8, Sub, "deepseek-chat · balanced · Review");
        if !added {
            composer(
                s,
                band(
                    r,
                    r.bottom() - if tall { 9 } else { 6 },
                    if tall { 5 } else { 3 },
                ),
                "Summarize the results",
                "busy",
            );
            footer(
                s,
                r,
                &[("Enter", "Queue", "queue_added"), ("Esc", "Back", "@back")],
            );
        } else {
            s.bold(x, y + 10, Good, "✓ Added to the queue");
            s.part(band(r, y + 10, 1), "Notice");
            footer(s, r, &[("Esc", "Back", "@back")]);
        }
        return;
    }
    if follow {
        question(
            s,
            band(r, y, if tall { 3 } else { 1 }),
            "Review both handlers.",
        );
        let y = y + if tall { 5 } else { 2 };
        s.bold(x, y, Warn, "○ Task stopped");
        s.text(
            x,
            y + 1,
            Sub,
            "Waiting tasks were paused. Your draft is safe.",
        );
        let h = if tall { 5 } else { 3 };
        let edit = band(r, r.bottom() - h - crate::layout::footer_rows(s.area()), h);
        let list = band(r, edit.y - 6, 5);
        s.fill(list, Panel);
        s.rail(list, Warn);
        s.bold(x + 2, list.y + 1, Warn, "2 paused");
        s.end(inset(r, 2), list.y + 1, Sub, "Alt+Up Manage");
        s.text(x + 2, list.y + 2, Text, "1  Check accounts.");
        s.text(x + 2, list.y + 3, Text, "2  Check payments.");
        s.part(list, "QueueLine");
        s.hit(list, "queue");
        composer(s, edit, "Summarize the results.", "paused");
        s.actions(
            r,
            r.bottom() - 1,
            &[
                ("Enter", "Send now", "progress"),
                ("Alt+Up", "Queue", "queue"),
                ("Esc", "Back", "@back"),
            ],
        );
        return;
    }
    s.bold(x, y, Text, "Follow-ups");
    s.end(r, y, Warn, if running { "1 paused" } else { "2 paused" });
    let y = y + if tall { 4 } else { 2 };
    s.option(
        r,
        y,
        true,
        (
            "01   Check accounts.",
            if running { "Running" } else { "Interrupted" },
            "queued",
        ),
    );
    s.option(
        r,
        y + 1,
        false,
        ("02   Check payments.", "Waiting", "followups"),
    );
    s.part(band(r, y, 2), "ChoiceList");
    let y = y + if tall { 5 } else { 4 };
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
    s.text(x, y + 3, Sub, "The second task stays paused.");
    s.part(band(r, y, 4), "SelectionDetail");
    if running {
        footer(
            s,
            r,
            &[("Esc", "Stop", "queue"), ("Enter", "View task", "progress")],
        );
    } else {
        footer(
            s,
            r,
            &[("p", "Retry #1", "queued"), ("Esc", "Back", "@back")],
        );
    }
}

pub fn problem(s: &mut Sheet, id: &str) {
    let r = header(s, "context-budget", false);
    let tall = r.height >= 24;
    let x = r.x;
    let y = r.y;
    let recovered = id == "recovered";
    let retry = id == "retrying";
    let partial = id == "interrupted";
    question(
        s,
        band(r, y, if tall { 3 } else { 1 }),
        "Which tests cover the context budget?",
    );
    let y = y + if tall { 5 } else { 3 };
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
            band(r, y + 3, 3),
            &[
                "Run cargo test --lib context.",
                "This covers compaction and pinned messages.",
            ],
        );
    } else if retry {
        s.bold(x, y, Warn, "Rate limited");
        s.end(r, y, Muted, "HTTP 429");
        s.bar(x, y + 2, r.width, 2, 3, Warn);
        s.text(x, y + 4, Sub, "Retry 2 of 3 in 8 seconds.");
        s.part(band(r, y, 5), "RetryStatus");
    } else {
        if partial {
            answer(s, band(r, y, 2), &["The first two tests cover"]);
        }
        let y = y + if partial { 3 } else { 0 };
        let panel = band(r, y, if tall { 9 } else { 6 });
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
        s.end(
            p,
            y + 1,
            Muted,
            if partial { "Stream closed" } else { "HTTP 404" },
        );
        let yy = y + if tall { 3 } else { 2 };
        let lines = if partial {
            [
                "The stream ended after a partial reply.",
                "Review what ran before repeating this task.",
            ]
        } else {
            [
                "This model is disabled for this provider.",
                "Choose another model or enable it and retry.",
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
    let h = if tall { 5 } else { 3 };
    composer(
        s,
        band(r, r.bottom() - h - crate::layout::footer_rows(s.area()), h),
        "",
        if retry { "retry" } else { "idle" },
    );
    if retry {
        s.actions(
            r,
            r.bottom() - 1,
            &[
                ("Esc", "Stop", "followups"),
                ("v", "See recovery", "recovered"),
            ],
        );
    } else {
        s.actions(
            r,
            r.bottom() - 1,
            &[
                ("Ctrl+R", "Sessions", "session_switch"),
                ("F2", "Settings", "settings"),
            ],
        );
    }
}
