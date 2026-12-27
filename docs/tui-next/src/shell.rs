use crate::{brand, kit::*};

pub fn header(s: &mut Sheet, title: &str, home: bool) -> Rect {
    let layout = crate::layout::Header::new(s.area(), home);
    let r = layout.nav;
    let y = r.y;
    let mut x = r.x;
    if !home {
        x = s.tag(x, y, OnFocus, Focus, "K") + 2;
        s.hit(Rect::new(r.x, y, 3, 1), "idle");
    }
    x = s.text(x, y, if home { Text } else { Muted }, "~/Code/kazi") + 2;
    if !title.is_empty() {
        x = s.text(x, y, Rule, "/") + 2;
        s.bold(x, y, Text, title);
    }
    let labels = if r.width >= 74 {
        "Ctrl+R Sessions    F2 Settings"
    } else {
        "Ctrl+R"
    };
    let start = r.right() - cols(labels);
    if r.width >= 74 {
        s.bold(start, y, Focus, "Ctrl+R");
        s.text(start + 7, y, Sub, "Sessions");
        s.hit(Rect::new(start, y, 15, 1), "session_switch");
        s.bold(start + 19, y, Focus, "F2");
        s.text(start + 22, y, Sub, "Settings");
        s.hit(Rect::new(start + 19, y, 11, 1), "settings");
    } else {
        s.link(start, y, Focus, labels, "session_switch");
    }
    s.part(row(r, y), "WorkspaceHeader");
    s.key("Ctrl+R", "session_switch");
    s.key("F2", "settings");
    s.key("F1", "help");
    s.key("Ctrl+K", "palette");
    s.key("Ctrl+F", "prompts");
    if !layout.rule.is_empty() {
        s.rule(layout.rule, layout.rule.y);
    }
    layout.body
}
pub fn composer(s: &mut Sheet, r: Rect, draft: &str, kind: &str) {
    let wide = r.width >= 72;
    let empty = draft.is_empty();
    let live = matches!(kind, "busy" | "retry" | "review");
    s.fill(r, Field);
    s.rail(r, Focus);
    let y = r.y + u16::from(r.height >= 5);
    let x = r.x + 2;
    s.bold(x, y, Focus, "❯");
    let placeholder = match kind {
        "home" => "What should we work on?",
        "busy" | "retry" => "Queue a follow-up",
        "paused" => "Send a new task",
        "review" => "Waiting for your review",
        _ => "Ask a follow-up",
    };
    if empty {
        s.text(x + 2, y, Focus, "▏");
        s.text(x + 3, y, Muted, placeholder);
    } else {
        let text = fit(draft, r.width - 6, s.ascii);
        let end = s.text(x + 2, y, Text, &text);
        s.text(end, y, Focus, "▏");
    }
    let y = r.bottom() - 1 - u16::from(r.height >= 5);
    let info = if wide {
        "deepseek-chat  ·  balanced"
    } else {
        "deepseek-chat"
    };
    let a = s.link(x, y, Focus, "Review", if live { "" } else { "permissions" });
    let b = s.text(a + 1, y, Muted, "·");
    let b = s.text(b + 1, y, Sub, info);
    if !live {
        s.hit(Rect::new(a + 3, y, cols("deepseek-chat"), 1), "models");
    }
    if wide && kind != "home" {
        s.bar(b + 3, y, 7, 24, 100, Muted);
        s.text(b + 11, y, Muted, "24%");
        s.hit(Rect::new(b + 3, y, 14, 1), "performance");
    }
    let (a, action) = match kind {
        "home" if empty => ("Tab Example", "draft"),
        "busy" | "retry" => ("Enter Queue", "queue_added"),
        "commands" => ("Enter Insert", "arguments"),
        "draft" | "home" => ("Enter Send", "working"),
        "review" => ("Enter Review", "review_changes"),
        _ if !empty => ("Enter Send", "progress"),
        _ => ("/ Commands", "commands"),
    };
    let start = r.right() - 2 - cols(a);
    if start > b {
        s.link(start, y, if empty { Sub } else { Focus }, a, action);
    }
    s.key(
        if a.starts_with("Tab") {
            "Tab"
        } else if a.starts_with('/') {
            "/"
        } else {
            "Enter"
        },
        action,
    );
    s.part(r, "Composer");
}
pub fn welcome(s: &mut Sheet, id: &str) {
    let h = s.area().height;
    let r = header(s, "New session", true);
    let small = h < 24;
    let roomy = h >= 30;
    let footer = crate::layout::footer_rows(s.area());
    let edit = if footer > 1 { 5 } else { 3 };
    let (body, dock) = crate::layout::split(r, r.height - edit - footer);
    let layout = crate::layout::Welcome::new(body, h);
    let art = layout.signature;
    let logo_y = art.y + (art.height - 5) / 2;
    brand::signature(s, Rect::new(art.x, logo_y, 26, 5));
    if art.height >= 10 {
        s.text(art.x, logo_y + 6, Muted, "v0.29.0");
    }
    if s.ascii {
        s.end(art, logo_y + 2, Sub, "kazi  /  terminal agent");
    } else {
        brand::wave(s, Rect::new(art.x + 29, art.y, art.width - 29, art.height));
    }
    s.part(art, "Signature");
    let draft = if id == "draft" {
        "Fix the flaky test and run the suite."
    } else {
        ""
    };
    composer(s, band(dock, dock.y, edit), draft, "home");
    s.hit(row(dock, dock.y + u16::from(edit == 5)), "draft");
    let last = r.bottom() - 1;
    s.actions(
        r,
        last,
        &[("/", "Commands", "commands"), ("@", "Files", "mentions")],
    );
    let right = r.right() - cols("F1 Shortcuts");
    s.bold(right, last, Focus, "F1");
    s.text(right + 3, last, Sub, "Shortcuts");
    s.hit(Rect::new(right, last, r.right() - right, 1), "help");
    let inner = layout.recent;
    let x = inner.x;
    let y = inner.y;
    s.bold(x, y, Sub, "Recent sessions");
    let more = if inner.width > 60 {
        "View all  ›"
    } else {
        "More ›"
    };
    s.link(inner.right() - cols(more), y, Muted, more, "session_switch");
    let y = y + if roomy { 2 } else { 1 };
    for (i, (title, note, age, action)) in [
        (
            "fix-flaky-test",
            "Isolate a shared test directory",
            "12m ago",
            "progress",
        ),
        (
            "context-budget",
            "Keep pinned messages on compaction",
            "2h ago",
            "completed",
        ),
        (
            "gateway-retry",
            "Review the timeout policy",
            "Yesterday",
            "preview",
        ),
    ]
    .iter()
    .take(if small { 2 } else { 3 })
    .enumerate()
    {
        let y = y + i as u16;
        s.text(
            x,
            y,
            if i == 0 { Focus } else { Muted },
            if i == 0 { "★" } else { "·" },
        );
        s.text(x + 3, y, Text, title);
        if inner.width >= 70 {
            s.text(x + 26, y, Muted, note);
        }
        s.end(inner, y, Muted, age);
        s.hit(row(inner, y), action);
    }
    s.part(inner, "RecentSessions");
    if id == "draft" {
        s.key("Esc", "idle");
    } else {
        s.key("Enter", "draft");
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
pub fn question(s: &mut Sheet, r: Rect, prompt: &str) {
    let tall = r.height > 1;
    let y = r.y + u16::from(tall);
    s.fill(r, Panel);
    s.rail(r, Sub);
    s.bold(r.x + 2, y, Text, "You");
    s.text(r.x + 8, y, Text, &fit(prompt, r.width - 9, s.ascii));
    s.part(r, "UserTurn");
}
pub fn answer(s: &mut Sheet, r: Rect, lines: &[&str]) {
    s.bold(r.x, r.y, Focus, "▚ kazi");
    for (n, v) in lines.iter().enumerate() {
        s.text(r.x, r.y + 1 + n as u16, Text, &fit(v, r.width, s.ascii));
    }
    s.part(band(r, r.y, 1 + lines.len() as u16), "Reply");
}
