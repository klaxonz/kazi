//! Conversation geometry belongs to the text, independent of the page that
//! owns the composer. All positions and line widths are terminal cells.
use crate::kit::*;
use unicode_segmentation::UnicodeSegmentation;
mod replay;
mod views;
pub use replay::replay;
pub use views::page;
pub use views::Layout;

pub const INSET: u16 = 2;
pub const MESSAGE_GAP: u16 = 1;
pub const TURN_GAP: u16 = 2;

fn soft_break(left: &str, right: &str) -> bool {
    // Prefer whole identifiers, filenames and words. Keep Chinese closing
    // punctuation with the text on its left, and an opener with its right.
    if "，。；：？！、）】》」”’.,;:!?)]".contains(right) || "（【《「“‘([".contains(left)
    {
        return false;
    }
    left == " " || right == " " || cols(left) > 1 || cols(right) > 1
}

fn wrap(text: &str, width: u16) -> Vec<&str> {
    let mut lines = Vec::new();
    for mut line in text.split('\n') {
        while cols(line) > width {
            let mut last = "";
            let mut taken = 0;
            let mut boundary = 0;
            for (i, ch) in line.grapheme_indices(true) {
                if i > 0 && soft_break(last, ch) {
                    boundary = i;
                }
                taken += cols(ch);
                if taken > width {
                    if boundary == 0 {
                        boundary = i;
                    }
                    break;
                }
                last = ch;
            }
            assert!(boundary > 0, "cell width too small for text");
            lines.push(line[..boundary].trim_end());
            line = line[boundary..].trim_start();
        }
        lines.push(line);
    }
    lines
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Question,
    Reply,
    Command,
}

struct Message<'a> {
    kind: Kind,
    lines: Vec<&'a str>,
}

impl<'a> Message<'a> {
    fn new(r: Rect, text: &'a str, kind: Kind) -> Self {
        Self {
            kind,
            lines: wrap(text, r.width - 2 * INSET),
        }
    }

    fn height(&self) -> u16 {
        self.lines.len() as u16
    }

    /// Return the next free row after the message, before any spacing.
    fn paint(&self, s: &mut Sheet, r: Rect, y: u16) -> u16 {
        let block = band(r, y, self.height());
        if self.kind == Kind::Question {
            s.fill(block, Panel);
            s.rail(block, Muted);
        } else if self.kind == Kind::Command {
            s.text(r.x, y, Muted, "$");
        }
        for (i, line) in self.lines.iter().enumerate() {
            let tone = if self.kind == Kind::Command {
                Info
            } else {
                Text
            };
            s.text(block.x + INSET, y + i as u16, tone, line);
        }
        s.part(
            block,
            match self.kind {
                Kind::Question => "UserTurn",
                Kind::Reply => "Reply",
                Kind::Command => "Code",
            },
        );
        block.bottom()
    }
}

/// Return the start of the next block in the same exchange.
pub fn question(s: &mut Sheet, r: Rect, y: u16, prompt: &str) -> u16 {
    Layout::Plain.paint(s, r, y, &Message::new(r, prompt, Kind::Question)) + MESSAGE_GAP
}

pub fn answer(s: &mut Sheet, r: Rect, y: u16, text: &str) -> u16 {
    Layout::Plain.paint(s, r, y, &Message::new(r, text, Kind::Reply)) + MESSAGE_GAP
}

/// Each step selects the last visible exchange. A window resize reflows
/// complete messages at that anchor instead of scrolling to a different one.
const HISTORY: &[(&str, &str, &[&str])] = &[
    (
        "",
        "这次构建卡在哪里？",
        &["编译已经结束，失败的是 context::pinned。它在读取测试数据时找不到文件。"],
    ),
    (
        "long_2",
        "只跑这条测试试试。",
        &["单独跑了 20 次，都通过了。失败只出现在整组并行运行时。"],
    ),
    (
        "long_3",
        "最近有人改过这段代码吗？",
        &["最近一次修改在测试数据的清理逻辑里。用例结束后，会删除整个临时目录。"],
    ),
    (
        "long_4",
        "检查一下哪些测试共用了目录。",
        &[
            "context::pinned 和 context::compact 都从 fixtures.rs 取路径，拿到的是同一个目录。",
            "我把清理操作和读取操作的时间记到了同一份日志里。",
        ],
    ),
    (
        "long_5",
        "日志里能看出先后顺序吗？",
        &["能。compact 删掉目录后，pinned 才开始读取文件。两次操作只隔了 3 毫秒。"],
    ),
    (
        "long_6",
        "那直接改成串行呢？",
        &["串行能避开这次冲突，但整组测试都会变慢。给每个用例分配独立目录，就能保留并行。"],
    ),
    (
        "long_7",
        "那就用独立目录。只改测试相关的代码。",
        &[
            "我先检查一下其他用例有没有依赖固定路径。",
            "改好了。fixtures.rs 分配独立目录，tests.rs 在用例结束时清理它。",
        ],
    ),
    (
        "long_8",
        "保持并行，先把这两个用例连续跑 20 轮，再跑一遍完整的库测试。",
        &["20 轮都没再失败，48 个库测试也全部通过。"],
    ),
    (
        "long",
        "我想在本地复查，怎么只跑这两个用例？",
        &["在仓库根目录运行这条命令。"],
    ),
];

fn exchange(body: Rect, index: usize, replacement: Option<&str>) -> Vec<Message<'_>> {
    let (_, question, replies) = HISTORY[index];
    let mut messages = vec![Message::new(body, question, Kind::Question)];
    if let Some(text) = replacement {
        messages.push(Message::new(body, text, Kind::Reply));
    } else {
        messages.extend(replies.iter().map(|v| Message::new(body, v, Kind::Reply)));
    }
    if index + 1 == HISTORY.len() {
        messages.push(Message::new(
            body,
            "cargo test --lib -- context::pinned context::compact",
            Kind::Command,
        ));
    }
    messages
}

fn exchange_height(messages: &[Message<'_>]) -> u16 {
    messages.iter().map(Message::height).sum::<u16>() + MESSAGE_GAP * (messages.len() as u16 - 1)
}

/// Return the first visible turn and the next available line in the exchange.
/// A replay can freeze the last reply before the final test result arrives.
fn history(
    s: &mut Sheet,
    body: Rect,
    layout: Layout,
    end: usize,
    last_reply: Option<&str>,
) -> (usize, u16) {
    // Keep the last exchange and one clear row above the composer. Never
    // show a dangling question just because there is one free row.
    let mut turns = Vec::new();
    let mut used = 0;
    for index in (0..end).rev() {
        let messages = exchange(body, index, last_reply.filter(|_| turns.is_empty()));
        let height = exchange_height(&messages);
        let extra = if turns.is_empty() { 0 } else { TURN_GAP };
        if used + extra + height > body.height {
            break;
        }
        used += extra + height;
        turns.push(messages);
    }
    assert!(!turns.is_empty());
    let first = end - turns.len();
    let mut y = body.y;
    for messages in turns.iter().rev() {
        for msg in messages {
            y = layout.paint(s, body, y, msg) + MESSAGE_GAP;
        }
        y += TURN_GAP - MESSAGE_GAP;
    }
    (first, y - TURN_GAP + MESSAGE_GAP)
}

pub fn transcript(s: &mut Sheet, id: &str, layout: Layout) {
    let (r, edit) = layout.frame(s);
    let composing = id == "long_draft";
    let turn = if composing { "long" } else { id };
    let end = HISTORY.iter().position(|item| item.0 == turn).unwrap() + 1;
    let bottom = edit.y - layout.summary_height(s.area()) - 1;
    let body = band(r, r.y, bottom - r.y);
    let (first, next) = history(s, body, layout, end, None);
    if layout == Layout::Plain && turn == "long" {
        crate::dock::session::receipt(s, r, next, edit.y);
    }
    if composing && layout == Layout::Plain {
        crate::dock::draft(s, edit);
        return;
    }
    if layout != Layout::Previous {
        layout.dock(s, edit, first, end, None);
        if layout == Layout::Plain {
            if id == "long" {
                crate::dock::Dock::bind_prompt(s, edit, "long_draft");
                s.key("Tab", "long_draft");
            }
            s.key("f", "find_parallel");
            s.key("Ctrl+F", "find_parallel");
            s.key("r", "run_suite");
            s.key("v", "suite_passed");
        }
        return;
    }
    if first > 0 || end < HISTORY.len() {
        let track = body.height as usize;
        let top = first * track / HISTORY.len();
        let end_mark = end * track / HISTORY.len();
        for i in 0..track {
            let tone = if (top..end_mark).contains(&i) {
                Sub
            } else {
                Rule
            };
            s.text(r.right() - 1, r.y + i as u16, tone, "│");
        }
    }
    crate::shell::previous_composer(s, edit);
    s.key("Esc", "@back");
    let last = r.bottom() - 1;
    let mut actions = Vec::new();
    if first > 0 {
        let prev = HISTORY[end - 2].0;
        s.key("PageUp", prev);
        actions.push(("Up", "Earlier", prev));
    }
    if end < HISTORY.len() {
        let next = HISTORY[end].0;
        s.key("PageDown", next);
        s.key("Ctrl+End", "long");
        actions.push(("Down", "Later", next));
        actions.push(("End", "Latest", "long"));
        let label = format!("↓ {} new", HISTORY.len() - end);
        let marker = Rect::new(r.right() - cols(&label), last, cols(&label), 1);
        s.link(marker.x, last, Focus, &label, "long");
        s.part(marker, "Latest");
    } else {
        actions.push(("d", "View diff", "diff"));
        actions.push(("t", "Tests", "shell"));
    }
    s.actions(r, last, &actions);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_preserves_mixed_text_and_graphemes() {
        assert_eq!(wrap("一二三四。", 8), ["一二三", "四。"]);
        assert_eq!(
            wrap("看看 src/lib.rs 再说", 12),
            ["看看", "src/lib.rs", "再说"]
        );
        assert_eq!(wrap("a\u{301}bcdefgh", 4), ["a\u{301}bcd", "efgh"]);
        assert_eq!(wrap("第一行\n\n第二行", 6), ["第一行", "", "第二行"]);
    }
}
