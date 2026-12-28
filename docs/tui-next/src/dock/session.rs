//! A compact reading of the same offline session as the Usage detail.
use crate::kit::*;

pub const EFFORT: &str = "@effort";
pub const PRESETS: [&str; 3] = ["均衡", "深入", "快速"];
pub const DIALS: [&str; 3] = ["◐", "◕", "◔"];
const INLINE_PROJECT: u16 = 88;

/// Preview only. Keep the same cell width so a change never moves the meter.
pub fn apply_preset(s: &mut Sheet, index: usize) {
    if let Some(hit) = s.hits.iter().find(|t| t.action == EFFORT) {
        let r = hit.area;
        let label = if s.ascii {
            PRESETS[index]
        } else {
            DIALS[index]
        };
        assert_eq!(cols(label), r.width);
        super::clear(s, r);
        s.text(r.x, r.y, Focus, label);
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
    let y = next.min(menu - 1);
    // The action row itself is the gap. Keep earlier replies in place.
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
    let text = if s.ascii {
        "7.5s | in 6.2k  out 500  cache 24k  $0.0004"
    } else {
        "7.5s · ↑6.2k  ↓500  缓存 24k  $0.0004"
    };
    let end = s.text(r.x, y, Muted, text);
    s.hit(Rect::new(r.x, y, end - r.x, 1), "performance");
}

/// One fraction, one limit. The exact used and remaining amounts are
/// available from the entire meter, including the track between them.
fn usage(s: &mut Sheet, r: Rect, left: u16, cn: bool) {
    let room = r.right() - left;
    let percent = format!("{PERCENT}%");
    let limit = format!("{}k", LIMIT / 1000);
    let labels = cols(&percent) + cols(&limit) + 2;
    let spare = room.saturating_sub(labels);
    let bar = if spare >= 6 {
        spare.min((r.width / 5).clamp(6, 24))
    } else {
        0
    };
    let width = labels + bar;
    let start = r.right() - width;
    assert!(start >= left, "context does not fit {r:?} {left}");
    let x = s.text(start, r.y, Focus, &percent) + 1;
    if bar > 0 {
        let used = (u32::from(bar) * USED / LIMIT) as u16;
        let (fill, rest) = if s.ascii { ("=", "-") } else { ("━", "─") };
        s.text(x, r.y, Focus, &fill.repeat(usize::from(used)));
        s.text(x + used, r.y, Rule, &rest.repeat(usize::from(bar - used)));
    }
    s.end(r, r.y, Focus, &limit);
    s.hit(
        Rect::new(start, r.y, width, 1),
        if cn { BUDGET } else { "performance" },
    );
}

pub fn location(s: &mut Sheet, x: u16, y: u16) -> u16 {
    let name = if s.ascii {
        x
    } else {
        s.text(x, y, Focus, "📁 ")
    };
    let mut end = s.text(name, y, Muted, "~/Code/");
    end = s.text(end, y, Focus, "kazi");
    s.hit(Rect::new(x, y, end - x, 1), "session_switch");
    let branch = s.text(end + 2, y, Focus, if s.ascii { "git " } else { "⑂ " });
    let last = s.text(branch, y, Sub, "main");
    s.hit(Rect::new(end + 2, y, last - end - 2, 1), "diff");
    last
}

impl Choice {
    pub fn line(self, s: &mut Sheet, r: Rect, cn: bool, live: bool, usage_visible: bool) {
        let y = r.y;
        let (_, model) = BACKENDS[self.model];
        let preset = if !s.ascii {
            DIALS[0]
        } else if cn {
            PRESETS[0]
        } else if r.width >= 62 {
            "balanced"
        } else {
            "bal."
        };
        let start = s.text(r.x, y, Focus, preset) + 1;
        if cn && !live {
            s.hit(Rect::new(r.x, y, cols(preset), 1), EFFORT);
            s.key("Shift+Tab", EFFORT);
            s.key("Ctrl+P", OPEN_MODE);
        }
        let mut x = s.bold(start, y, Focus, model);
        // A deliberate switch to a second route for the same model needs
        // a visible distinction. Other provider information lives in the picker.
        if self.model == 1 && cn {
            x = s.text(x + 1, y, Muted, "直连");
        }
        if !live {
            s.hit(
                Rect::new(start, y, x - start, 1),
                if cn { OPEN_MODEL } else { "models" },
            );
        }
        let gap = if r.width >= 100 { 3 } else { 2 };
        if cn && s.area().width >= INLINE_PROJECT {
            x = location(s, x + gap, y);
        }
        x += gap;
        let review = if cn { LABELS[self.mode] } else { "Review" };
        let end = s.bold(x, y, if self.mode == 4 { Bad } else { Focus }, review);
        if !live {
            s.hit(
                Rect::new(x, y, end - x, 1),
                if cn { OPEN_MODE } else { "perm_review" },
            );
        }
        if usage_visible {
            usage(s, r, end + 3, cn);
        }
    }
}
pub fn header(s: &mut Sheet, r: Rect) {
    if s.area().width < INLINE_PROJECT {
        let path_width = cols(DIRECTORY) + if s.ascii { 10 } else { 11 };
        location(s, r.right() - path_width - 4, r.y);
    }
}
