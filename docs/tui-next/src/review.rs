use crate::{kit::*, shell::*, work::FILES};

pub fn approval(s: &mut Sheet, id: &str) {
    let risk = id.starts_with("risk");
    let states = if risk {
        ["risk_allow", "risk_all", "risk_deny", "risk_reason_choice"]
    } else {
        ["allow", "allow_all", "deny", "reason_choice"]
    };
    let selected = states.iter().position(|&item| id == item);
    let page = decision_header(s, if risk { "release" } else { "fix-flaky-test" });
    let roomy = page.height >= 24;
    let p = center(page, 80, if roomy { 21 } else { 16 });
    let inner = inset(p, if roomy { 3 } else { 2 });
    let x = inner.x;
    let y = p.y + if roomy { 2 } else { 1 };
    s.fill(p, Panel);
    if risk {
        s.rail(p, Warn);
    }
    s.bold(
        x,
        y,
        if risk { Warn } else { Text },
        if risk {
            "Allow force push?"
        } else {
            "Run tests?"
        },
    );
    s.end(inner, y, Muted, "Task #12  ·  Pending");
    s.part(row(inner, y), "ApprovalHeader");

    let c = y + 2;
    s.fill(band(inner, c, 2), Field);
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
    s.text(x + 3, c + 1, Sub, "~/Code/kazi");
    let alert = c + 3;
    if risk {
        s.fill(row(inner, alert), WarnBg);
    }
    let note = if risk {
        "▲ May overwrite commits on origin/main."
    } else {
        "▲ Runs project code with your local permissions."
    };
    s.bold(x + 1, alert, if risk { Warn } else { Sub }, note);
    s.part(band(inner, c, 4), "RiskSummary");

    let opt = alert + if roomy { 3 } else { 2 };
    let foot = p.bottom() - if roomy { 3 } else { 2 };
    let deny = if risk { "risk_declined" } else { "denied" };
    if matches!(id, "reason" | "risk_reason") {
        s.bold(x, opt, Text, "Reason for denial");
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
            foot,
            &[
                ("Enter", "Deny with reason", deny),
                ("Esc", "Back", if risk { "risk" } else { "approval" }),
            ],
        );
    } else {
        let allow = if risk { "published" } else { "progress" };
        let opts = [
            ("y", "Allow once", allow),
            ("a", "Allow for this session", allow),
            ("n", "Deny", deny),
            (
                "r",
                "Deny with a reason",
                if risk { "risk_reason" } else { "reason" },
            ),
        ];
        let gap = u16::from(roomy);
        for (i, &(key, label, target)) in opts.iter().enumerate() {
            let yy = opt + i as u16 + if i >= 2 { gap } else { 0 };
            let chosen = selected == Some(i);
            if chosen {
                s.fill(row(inner, yy), Selected);
                s.bold(x, yy, Focus, "›");
                s.key("Enter", target);
            }
            s.bold(x + 2, yy, if chosen { Focus } else { Sub }, key);
            let mut end = s.text(x + 5, yy, Text, label);
            if i == 1 {
                end = s.text(end + 2, yy, Muted, "Same command & folder");
            }
            // Pointer hits start at the key and stop at the end of the label.
            s.hit(Rect::new(x + 2, yy, end - x - 2, 1), target);
            s.key(key, target);
        }
        s.part(band(inner, opt, 4 + gap), "DecisionList");
        s.text(x, foot, Muted, "↑↓ Choose");
        if let Some(i) = selected {
            let hint = ["Allow once", "Allow in session", "Deny", "Add reason"][i];
            s.actions(
                Rect::new(x + 13, foot, inner.width - 23, 1),
                foot,
                &[("Enter", hint, opts[i].2)],
            );
        } else {
            s.text(x + 13, foot, Muted, "No default");
        }
        s.link(inner.right() - 8, foot, Sub, "Esc Deny", deny);
        s.key("Down", states[selected.map_or(0, |i| (i + 1) % 4)]);
        s.key("Up", states[selected.map_or(3, |i| (i + 3) % 4)]);
        s.key("Esc", deny);
    }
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
    let r = if read {
        header(s, "Diff", false)
    } else if conflict {
        decision_header(s, "Conflict")
    } else {
        decision_header(s, "Review changes")
    };
    let wide = s.area().width >= crate::layout::REVIEW;
    let tall = r.height >= 24;
    let y = r.y;
    let caption = if conflict {
        "Disk changed. Nothing written.".into()
    } else if read {
        "2 files changed".into()
    } else {
        format!("{count} of 2 selected")
    };
    let end = s.bold(r.x, y, if conflict { Warn } else { Text }, &caption);
    if !conflict && count > 0 {
        let mut x = s.text(
            end + 3,
            y,
            Good,
            match checked {
                [true, true] => "+5",
                [true, false] => "+3",
                _ => "+2",
            },
        );
        x = s.text(x + 2, y, Bad, if count == 2 { "−2" } else { "−1" });
        debug_assert!(x < r.right() - 9);
    }
    s.end(r, y, Muted, "Task #12");

    let top = y + 2;
    let left = if wide { 34 } else { r.width };
    let files = Rect::new(
        r.x,
        top,
        left,
        if wide {
            6
        } else if conflict {
            1
        } else {
            2
        },
    );
    let body = if wide {
        Rect::new(files.right() + 3, top, r.width - 37, r.bottom() - top - 3)
    } else {
        band(r, files.bottom() + 1, r.bottom() - files.bottom() - 4)
    };
    s.fill(files, Panel);
    if wide {
        s.bold(
            files.x + 2,
            top,
            Sub,
            if conflict { "Changed on disk" } else { "Files" },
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
    let all = if two { "review_two" } else { "review_changes" };
    let none = if two { "none_two" } else { "review_none" };
    if wide && !read && !conflict {
        s.actions(
            Rect::new(files.right() - 17, top, 17, 1),
            top,
            &[("a", "All", all), ("n", "None", none)],
        );
    }
    for (i, &(file, add, del)) in FILES.iter().enumerate().take(if conflict { 1 } else { 2 }) {
        let yy = top + if wide { 2 } else { 0 } + i as u16;
        let x = files.x;
        if i == usize::from(two) {
            s.fill(row(files, yy), Selected);
            s.bold(x + 1, yy, Focus, "›");
        }
        if !read && !conflict {
            s.text(
                x + 3,
                yy,
                if checked[i] { Focus } else { Muted },
                if checked[i] { "[x]" } else { "[ ]" },
            );
            s.hit(Rect::new(x + 3, yy, 3, 1), toggles[i]);
        }
        let x = x + if read || conflict { 3 } else { 7 };
        s.text(x, yy, if i == usize::from(two) { Text } else { Sub }, file);
        let m = files.right() - 8;
        s.text(m, yy, Good, add);
        s.text(m + 4, yy, Bad, del);
        if !conflict {
            s.hit(Rect::new(x, yy, files.right() - x, 1), file_actions[i]);
        }
    }
    s.part(files, "FileList");
    let x = body.x;
    let y = body.y;
    let x_file = s.text(x, y, Muted, "src/agent/context/");
    s.bold(x_file, y, Text, FILES[usize::from(two)].0);
    let state = if read {
        if two {
            "2 / 2"
        } else {
            "1 / 2"
        }
    } else if conflict {
        "Not applied"
    } else if checked[usize::from(two)] {
        "Included"
    } else {
        "Excluded"
    };
    s.end(body, y, Muted, state);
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
        let y = y + if tall { 2 } else { 1 };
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
    // Keep action keys at a stable distance below either file. Short diffs
    // should not detach the decision from its evidence on a tall screen.
    let foot = (body.y + if tall { 13 } else { 11 }).min(r.bottom() - 1);
    let hint_y = foot - 2;
    if conflict {
        s.text(r.x, hint_y, Warn, "Overwrite replaces the file on disk.");
        s.actions(
            r,
            foot,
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
            (false, false) => "diff",
        };
        s.actions(
            r,
            foot,
            &[
                ("[", "Prev", file_actions[0]),
                ("]", "Next", file_actions[1]),
                ("n", "Numbers", toggle),
                ("Esc", "Back", "@back"),
            ],
        );
    } else {
        let label = if count == 1 {
            "Apply 1 file"
        } else {
            "Apply 2 files"
        };
        let mut keys = vec![
            (
                "Space",
                if checked[usize::from(two)] {
                    "Exclude"
                } else {
                    "Include"
                },
                toggles[usize::from(two)],
            ),
            ("Esc", "Discard", "no_write"),
        ];
        if count > 0 {
            keys.insert(
                0,
                (
                    "Enter",
                    label,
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
        s.actions(r, foot, &keys);
        if !wide {
            s.actions(
                Rect::new(r.right() - 15, hint_y, 15, 1),
                hint_y,
                &[("a", "All", all), ("n", "None", none)],
            );
        }
        if count == 0 {
            s.text(r.x, hint_y, Warn, "Select a file to apply changes.");
        } else {
            s.text(r.x, hint_y, Muted, "↑↓ Preview file");
        }
        s.key("Up", file_actions[0]);
        s.key("Down", file_actions[1]);
    }
}
