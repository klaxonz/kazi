//! The upper edge holds the session status. The line below it is reserved
//! for input. Transient actions use the gap directly above the upper edge.
use crate::{conversation::INSET, kit::*};
pub mod session;

pub const SHORTCUTS: &str = "@shortcuts";
pub const CANCEL: &str = "@cancel";
const COMMANDS: [&str; 3] = ["@context", "@model", "@permission"];
const FILES: [&str; 2] = ["@fixtures", "@tests_file"];
const QUOTES: [&str; 2] = ["@quote_fixtures", "@quote_tests"];

pub struct Legend {
    pub close: &'static str,
    pub items: Vec<(String, String)>,
}

pub struct Dock {
    pub input: Rect,
    pub status: Rect,
}

impl Dock {
    /// The top edge carries session facts, leaving the full next line for text.
    /// An open menu borrows the blank line just above the frame.
    pub fn new(s: &mut Sheet, area: Rect, part: &str) -> Self {
        let input = Self::typing_row(inset(area, INSET));
        let status = row(input, input.y - 1);
        let left = input.x - 3;
        let right = input.right() + 1;
        s.text(left, status.y, Muted, "╭─");
        s.text(right, status.y, Muted, "─╮");
        s.text(left, input.y, Muted, "╰─");
        s.text(right, input.y, Muted, "─╯");
        s.part(band(area, status.y, 2), part);
        s.part(status, "StatusLine");
        Self { input, status }
    }

    pub fn typing_row(area: Rect) -> Rect {
        row(area, area.y + if area.height == 5 { 4 } else { 2 })
    }

    /// Reserve the typing target after the trailing actions are laid out.
    pub fn bind_prompt(s: &mut Sheet, area: Rect, target: &str) {
        let r = Self::typing_row(area);
        let end = s
            .hits
            .iter()
            .filter(|t| t.area.intersects(r))
            .map(|t| t.area.x)
            .min()
            .unwrap_or(r.right());
        s.hit(Rect::new(r.x, r.y, end - r.x, 1), target);
    }

    pub fn prompt(&self, s: &mut Sheet, placeholder: &str, draft: &str) {
        let r = self.input;
        if draft.is_empty() {
            s.text(r.x - 1, r.y, Focus, "▕");
            s.text(r.x, r.y, Muted, placeholder);
        } else {
            let value = fit(draft, r.width - 1, s.ascii);
            let end = s.text(r.x, r.y, Text, &value);
            s.text(end, r.y, Focus, "▏");
        }
    }

    pub fn context(&self, s: &mut Sheet, chinese: bool, live: bool, usage: bool) {
        session::Choice::default().line(s, self.status, chinese, live, usage);
    }
}

/// The key itself has stronger contrast. No empty padding around it is
/// needed on the typing line, including in a monochrome terminal.
fn length((key, label, _): Action) -> u16 {
    cols(key) + u16::from(!label.is_empty()) + cols(label)
}

pub fn hint(s: &mut Sheet, x: u16, y: u16, item: Action) -> u16 {
    let (key, label, target) = item;
    let mut end = s.bold(x, y, Sub, key);
    if !label.is_empty() {
        end = s.text(end + 1, y, Muted, label);
    }
    s.hit(Rect::new(x, y, end - x, 1), target);
    s.key(key, target);
    end
}

pub fn right(s: &mut Sheet, r: Rect, item: Action) -> u16 {
    let x = r.right() - length(item);
    hint(s, x, r.y, item);
    x
}

/// The writing line only hosts help while the user requests it.
fn input_actions(s: &mut Sheet, r: Rect) {
    let toggle = ("Esc", "收起", SHORTCUTS);
    let gap = if r.width >= 66 { 4 } else { 2 };
    let x = right(s, r, toggle);
    let x = right(
        s,
        Rect {
            width: x - gap - r.x,
            ..r
        },
        ("@", "文件", FILES[0]),
    );
    right(
        s,
        Rect {
            width: x - gap - r.x,
            ..r
        },
        ("/", "命令", COMMANDS[0]),
    );
}

pub fn conversation(s: &mut Sheet, area: Rect, newer: usize, running: Option<&str>) {
    let dock = Dock::new(s, area, "Composer");
    dock.context(s, true, running.is_some(), true);
    dock.prompt(
        s,
        if running.is_some() {
            "补充要求…"
        } else {
            ""
        },
        "",
    );
    let r = row(dock.status, dock.status.y - 1);
    shortcut_trigger(s);
    if let Some(toggle) = running {
        for key in ["Tab", "t", "Ctrl+O"] {
            s.key(key, toggle);
        }
        right(s, r, ("Esc", "停止", "suite_stopped"));
    } else if newer > 0 {
        let label = format!("↓ {newer} 轮");
        let start = r.right() - 5 - cols(&label);
        let end = s.text(start, r.y, Sub, &label);
        s.bold(end + 2, r.y, Sub, "End");
        let link = Rect::new(start, r.y, r.right() - start, 1);
        s.hit(link, "long");
        s.part(link, "Latest");
    }
    s.key("/", COMMANDS[0]);
    s.key("@", FILES[0]);
    let items = if running.is_some() {
        vec![("Tab", "日志"), ("d", "改动"), ("f", "查找")]
    } else {
        vec![
            ("Shift+Tab", "档位"),
            ("Ctrl+P", "权限"),
            ("d", "改动"),
            ("t", "测试"),
            ("f", "查找"),
        ]
    };
    s.legend = Some(Legend {
        close: "收起",
        items: items
            .into_iter()
            .map(|(key, label)| (key.into(), label.into()))
            .collect(),
    });
}

fn shortcut_trigger(s: &mut Sheet) {
    let header = s
        .parts
        .iter()
        .find(|p| p.action == "WorkspaceHeader")
        .unwrap()
        .area;
    hint(s, header.right() - 1, header.y, ("?", "", SHORTCUTS));
}

pub fn draft(s: &mut Sheet, area: Rect) {
    shortcut_trigger(s);
    s.legend = Some(Legend {
        close: "收起",
        items: [("Shift+Tab", "档位"), ("Ctrl+P", "权限"), ("Enter", "发送")]
            .into_iter()
            .map(|(key, label)| (key.into(), label.into()))
            .collect(),
    });
    let dock = Dock::new(s, area, "Composer");
    dock.context(s, true, false, true);
    dock.prompt(s, "", "帮我找一下前面提到「并行」的地方。");
    right(
        s,
        row(dock.status, dock.status.y - 1),
        ("Enter", "发送", "find_parallel"),
    );
    s.key("Esc", "long");
}

fn clear(s: &mut Sheet, r: Rect) {
    for y in r.y..r.bottom() {
        for x in r.x..r.right() {
            s.grid[(x, y)].reset();
        }
    }
    s.fill(r, Base);
}

/// Replace only the hints, keeping the model and token meter visible.
pub fn expand(s: &mut Sheet) -> Option<u16> {
    let legend = s.legend.take()?;
    let status = s.parts.iter().find(|p| p.action == "StatusLine")?.area;
    let r = row(status, status.y - 1);
    let input = row(status, status.y + 1);
    let first = s
        .hits
        .iter()
        .filter(|t| t.area.intersects(input) && t.area.x > input.x + 6)
        .map(|t| t.area.x)
        .min()
        .unwrap_or(input.right());
    s.hits
        .retain(|t| !t.area.intersects(input) || t.area.x < first);
    if first < input.right() {
        clear(s, Rect::new(first, input.y, input.right() - first, 1));
    }
    clear(s, r);
    s.hits.retain(|hit| !hit.area.intersects(r));
    let local = s.keys.iter().any(|(_, target)| target == COMMANDS[0]);
    let stop = if local {
        s.hits.retain(|item| {
            !item.area.intersects(input) && !item.area.intersects(r) && item.action != SHORTCUTS
        });
        input_actions(s, input);
        r.right()
    } else {
        right(s, r, ("Esc", legend.close, SHORTCUTS)) - 2
    };
    let gap = match r.width {
        0..=51 => 1,
        52..=63 => 2,
        _ => 4,
    };
    let mut x = r.x;
    for (key, label) in legend.items {
        let Some((_, dest)) = s.keys.iter().find(|(k, _)| k == &key) else {
            continue;
        };
        let target = dest.clone();
        let item = (key.as_str(), label.as_str(), target.as_str());
        if x + length(item) > stop {
            break;
        }
        x = hint(s, x, r.y, item) + gap;
    }
    Some(r.y)
}

/// A picker uses the input line and the gap above the frame. Its cursor is
/// independent of the scroll position and the task that was already running.
pub fn panels(s: &Sheet) -> Vec<&'static str> {
    let mut modes = vec![];
    if s.legend.is_some() {
        modes.push(SHORTCUTS);
    }
    if s.hits.iter().any(|h| h.action == session::OPEN_MODEL) {
        modes.extend(session::MODELS);
        modes.extend(session::MODES);
    }
    if s.hits.iter().any(|h| h.action == session::BUDGET) {
        modes.push(session::BUDGET);
    }
    if s.keys.iter().any(|(_, target)| target == COMMANDS[0]) {
        modes.extend(COMMANDS);
        modes.extend(FILES);
        modes.extend(QUOTES);
    }
    modes
}

pub fn show(s: &mut Sheet, mode: &str) -> Option<std::ops::Range<u16>> {
    if mode == SHORTCUTS {
        let y = expand(s)?;
        return Some(y..y + 3);
    }
    let meta = s.parts.iter().find(|p| p.action == "StatusLine")?.area;
    let status = row(meta, meta.y - 1);
    let input = row(meta, meta.y + 1);
    s.hits.retain(|t| t.area.intersects(meta));
    s.keys
        .retain(|(k, _)| matches!(k.as_str(), "Ctrl+T" | "Shift+Tab" | "Ctrl+P" | "?"));
    clear(s, status);
    clear(s, Rect::new(input.x - 1, input.y, input.width + 1, 1));
    let dock = Dock { input, status };
    if session::choices(s, &dock, mode) {
        return Some(status.y..input.bottom());
    }
    if let Some(i) = QUOTES.iter().position(|name| *name == mode) {
        let file = crate::work::FILES[i].0;
        dock.prompt(s, "", &format!("检查 @src/agent/context/{file} 的改动。"));
        hint(s, status.x, status.y, ("Esc", "取消", CANCEL));
        right(s, status, ("Enter", "发送", ["diff", "diff_two"][i]));
    } else if let Some(i) = FILES.iter().position(|name| *name == mode) {
        dock.prompt(s, "", "@src/agent/context/");
        let choices = crate::work::FILES.map(|(file, _, _)| file);
        pick(s, &dock, &FILES, &choices, &QUOTES, i, "引用");
    } else {
        let i = COMMANDS.iter().position(|name| *name == mode)?;
        dock.prompt(s, "", "/");
        s.text(
            input.x + 4,
            input.y,
            Sub,
            ["上下文用量", "模型选择", "权限设置"][i],
        );
        pick(
            s,
            &dock,
            &COMMANDS,
            &["/context", "/model", "/permission"],
            &if s.hits.iter().any(|h| h.action == session::OPEN_MODEL) {
                [session::BUDGET, session::OPEN_MODEL, session::OPEN_MODE]
            } else {
                [session::BUDGET, "models", "perm_review"]
            },
            i,
            "打开",
        );
    }
    Some(status.y..input.bottom())
}

fn pick<const N: usize>(
    s: &mut Sheet,
    dock: &Dock,
    modes: &[&str; N],
    labels: &[&str; N],
    targets: &[&str; N],
    selected: usize,
    action: &str,
) {
    let r = dock.status;
    let stop = right(s, r, ("Esc", "取消", CANCEL));
    let apply = if modes == targets {
        session::APPLY
    } else {
        targets[selected]
    };
    right(s, dock.input, ("Enter", action, apply));
    for key in ["Left", "Up"] {
        s.key(key, modes[(selected + N - 1) % N]);
    }
    for key in ["Right", "Down", "Tab"] {
        s.key(key, modes[(selected + 1) % N]);
    }
    let mut x = r.x;
    for (i, &label) in labels.iter().enumerate() {
        let width = cols(label) + 2;
        assert!(x + width < stop);
        if i == selected {
            if s.ascii {
                s.bold(x, r.y, Focus, &format!("[{label}]"));
            } else {
                s.tag(x, r.y, Focus, Selected, label);
            }
        } else {
            s.text(x + 1, r.y, Sub, label);
        }
        s.hit(Rect::new(x, r.y, width, 1), targets[i]);
        x += width + if r.width >= 68 { 3 } else { 1 };
    }
}

pub fn search(s: &mut Sheet, area: Rect, text: &str, states: &[&str], cursor: usize, jump: &str) {
    let dock = Dock::new(s, area, "Query");
    let input = dock.input;
    let x = s.bold(input.x, input.y, Focus, "查找");
    let x = s.text(x + 2, input.y, Text, text);
    s.text(x, input.y, Focus, "▏");
    s.end(
        input,
        input.y,
        Sub,
        &format!("{} / {}", cursor + 1, states.len()),
    );
    let r = dock.status;
    let x = s.bold(r.x, r.y, Sub, "↑ ↓");
    let end = s.text(x + 1, r.y, Muted, "切换");
    let prev = states[(cursor + states.len() - 1) % states.len()];
    let next = states[(cursor + 1) % states.len()];
    s.hit(Rect::new(r.x, r.y, 2, 1), prev);
    s.hit(Rect::new(r.x + 2, r.y, end - r.x - 2, 1), next);
    let start = right(s, r, ("Esc", "退出", "@back"));
    let gap = if r.width >= 68 { 4 } else { 2 };
    right(
        s,
        Rect {
            width: start - gap - r.x,
            ..r
        },
        ("Enter", "定位", jump),
    );
}
