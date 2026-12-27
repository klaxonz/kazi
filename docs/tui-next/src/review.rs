use crate::{kit::*, shell::*};

pub fn approval(s: &mut Sheet, id: &str) {
    let risk = id.starts_with("risk");
    let states = if risk {
        ["risk_allow", "risk_all", "risk_deny", "risk_reason_choice"]
    } else {
        ["allow", "allow_all", "deny", "reason_choice"]
    };
    let selected = states.iter().position(|&item| id == item);
    let r = header(s, if risk { "release" } else { "fix-flaky-test" }, false);
    let tall = r.height >= 24;
    let h = if tall { 18 } else { 13 };
    // Keep the request next to the decision on tall screens as well.
    let top = r.y + r.height.saturating_sub(h + 9) / 2;
    let p = band(r, (top + 8).min(r.bottom() - h - u16::from(tall)), h);
    if r.height > h + 5 {
        question(
            s,
            band(r, top, 3),
            if risk {
                "Publish my branch to the shared repository."
            } else {
                "Fix the flaky test and run the suite."
            },
        );
        answer(
            s,
            band(r, top + 4, 2),
            &[if risk {
                "The remote branch diverged from the local one."
            } else {
                "The patch is ready. I'll check it against the suite."
            }],
        );
    } else {
        s.text(
            r.x,
            r.y,
            Sub,
            if risk {
                "Remote history has diverged."
            } else {
                "Patch applied. Waiting to run the tests."
            },
        );
    }
    s.fill(p, Panel);
    let inner = inset(p, 2);
    let x = inner.x;
    let y = p.y + 1;
    let a = s.tag(x, y, OnFocus, Warn, "?");
    s.bold(a + 2, y, Text, "Run this command?");
    s.end(inner, y, Muted, "Task #12  ·  Pending");
    let c = y + if tall { 3 } else { 2 };
    s.fill(row(inner, c), Field);
    s.text(x + 1, c, Muted, "$");
    s.bold(
        x + 3,
        c,
        Text,
        if risk {
            "git push --force origin main"
        } else {
            "cargo test --lib"
        },
    );
    s.text(x + 1, c + 1, Muted, "in  ~/Code/kazi");
    let alert = c + if tall { 3 } else { 2 };
    s.fill(row(inner, alert), WarnBg);
    s.bold(
        x + 1,
        alert,
        Warn,
        if risk {
            "▲ This can overwrite commits on origin/main."
        } else {
            "▲ Runs project code with your local permissions."
        },
    );
    s.part(band(inner, c, alert - c + 1), "RiskSummary");
    let opt = alert + if tall { 2 } else { 1 };
    if matches!(id, "reason" | "risk_reason") {
        s.text(x, opt, Sub, "Reason for denying this command");
        s.fill(band(inner, opt + 1, 2), Field);
        s.text(
            x + 2,
            opt + 1,
            Text,
            if risk {
                "Keep the remote history.▏"
            } else {
                "Use the isolated runner instead.▏"
            },
        );
        s.actions(
            inner,
            p.bottom() - 2,
            &[
                (
                    "Enter",
                    "Deny with reason",
                    if risk { "risk_declined" } else { "denied" },
                ),
                ("Esc", "Back", if risk { "risk" } else { "approval" }),
            ],
        );
    } else {
        let opts = [
            (
                "y",
                "Allow once",
                if risk { "published" } else { "progress" },
            ),
            (
                "a",
                "Allow this exact command for this session",
                if risk { "published" } else { "progress" },
            ),
            ("n", "Deny", if risk { "risk_declined" } else { "denied" }),
            (
                "r",
                "Deny with a reason",
                if risk { "risk_reason" } else { "reason" },
            ),
        ];
        for (i, &(key, label, target)) in opts.iter().enumerate() {
            let yy = opt + i as u16;
            if selected == Some(i) {
                s.fill(row(inner, yy), Selected);
                s.bold(x, yy, Focus, "›");
                s.key("Enter", target);
            }
            s.bold(x + 2, yy, Focus, key);
            s.text(x + 6, yy, Text, label);
            s.hit(row(inner, yy), target);
            s.key(key, target);
        }
        s.part(band(inner, opt, 4), "DecisionList");
        s.text(
            x,
            p.bottom() - 2,
            Muted,
            if selected.is_some() {
                "↑↓ Select   Enter Confirm"
            } else {
                "↑↓ Select   No default"
            },
        );
        s.end(inner, p.bottom() - 2, Sub, "Esc Deny");
        s.key("Down", states[selected.map_or(0, |i| (i + 1) % 4)]);
        s.key("Up", states[selected.map_or(3, |i| (i + 3) % 4)]);
        s.key("Esc", if risk { "risk_declined" } else { "denied" });
    }
    s.part(row(inner, y), "ApprovalHeader");
}

// The two columns share the same hunk as the unified view. For an unequal
// change, skip lines on the shorter side until the next context line.
fn compare(
    s: &mut Sheet,
    body: Rect,
    lines: &[(&str, &str)],
    numbers: bool,
    read: bool,
    conflict: bool,
) {
    let width = (body.width - 3) / 2;
    let top = body.y + 2;
    let left = Rect::new(body.x, top, width, body.height - 2);
    let right = Rect::new(body.right() - width, top, width, body.height - 2);
    for (col, label) in [
        (left, if conflict { "On disk" } else { "Before" }),
        (right, if read { "After" } else { "Proposed" }),
    ] {
        s.fill(row(col, top), Panel);
        s.bold(col.x + 1, top, Sub, label);
    }
    let mut pos = [top + 2; 2];
    let mut old = lines[1].0.parse::<u16>().unwrap();
    for &(n, v) in &lines[1..] {
        let del = v.starts_with('-');
        let add = v.starts_with('+');
        if !del && !add {
            pos = [pos[0].max(pos[1]); 2];
        }
        for (side, col) in [left, right].iter().enumerate() {
            if (side == 0 && add) || (side == 1 && del) {
                continue;
            }
            let y = pos[side];
            let color = if add {
                Good
            } else if del {
                Bad
            } else {
                Sub
            };
            if add || del {
                s.fill(row(*col, y), if add { AddBg } else { DelBg });
            }
            if numbers {
                let old_n = old.to_string();
                s.text(col.x + 1, y, Muted, if side == 0 { &old_n } else { n });
            }
            s.text(col.x + if numbers { 5 } else { 1 }, y, color, v);
            pos[side] += 1;
        }
        if !add {
            old += 1;
        }
    }
    s.part(band(body, body.y, pos[0].max(pos[1]) - body.y), "Patch");
}

pub fn patch(s: &mut Sheet, id: &str) {
    let conflict = id == "conflict";
    let read = id.starts_with("diff");
    let two = matches!(
        id,
        "review_two" | "review_one" | "diff_two" | "diff_plain_two" | "other_two" | "none_two"
    );
    let numbers = !id.starts_with("diff_plain");
    let checked = match id {
        "review_one" | "one_first" | "conflict" => [true, false],
        "review_other" | "other_two" => [false, true],
        "review_none" | "none_two" => [false, false],
        _ => [true, true],
    };
    let count = checked.iter().filter(|v| **v).count();
    let r = header(
        s,
        if read {
            "Diff"
        } else if conflict {
            "Conflict"
        } else {
            "Review changes"
        },
        false,
    );
    let wide = s.area().width >= crate::layout::REVIEW;
    let tall = r.height >= 24;
    let y = r.y;
    let caption = if conflict {
        "Disk changed · Not applied".into()
    } else if read {
        "Task #12  /  2 files".into()
    } else {
        format!("Task #12  /  {count} of 2 selected")
    };
    s.bold(r.x, y, if conflict { Warn } else { Text }, &caption);
    if !conflict {
        s.text(r.right() - 7, y, Good, "+5");
        s.end(r, y, Bad, "−2");
    }
    let top = y + if tall { 3 } else { 2 };
    let h = r.bottom() - top - if tall { 5 } else { 3 };
    let files = if wide {
        Rect::new(r.x, top, 34, h.min(12))
    } else {
        band(r, top, 2)
    };
    let body = if wide {
        Rect::new(files.right() + 3, top, r.width - 37, h)
    } else {
        band(r, top + 3, h - 3)
    };
    s.fill(files, Panel);
    if wide {
        s.bold(
            files.x + 2,
            files.y + 1,
            Sub,
            if conflict {
                "Changed on disk"
            } else {
                "src/agent/context/"
            },
        );
    }
    let mut file_actions = if !numbers {
        ["diff_plain", "diff_plain_two"]
    } else if read {
        ["diff", "diff_two"]
    } else {
        ["review_changes", "review_two"]
    };
    let mut toggles = ["review_other", "review_one"];
    if count == 1 {
        toggles = if checked[0] {
            ["review_none", "review_two"]
        } else {
            ["review_changes", "review_none"]
        };
        if !conflict {
            file_actions = if checked[0] {
                ["one_first", "review_one"]
            } else {
                ["review_other", "other_two"]
            };
        }
    } else if count == 0 {
        toggles = ["one_first", "other_two"];
        file_actions = ["review_none", "none_two"];
    }
    for (i, file) in ["fixtures.rs", "tests.rs"]
        .iter()
        .enumerate()
        .take(if conflict { 1 } else { 2 })
    {
        let yy = files.y + if wide { 3 } else { 0 } + i as u16;
        let x = files.x;
        if i == usize::from(two) {
            s.fill(row(files, yy), Selected);
            s.bold(x + 1, yy, Focus, "›");
        }
        if !read {
            s.text(x + 3, yy, Focus, if checked[i] { "[x]" } else { "[ ]" });
            if !conflict {
                s.hit(Rect::new(x + 3, yy, 3, 1), toggles[i]);
            }
        }
        let x = x + if read { 3 } else { 7 };
        s.text(x, yy, Text, file);
        let m = files.right() - 8;
        s.text(m, yy, Good, if i == 0 { "+3" } else { "+2" });
        s.text(m + 4, yy, Bad, "−1");
        if !conflict {
            s.hit(Rect::new(x, yy, files.right() - x, 1), file_actions[i]);
        }
    }
    s.part(files, "FileList");
    let x = body.x;
    let y = body.y;
    s.bold(
        x,
        y,
        Sub,
        if two {
            "src/agent/context/tests.rs"
        } else {
            "src/agent/context/fixtures.rs"
        },
    );
    if body.width >= 64 {
        s.end(
            body,
            y,
            Muted,
            if two {
                "2 / 2"
            } else if conflict {
                "1 / 1"
            } else {
                "1 / 2"
            },
        );
    }
    let lines: &[(&str, &str)] = if two {
        &[
            ("", "@@ -52,4 +52,5 @@"),
            ("52", " fn keeps_pinned() {"),
            ("53", "-    let path = shared_dir();"),
            ("53", "+    let dir = fixture();"),
            ("54", "+    let path = dir.path();"),
            ("55", "     run_case(path);"),
            ("56", " }"),
        ]
    } else {
        &[
            ("", "@@ -18,3 +18,5 @@"),
            ("18", " fn fixture() -> TempDir {"),
            ("19", "-    shared_tempdir()"),
            ("19", "+    tempfile::Builder::new()"),
            ("20", "+        .prefix(\"kazi-\")"),
            ("21", "+        .tempdir().unwrap()"),
            ("22", " }"),
        ]
    };
    if s.area().width >= crate::layout::COMPARISON {
        compare(s, body, lines, numbers, read, conflict);
    } else {
        let y = y + if tall { 3 } else { 1 };
        for (i, (n, v)) in lines.iter().enumerate() {
            let yy = y + i as u16;
            let (c, bg) = match v.chars().next().unwrap() {
                '+' => (Good, AddBg),
                '-' => (Bad, DelBg),
                '@' => (Info, Panel),
                _ => (Sub, Base),
            };
            s.fill(row(body, yy), bg);
            if numbers {
                s.text(x + 1, yy, Muted, n);
            }
            s.text(x + if numbers { 6 } else { 1 }, yy, c, v);
        }
        s.part(band(body, body.y, y + lines.len() as u16 - body.y), "Patch");
    }
    if conflict {
        footer(
            s,
            r,
            &[
                ("r", "Reread", "one_first"),
                ("o", "Overwrite 1", "saved_first"),
                ("Esc", "Discard", "no_write"),
            ],
        );
    } else if read {
        let toggle = match (numbers, two) {
            (true, true) => "diff_plain_two",
            (true, false) => "diff_plain",
            (false, true) => "diff_two",
            _ => "diff",
        };
        footer(
            s,
            r,
            &[
                ("[", "Prev", file_actions[0]),
                ("]", "Next", file_actions[1]),
                ("n", "Numbers", toggle),
                ("Esc", "Back", "@back"),
            ],
        );
    } else {
        let label = format!("Apply {count}");
        let mut keys = vec![
            ("Space", "Toggle", toggles[usize::from(two)]),
            ("Esc", "Discard", "no_write"),
            (
                "a",
                "All",
                if two { "review_two" } else { "review_changes" },
            ),
            ("n", "None", if two { "none_two" } else { "review_none" }),
        ];
        if count > 0 {
            keys.insert(
                0,
                (
                    "Enter",
                    &label,
                    if count == 2 {
                        "approval"
                    } else if checked[0] {
                        "saved_first"
                    } else {
                        "saved_second"
                    },
                ),
            );
        }
        s.actions(r, r.bottom() - 1, &keys);
        if count == 0 {
            s.text(
                r.x,
                r.bottom() - 3,
                Warn,
                "Select at least one file to apply.",
            );
        } else if tall {
            s.text(
                r.x,
                r.bottom() - 3,
                Muted,
                "↑↓ Preview     Changes stay in memory until you apply.",
            );
        }
        s.key("Up", file_actions[0]);
        s.key("Down", file_actions[1]);
    }
}
