//! A compact reading of the same offline session as the Usage detail.
use crate::kit::*;

pub const EFFORT: &str = "@effort";
pub const PRESETS: [&str; 3] = ["均衡", "深入", "快速"];

/// Preview only. Keep the same cell width so a change never moves the meter.
pub fn apply_preset(s: &mut Sheet, index: usize) {
    if let Some(hit) = s.hits.iter().find(|t| t.action == EFFORT) {
        let r = hit.area;
        let label = PRESETS[index];
        assert_eq!(cols(label), r.width);
        super::clear(s, r);
        s.text(r.x, r.y, Info, label);
    }
}

pub const MODEL: &str = "deepseek-chat";
pub const PROVIDER: &str = "magpie/";
pub const DIRECTORY: &str = "~/Code/kazi";
pub const USED: u32 = 30_720;
pub const LIMIT: u32 = 128_000;
pub const PERCENT: u16 = (USED * 100 / LIMIT) as u16;
pub const TOTAL_COST: &str = "$0.0012";

pub const OPEN_MODEL: &str = "@switch-model";
pub const OPEN_MODE: &str = "@switch-mode";
pub const APPLY: &str = "@apply-choice";
pub const BUDGET: &str = "@budget";
pub const MODELS: [&str; 3] = ["@gateway", "@direct", "@local"];
pub const MODES: [&str; 5] = ["@review", "@readonly", "@plan", "@edit", "@auto"];
const BACKENDS: [(&str, &str); 3] = [
    (PROVIDER, MODEL),
    ("deepseek/", MODEL),
    ("ollama/", "qwen3"),
];
const LABELS: [&str; 5] = ["审阅", "只读", "计划", "编辑", "自动批准"];
const MODES_LONG: [&str; 5] = ["写入前审阅", "只读", "仅规划", "直接编辑", "自动批准"];
const WITH_LOCATION: u16 = 96;

#[derive(Default, Clone, Copy)]
pub struct Choice {
    pub model: usize,
    pub mode: usize,
}

impl Choice {
    pub fn commit(&mut self, panel: &str) {
        if let Some(i) = MODELS.iter().position(|name| *name == panel) {
            self.model = i;
        } else if let Some(i) = MODES.iter().position(|name| *name == panel) {
            self.mode = i;
        }
    }

    /// Recompute widths and click targets together when a model name changes.
    pub fn paint(self, s: &mut Sheet) -> Option<Rect> {
        let r = s.parts.iter().find(|p| p.action == "StatusLine")?.area;
        if !s
            .hits
            .iter()
            .any(|p| p.action == OPEN_MODEL && p.area.intersects(r))
        {
            return None;
        }
        s.hits.retain(|t| !t.area.intersects(r));
        super::clear(s, r);
        self.line(s, r, true, false, true);
        Some(r)
    }
}
pub fn tokens(n: u32) -> String {
    format!("{},{:03}", n / 1000, n % 1000)
}

pub fn choices(s: &mut Sheet, dock: &super::Dock, mode: &str) -> bool {
    use super::{pick, right, CANCEL};
    let input = dock.input;
    let r = dock.status;
    if let Some(i) = MODELS.iter().position(|item| *item == mode) {
        let note = if i == 2 { "本机" } else { "远程" };
        let wide = r.width >= 80;
        let names = BACKENDS.map(|(provider, model)| format!("{provider}{model}"));
        let labels = if wide {
            names.each_ref().map(String::as_str)
        } else {
            ["magpie", "deepseek", "ollama"]
        };
        let detail = if wide {
            format!("{note}模型  ·  仅用于当前会话")
        } else {
            format!("{}  ·  {note}", BACKENDS[i].1)
        };
        s.text(input.x, input.y, Sub, &detail);
        pick(s, dock, &MODELS, &labels, &MODELS, i, "选用");
    } else if let Some(i) = MODES.iter().position(|item| *item == mode) {
        let help = [
            "写入前看补丁，运行命令前确认。",
            "只读文件，不写入、不运行命令。",
            "只做计划，不写入、不运行命令。",
            "直接写入，运行命令前确认。",
            "直接写入并执行命令，不再确认。",
        ];
        s.text(input.x, input.y, if i == 4 { Warn } else { Sub }, help[i]);
        pick(s, dock, &MODES, &LABELS, &MODES, i, "选用");
    } else if mode == BUDGET {
        let x = s.text(r.x, r.y, Muted, "已用 ");
        let x = s.text(x, r.y, Text, &tokens(USED));
        let x = s.text(x + 3, r.y, Muted, "剩余 ");
        let x = s.text(x, r.y, Good, &tokens(LIMIT - USED));
        let end = if r.width >= 70 {
            let x = s.text(x + 3, r.y, Muted, "上限 ");
            s.text(x, r.y, Text, &tokens(LIMIT))
        } else {
            x
        };
        s.text(end + 1, r.y, Muted, "token");
        right(s, r, ("Esc", "收起", CANCEL));
        if s.parts.iter().any(|t| t.action == "Code") {
            s.text(input.x, input.y, Sub, "本轮  输入 6.2k  输出 500  缓存 24k");
        } else {
            s.text(input.x, input.y, Sub, &format!("会话费用  {TOTAL_COST}"));
        }
        right(s, input, ("Enter", "明细", "performance"));
    } else {
        return false;
    }
    true
}

/// These fields describe the reply. They travel with it, not with the input.
pub fn receipt(s: &mut Sheet, area: Rect, next: u16, menu: u16) {
    let r = inset(area, 2);
    let y = next.min(menu - 2);
    // Keep a blank row ahead of the menu. If the full receipt would
    // touch the command, use the free end of the final reply instead.
    if next >= menu {
        let summary = "本轮 7.5s · $0.0004";
        let line = s
            .parts
            .iter()
            .rfind(|p| p.action == "Reply")
            .unwrap()
            .area
            .y;
        let x = s.end(r, line, Muted, summary);
        s.hit(Rect::new(x, line, cols(summary), 1), "performance");
        return;
    }
    let text = if r.width >= 64 {
        "本轮 7.5s   ·   输入 6.2k   输出 500   缓存 24k   ·   $0.0004"
    } else {
        "7.5s  ·  ↑6.2k  ↓500  缓存 24k  ·  $0.0004"
    };
    let end = s.text(r.x, y, Muted, text);
    s.hit(Rect::new(r.x, y, end - r.x, 1), "performance");
}

/// Reserve the current session's token budget before adding optional detail.
/// The progress line yields to the amount and limit in narrow terminals.
fn usage(s: &mut Sheet, r: Rect, left: u16, cn: bool) {
    let room = r.right() - left;
    let label = if cn { "上下文" } else { "Context" };
    let short = format!("{:.1}k/{}k", USED as f64 / 1000., LIMIT / 1000);
    let long = format!("{:.1}k / {}k", USED as f64 / 1000., LIMIT / 1000);
    let percent = format!("{PERCENT}%");
    let figures = if room >= 32 { &long } else { &short };
    let title = if room >= cols(label) + cols(figures) + cols(&percent) + 3 {
        label
    } else if cn && room >= cols(figures) + cols(&percent) + 6 {
        "已用"
    } else {
        ""
    };
    let gap = if room >= 32 { 2 } else { 1 };
    let before = cols(figures)
        + if title.is_empty() {
            0
        } else {
            cols(title) + gap
        };
    let rest = room.saturating_sub(before + cols(&percent) + 2 * gap);
    let bar = if rest >= 6 && !s.ascii {
        rest.min(28)
    } else {
        0
    };
    let width = before + cols(&percent) + gap + if bar > 0 { bar + gap } else { 0 };
    let start = r.right() - width;
    assert!(start >= left, "context does not fit {r:?} {left}");
    let mut x = start;
    if !title.is_empty() {
        x = s.text(x, r.y, Muted, title) + gap;
    }
    let n = s.text(x, r.y, Sub, figures);
    if bar > 0 {
        let used = ((u32::from(bar) * USED + LIMIT / 2) / LIMIT) as u16;
        s.text(n + gap, r.y, Good, &"━".repeat(usize::from(used)));
        s.text(
            n + gap + used,
            r.y,
            Rule,
            &"─".repeat(usize::from(bar - used)),
        );
    }
    s.end(r, r.y, Sub, &percent);
    s.hit(
        Rect::new(start, r.y, width, 1),
        if cn { BUDGET } else { "performance" },
    );
}

pub fn location(s: &mut Sheet, x: u16, y: u16) -> u16 {
    let end = s.text(x, y, Sub, DIRECTORY);
    s.hit(Rect::new(x, y, end - x, 1), "session_switch");
    let last = s.text(end + 2, y, Warn, "⑂ main");
    s.hit(Rect::new(end + 2, y, last - end - 2, 1), "diff");
    last
}

impl Choice {
    pub fn line(self, s: &mut Sheet, r: Rect, cn: bool, live: bool, usage_visible: bool) {
        let wide = r.width >= WITH_LOCATION;
        let y = r.y;
        let mut x = r.x;
        let (provider, model) = BACKENDS[self.model];
        if cn || r.width >= 66 {
            x = s.text(x, y, Muted, provider);
        }
        x = s.bold(x, y, Text, model);
        if !live {
            s.hit(
                Rect::new(r.x, y, x - r.x, 1),
                if cn { OPEN_MODEL } else { "models" },
            );
        }
        let gap = if r.width >= 80 { 2 } else { 1 };
        s.text(x + gap, y, Muted, "·");
        x += 1 + gap * 2;
        let preset = if cn {
            PRESETS[0]
        } else if r.width >= 62 {
            "balanced"
        } else {
            "bal."
        };
        if cn && !live {
            s.hit(Rect::new(x, y, cols(preset), 1), EFFORT);
            s.key("Shift+Tab", EFFORT);
            s.key("Ctrl+P", OPEN_MODE);
        }
        x = s.text(x, y, Info, preset);
        s.text(x + gap, y, Rule, "│");
        x += 1 + gap * 2;
        let review = if !cn {
            "Review"
        } else if r.width >= 65 {
            MODES_LONG[self.mode]
        } else if self.mode == 4 {
            "免审"
        } else {
            LABELS[self.mode]
        };
        let end = s.bold(x, y, if self.mode == 4 { Warn } else { Focus }, review);
        if !live {
            s.hit(
                Rect::new(x, y, end - x, 1),
                if cn { OPEN_MODE } else { "perm_review" },
            );
        }
        x = end;
        if cn && wide {
            s.text(x + gap, y, Rule, "│");
            x = location(s, x + 1 + gap * 2, y);
        }
        if usage_visible {
            usage(s, r, x + if wide { 4 } else { 2 }, cn);
        }
    }
}
pub fn header(s: &mut Sheet, r: Rect) {
    let y = r.y;
    let end = r.right();
    if r.width < WITH_LOCATION + 4 {
        let path_width = cols(DIRECTORY) + 8;
        let x = end - path_width;
        location(s, x, y);
        return;
    }
    let a = s.end(r, y, Sub, TOTAL_COST);
    s.text(a - 6, y, Muted, "会话");
    s.hit(Rect::new(a - 6, y, end - a + 6, 1), "performance");
    s.text(a - 10, y, Rule, "│");
    s.text(a - 15, y, Bad, "−2");
    s.text(a - 19, y, Good, "+5");
    s.text(a - 30, y, Muted, "2 个文件");
    s.hit(Rect::new(a - 30, y, 17, 1), "diff");
}
