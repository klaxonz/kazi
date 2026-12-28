use crate::{brand, dock, kit::*};

pub fn header(s: &mut Sheet, title: &str, home: bool) -> Rect {
    draw_header(s, title, home, false)
}

/// Pending decisions keep the location but do not accept session navigation.
pub fn decision_header(s: &mut Sheet, title: &str) -> Rect {
    draw_header(s, title, false, true)
}

/// Keep the navigation and the bottom shortcuts on the same two-column inset.
/// The full terminal width is still available for background bands.
fn draw_header(s: &mut Sheet, title: &str, home: bool, locked: bool) -> Rect {
    let layout = crate::layout::Header::new(s.area(), false);
    let r = inset(layout.nav, 2);
    let y = r.y + u16::from(!layout.rule.is_empty());
    let mut x = r.x;
    if !home {
        x = s.tag(x, y, OnFocus, Focus, "K") + 2;
        if !locked {
            s.hit(Rect::new(r.x, y, 3, 1), "idle");
        }
    }
    let end = s.text(x, y, Muted, "~/Code/kazi");
    if !title.is_empty() {
        s.text(end + 2, y, Muted, "/");
        s.bold(end + 5, y, Text, title);
    }
    s.part(row(r, y), "WorkspaceHeader");
    if locked {
        return inset(layout.body, 2);
    }
    if r.width >= 74 || home {
        let right = r.right() - 11;
        s.text(right, y, Sub, "F2");
        s.text(right + 3, y, Muted, "Settings");
        s.hit(Rect::new(right, y, 11, 1), "settings");
    }
    if !home {
        let right = r.right() - if r.width >= 74 { 30 } else { 15 };
        s.text(right, y, Sub, "Ctrl+R");
        s.text(right + 7, y, Muted, "Sessions");
        s.hit(Rect::new(right, y, 15, 1), "session_switch");
    }
    s.key("Ctrl+R", "session_switch");
    s.key("F2", "settings");
    s.key("F1", "help");
    s.key("Ctrl+K", "palette");
    s.key("Ctrl+F", "prompts");
    inset(layout.body, 2)
}

/// Starting work keeps the same editing and status baselines.
pub fn editor_area(s: &Sheet, r: Rect) -> Rect {
    let roomy = crate::layout::footer_rows(s.area()) > 1;
    let height = if roomy { 5 } else { 4 };
    band(r, r.bottom() - height - u16::from(roomy), height)
}

pub fn editor(s: &mut Sheet, r: Rect, draft: &str, kind: &str, actions: &[Action]) {
    let live = matches!(kind, "busy" | "retry");
    let dock = dock::Dock::new(s, r, "Composer");
    let placeholder = match kind {
        "home" => "What should we work on?",
        "busy" | "retry" => "Queue a follow-up",
        "paused" => "Send a new task",
        _ => "Ask a follow-up",
    };
    dock.prompt(s, placeholder, draft);
    // All actions remain bound. Only show the one relevant to this input.
    for &(key, _, target) in actions {
        s.key(key, target);
    }
    let primary = if draft.is_empty() {
        s.key("@", "mentions");
        s.key("/", "commands");
        s.key("?", dock::SHORTCUTS);
        let mut items: Vec<_> = actions
            .iter()
            .filter(|a| a.0 != "Esc")
            .map(|a| (a.0.to_owned(), a.1.to_owned()))
            .collect();
        for (key, label) in [("/", "Commands"), ("@", "Files")] {
            if !items.iter().any(|(k, _)| k == key) {
                items.push((key.into(), label.into()));
            }
        }
        s.legend = Some(dock::Legend {
            close: "Close",
            items,
        });
        if kind == "home" {
            ("Tab", "Example", "draft")
        } else if live {
            *actions
                .iter()
                .find(|a| a.0 == "Esc")
                .expect("running action")
        } else {
            actions.iter().copied().find(|a| a.0 == "Enter").unwrap_or((
                "?",
                "Shortcuts",
                dock::SHORTCUTS,
            ))
        }
    } else if live {
        ("Enter", "Queue", "queue_added")
    } else if let Some(&send) = actions.iter().find(|a| a.0 == "Enter") {
        send
    } else {
        (
            "Enter",
            "Send",
            if kind == "home" {
                "working"
            } else {
                "progress"
            },
        )
    };
    dock.context(s, false, live, kind != "home");
    let end = dock.input.x + cols(draft) + 1;
    if end + 3 + cols(primary.0) + cols(primary.1) < dock.input.right() {
        dock::right(s, dock.input, primary);
    } else {
        dock::right(s, row(dock.status, dock.status.y - 1), primary);
    }
}

// This frozen reference only appears under “上一版”.
pub fn previous_composer(s: &mut Sheet, r: Rect) {
    s.fill(r, Field);
    s.rail(r, Focus);
    let p = inset(r, 2);
    let x = p.x;
    let y = r.y + u16::from(r.height >= 5);
    s.text(x, y, Focus, "▏");
    s.text(x + 1, y, Muted, "Ask a follow-up");
    let y = r.bottom() - 1 - u16::from(r.height >= 5);
    let start = p.right() - cols("/ Commands");
    let mode_end = s.text(x, y, Sub, "Review");
    s.text(mode_end + 2, y, Muted, "·");
    let model = mode_end + 5;
    let mut end = s.text(model, y, Sub, "deepseek-chat");
    s.hit(Rect::new(x, y, mode_end - x, 1), "perm_review");
    s.hit(Rect::new(model, y, end - model, 1), "models");
    if start >= end + 30 {
        end = s.text(end + 2, y, Muted, "·  balanced");
    }
    let hint = if start >= end + 20 {
        "Context 24%"
    } else {
        "24%"
    };
    s.text(end + 2, y, Muted, "·");
    s.text(end + 5, y, Muted, hint);
    s.hit(Rect::new(end + 5, y, cols(hint), 1), "performance");
    s.bold(start, y, Sub, "/");
    s.text(start + 2, y, Sub, "Commands");
    s.hit(Rect::new(start, y, p.right() - start, 1), "commands");
    s.key("/", "commands");
    s.part(r, "Composer");
}

fn recent(s: &mut Sheet, r: Rect, side: bool, count: usize) {
    let x = r.x;
    let y = r.y;
    s.bold(x, y, Text, "Recent sessions");
    let shortcut = "Ctrl+R  All";
    s.link(
        r.right() - cols(shortcut),
        y,
        Sub,
        shortcut,
        "session_switch",
    );
    let step = if side { 3 } else { 1 };
    let first = y + if side {
        3
    } else if r.height > count as u16 + 1 {
        2
    } else {
        1
    };
    if side {
        s.rule(r, y + 1);
    }
    for (i, (title, note, age, action)) in [
        (
            "fix-flaky-test",
            "Isolate the test directory",
            "12m ago",
            "long",
        ),
        (
            "context-budget",
            "Keep pinned messages on compaction",
            "2h ago",
            "browse",
        ),
        (
            "gateway-retry",
            "Review the timeout policy",
            "Yesterday",
            "resumed",
        ),
    ]
    .iter()
    .take(count)
    .enumerate()
    {
        let y = first + i as u16 * step;
        if i == 0 {
            s.text(x, y, Focus, "★");
        }
        s.text(x + 3, y, Text, title);
        if side {
            s.text(x + 3, y + 1, Muted, note);
        } else if r.width >= 70 {
            s.text(x + 22, y, Muted, note);
        }
        s.end(r, y, Muted, age);
        s.hit(band(r, y, if side { 2 } else { 1 }), action);
    }
    s.part(r, "RecentSessions");
}

pub fn welcome(s: &mut Sheet, id: &str) {
    let r = crate::conversation::page(s, "New session");
    let edit = editor_area(s, r);
    let body = band(r, r.y, edit.y - r.y);
    // Keep recency next to titles, even on a 210-column terminal.
    let cluster = measure(body, 112);
    let side = s.area().width >= 100 && cluster.height >= 15;
    if side {
        let group = center(cluster, cluster.width, 11);
        let art = Rect::new(group.x, group.y, group.width * 2 / 5, group.height);
        let list = Rect::new(
            art.right() + 8,
            group.y,
            group.right() - art.right() - 8,
            group.height,
        );
        let mark = measure(art, 26);
        brand::signature(s, mark);
        let label = "v0.29.0";
        s.text(
            mark.x + (mark.width - cols(label)) / 2,
            mark.y + 6,
            Muted,
            label,
        );
        brand::wave(s, band(art, art.y + 8, 3));
        s.part(art, "Signature");
        recent(s, list, true, 3);
    } else {
        let count = if body.height < 13 { 2 } else { 3 };
        let gap = if body.height >= 13 { 2 } else { 1 };
        let list_h = count + gap;
        let art_h = (body.height - list_h - gap - 1).clamp(5, 7);
        let group = center(cluster, cluster.width, art_h + gap + list_h);
        let art = band(group, group.y, art_h);
        brand::signature(s, Rect::new(art.x, art.y, 26, 5));
        if art.height == 7 && !s.ascii {
            s.text(art.x, art.y + 6, Muted, "v0.29.0");
        }
        if s.ascii {
            s.end(art, art.y + 2, Muted, "v0.29.0");
        } else {
            brand::wave(s, Rect::new(art.x + 30, art.y, art.width - 30, art.height));
        }
        s.part(art, "Signature");
        recent(
            s,
            band(group, art.bottom() + gap, list_h),
            false,
            count.into(),
        );
    }
    let draft = if id == "draft" {
        "Fix the flaky test and run the suite."
    } else {
        ""
    };
    editor(
        s,
        edit,
        draft,
        "home",
        &[
            ("/", "Commands", "commands"),
            ("@", "Files", "mentions"),
            ("F1", "Shortcuts", "help"),
        ],
    );
    if id == "idle" {
        dock::Dock::bind_prompt(s, edit, "draft");
    } else {
        s.key("Esc", "idle");
    }
}

pub fn title(s: &mut Sheet, name: &str, meta: &str, back: &str) -> Rect {
    let r = header(s, "fix-flaky-test", false);
    s.bold(r.x, r.y, Focus, name);
    s.end(r, r.y, Muted, meta);
    s.key("Esc", back);
    band(r, r.y + 2, r.height - 3)
}
pub fn footer(s: &mut Sheet, r: Rect, items: &[Action]) {
    let y = r.bottom() - 1;
    if r.height >= 20 {
        s.rule(r, y - 2);
    }
    s.actions(r, y, items);
}
