//! Complete terminal compositions. Every study uses the same dialogue, cell
//! widths, scroll anchors, file changes and palette.
use super::{Kind, Message, HISTORY, INSET};
use crate::{kit::*, shell};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    Plain,
    Chat,
    Work,
    WorkTests,
    Previous,
}

impl Layout {
    pub const ALL: [Self; 4] = [Self::Plain, Self::Chat, Self::Work, Self::Previous];

    pub fn name(self) -> &'static str {
        match self {
            Self::Plain => "plain",
            Self::Chat => "chat",
            Self::Work => "work",
            Self::WorkTests => "work-tests",
            Self::Previous => "previous",
        }
    }

    fn work(self) -> bool {
        matches!(self, Self::Work | Self::WorkTests)
    }

    fn split(self, area: Rect) -> bool {
        self.work() && area.width >= 112 && area.height >= 26
    }

    pub(super) fn summary_height(self, area: Rect) -> u16 {
        if self.work() && !self.split(area) && area.height >= 30 {
            5
        } else {
            0
        }
    }

    fn file(self) -> &'static str {
        if self == Self::WorkTests {
            "diff_two"
        } else {
            "diff"
        }
    }

    pub(super) fn frame(self, s: &mut Sheet) -> (Rect, Rect) {
        if self == Self::Previous {
            let r = shell::header(s, "fix-flaky-test", false);
            let footer = crate::layout::footer_rows(s.area());
            let h = if footer > 1 { 5 } else { 3 };
            return (r, band(r, r.bottom() - footer - h, h));
        }
        let screen = s.area();
        let roomy = screen.height > 24;
        let bounds = if self == Self::Plain {
            crate::layout::workspace(screen)
        } else {
            inset(screen, if screen.width >= 100 { 4 } else { 2 })
        };
        let split = self.split(screen);
        let content = if split {
            let width = (screen.width / 3).clamp(36, 46);
            workspace(
                s,
                Rect::new(bounds.right() - width, 1, width, screen.height - 2),
                self,
            );
            Rect {
                width: bounds.width - width - 4,
                ..bounds
            }
        } else {
            // Only the alternate studies limit the distance between columns.
            match self {
                Self::Plain => bounds,
                Self::Chat => measure(bounds, 98),
                _ => measure(bounds, 116),
            }
        };
        let top = u16::from(roomy && self != Self::Plain);
        header(
            s,
            row(content, top),
            self,
            "fix-flaky-test",
            self == Self::Plain,
        );
        // A plain transcript reserves a cell for the scrollbar on either
        // side. The frame corners extend back into those two cells.
        let content = if self == Self::Plain {
            inset(content, 1)
        } else {
            content
        };
        let first = if roomy && self != Self::Plain { 4 } else { 2 };
        let body = band(content, first, screen.height - first);
        let height = if self == Self::Plain {
            3
        } else if roomy {
            6
        } else {
            4
        };
        (body, band(content, screen.height - height, height))
    }

    pub(super) fn paint(self, s: &mut Sheet, r: Rect, y: u16, msg: &Message<'_>) -> u16 {
        if self == Self::Previous {
            return msg.paint(s, r, y);
        }
        let mut block = band(r, y, msg.height());
        let wide = msg.lines.iter().map(|v| cols(v)).max().unwrap_or_default();
        match msg.kind {
            Kind::Question => {
                match self {
                    Self::Chat => {
                        block.width = wide + 2 * INSET;
                        block.x = r.right() - block.width;
                        s.fill(block, Selected);
                        // Half-cell caps give the text breathing room while
                        // keeping the same message anchors as the plain view.
                        if !s.ascii {
                            s.text(block.x, y - 1, Selected, &"▄".repeat(block.width.into()));
                            s.text(
                                block.x,
                                block.bottom(),
                                Selected,
                                &"▀".repeat(block.width.into()),
                            );
                        }
                    }
                    Self::Plain => {
                        s.bold(r.x, y, Focus, "›");
                    }
                    Self::Work | Self::WorkTests => {}
                    Self::Previous => unreachable!(),
                }
                for (i, line) in msg.lines.iter().enumerate() {
                    s.bold(block.x + INSET, y + i as u16, Text, line);
                }
                s.part(block, "UserTurn");
            }
            Kind::Reply => {
                for (i, line) in msg.lines.iter().enumerate() {
                    inline(s, block.x + INSET, y + i as u16, line, self);
                }
                s.part(block, "Reply");
            }
            Kind::Command => {
                let room = block.width.saturating_sub(wide + 2 * INSET);
                if self != Self::Plain {
                    s.fill(block, Panel);
                }
                let offset = if self != Self::Plain && room >= 2 {
                    2
                } else {
                    0
                };
                s.text(block.x + offset, y, Muted, "$");
                for (i, line) in msg.lines.iter().enumerate() {
                    s.text(block.x + offset + INSET, y + i as u16, Info, line);
                }
                s.part(block, "Code");
            }
        }
        block.bottom()
    }

    pub(super) fn dock(
        self,
        s: &mut Sheet,
        edit: Rect,
        first: usize,
        end: usize,
        running: Option<&str>,
    ) {
        if first > 0 {
            s.key("Up", HISTORY[end - 2].0);
            s.key("PageUp", HISTORY[end - 2].0);
        }
        if end < HISTORY.len() {
            s.key("Down", HISTORY[end].0);
            s.key("PageDown", HISTORY[end].0);
            s.key("End", "long");
            s.key("Ctrl+End", "long");
        }
        for (key, target) in [
            ("d", self.file()),
            ("t", "shell"),
            ("Esc", "@back"),
            ("/", "commands"),
            ("?", "help"),
        ] {
            s.key(key, target);
        }
        if self == Self::Plain {
            crate::dock::conversation(s, edit, HISTORY.len() - end, running);
            return;
        }
        // Keep the other layout studies intact for comparison.
        let summary = self.summary_height(s.area());
        if summary > 0 {
            let area = band(edit, edit.y - summary, summary - 1);
            let p = inset(area, INSET);
            s.text(p.x, p.y, Muted, "改动");
            s.end(p, p.y, Good, "✓ 48 个测试通过");
            s.hit(row(p, p.y), "shell");
            file_list(s, p, p.y + 1, self, false);
            s.part(area, "WorkspaceRail");
        }
        let past = end < HISTORY.len();
        let tall = edit.height > 4;
        let r = band(edit, edit.y, 3);
        let inner = inset(r, INSET);
        let y = r.y + 1;
        s.fill(r, if self == Self::Chat { Field } else { Panel });
        s.bold(inner.x, y, Focus, "❯");
        s.text(inner.x + 2, y, Muted, "继续提问…");
        if past {
            let label = format!("↓ {} 轮   End", HISTORY.len() - end);
            let link = Rect::new(inner.right() - cols(&label), y, cols(&label), 1);
            s.link(link.x, link.y, Focus, &label, "long");
            s.part(link, "Latest");
        } else {
            s.link(inner.right() - 6, y, Muted, "/ 命令", "commands");
        }
        s.part(r, "Composer");
        let status = edit.bottom() - 1 - u16::from(tall);
        let x = inner.x;
        let a = s.text(x, status, Sub, "deepseek-chat");
        s.hit(Rect::new(x, status, a - x, 1), "models");
        let b = s.text(a + 2, status, Muted, "·  审阅");
        s.hit(Rect::new(a + 5, status, 4, 1), "perm_review");
        let c = s.text(b + 2, status, Muted, "·  24%");
        s.hit(Rect::new(b + 5, status, 3, 1), "performance");
        let right = inner.right();
        if self.work() && !self.split(s.area()) && self.summary_height(s.area()) == 0 {
            let label = if right - c >= 26 {
                "2 个文件   +5 −2    ✓ 48"
            } else {
                "2 个文件  ✓ 48"
            };
            let a = s.end(inner, status, Sub, label);
            s.hit(Rect::new(a, status, 8, 1), self.file());
            s.hit(Rect::new(right - 4, status, 4, 1), "shell");
        } else {
            let hint = if self.split(s.area()) {
                "? 帮助"
            } else {
                "d 改动   t 测试"
            };
            let left = s.end(inner, status, Muted, hint);
            if self.split(s.area()) {
                s.hit(Rect::new(left, status, 6, 1), "help");
            } else {
                s.hit(Rect::new(left, status, 6, 1), self.file());
                s.hit(Rect::new(right - 6, status, 6, 1), "shell");
            }
        }
        s.part(row(edit, status), "StatusLine");
    }
}

pub fn page(s: &mut Sheet, title: &str) -> Rect {
    let bounds = s.area();
    let r = crate::layout::workspace(bounds);
    let tall = bounds.height > 24;
    header(s, row(r, u16::from(tall)), Layout::Plain, title, false);
    let top = if tall { 4 } else { 2 };
    band(inset(r, 1), top, r.height - top)
}

fn header(s: &mut Sheet, r: Rect, layout: Layout, title: &str, conversation: bool) {
    for (key, target) in [
        ("Ctrl+R", "session_switch"),
        ("Ctrl+F", "prompts"),
        ("F1", "help"),
        ("F2", "settings"),
        ("Ctrl+K", "palette"),
    ] {
        s.key(key, target);
    }
    let y = r.y;
    let x = r.x;
    let mark = s.bold(x, y, Focus, "kazi");
    s.hit(Rect::new(x, y, 4, 1), "idle");
    s.text(mark + 2, y, Muted, "/");
    let end = s.bold(mark + 5, y, Text, title);
    s.hit(Rect::new(mark + 5, y, end - mark - 5, 1), "session_switch");
    if conversation {
        crate::dock::session::header(s, r);
        s.part(r, "WorkspaceHeader");
        return;
    }
    let path = if layout.split(s.area()) {
        "Ctrl+R 会话"
    } else {
        "~/Code/kazi"
    };
    let x = s.end(r, y, Muted, path);
    s.hit(Rect::new(x, y, cols(path), 1), "session_switch");
    s.part(r, "WorkspaceHeader");
}

// Emphasize the small part of the answer the reader can act on.
fn inline(s: &mut Sheet, mut x: u16, y: u16, mut line: &str, layout: Layout) {
    const MARKS: [(&str, Role); 6] = [
        ("fixtures.rs", Info),
        ("tests.rs", Info),
        ("context::pinned", Info),
        ("context::compact", Info),
        ("20 轮", Good),
        ("48 个库测试", Good),
    ];
    while let Some((i, word, tone)) = MARKS
        .iter()
        .filter_map(|&(word, tone)| line.find(word).map(|i| (i, word, tone)))
        .min_by_key(|item| item.0)
    {
        x = s.text(x, y, Sub, &line[..i]);
        let side = layout.split(s.area());
        let target = match word {
            "fixtures.rs" if side => "@fixture",
            "tests.rs" if side => "@tests",
            "fixtures.rs" => "diff",
            "tests.rs" => "diff_two",
            _ => "shell",
        };
        s.hit(Rect::new(x, y, cols(word), 1), target);
        x = s.text(x, y, tone, word);
        line = &line[i + word.len()..];
    }
    s.text(x, y, Sub, line);
}

fn file_list(s: &mut Sheet, p: Rect, top: u16, layout: Layout, preview: bool) {
    let selected = usize::from(layout == Layout::WorkTests);
    for (i, (file, add, del)) in crate::work::FILES.iter().enumerate() {
        let yy = top + i as u16;
        let active = i == selected && preview;
        if active {
            s.fill(row(p, yy), Field);
            s.text(p.x, yy, Focus, "›");
        }
        s.text(
            p.x + if preview { 2 } else { 0 },
            yy,
            if active { Text } else { Sub },
            file,
        );
        s.text(p.right() - 7, yy, Good, add);
        s.text(p.right() - 3, yy, Bad, del);
        let targets = if preview {
            ["@fixture", "@tests"]
        } else {
            ["diff", "diff_two"]
        };
        s.hit(row(p, yy), targets[i]);
    }
}

fn workspace(s: &mut Sheet, r: Rect, layout: Layout) {
    s.fill(r, Panel);
    let p = inset(r, 2);
    let x = p.x;
    let y = r.y + 1;
    let second = layout == Layout::WorkTests;
    s.bold(x, y, Text, "文件改动");
    s.end(p, y, Muted, "Tab 切换");
    let next = if second { "@fixture" } else { "@tests" };
    s.hit(row(p, y), next);
    s.key("Tab", next);
    s.text(x, y + 2, Muted, "src/agent/context/");
    file_list(s, p, y + 3, layout, true);
    let start = y + if r.height >= 28 { 8 } else { 6 };
    s.text(x, start, Muted, if second { "L53" } else { "L19" });
    s.end(p, start, Sub, "d 完整差异");
    let lines: &[(&str, Role)] = if second {
        &[
            ("− let path = shared_dir();", Bad),
            ("+ let dir = fixture();", Good),
            ("+ let path = dir.path();", Good),
        ]
    } else {
        &[
            ("− shared_tempdir()", Bad),
            ("+ tempfile::Builder::new()", Good),
            ("+     .prefix(\"kazi-\")", Good),
            ("+     .tempdir().unwrap()", Good),
        ]
    };
    for (i, (line, color)) in lines.iter().enumerate() {
        s.text(x, start + 2 + i as u16, *color, line);
    }
    s.hit(band(p, start, 6), layout.file());
    let bottom = start + if r.height >= 28 { 9 } else { 7 };
    s.bold(x, bottom, Text, "库测试");
    s.end(p, bottom, Muted, "t 输出");
    s.text(x, bottom + 2, Sub, "cargo test --lib");
    s.text(x, bottom + 3, Good, "✓ 48 个测试通过");
    s.end(p, bottom + 3, Muted, "12.4s");
    s.hit(band(p, bottom, 4), "shell");
    s.text(x, p.bottom() - 2, Muted, "~/Code/kazi");
    s.part(r, "WorkspaceRail");
}
