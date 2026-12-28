//! Replay the test run and search the same transcript, without replacing the
//! conversation with an unrelated example or moving the typing row.
use super::{exchange, exchange_height, history, Layout, HISTORY, INSET, MESSAGE_GAP, TURN_GAP};
use crate::kit::*;

pub fn replay(s: &mut Sheet, id: &str) {
    let (r, edit) = Layout::Plain.frame(s);
    let body = band(r, r.y, edit.y - 1 - r.y);
    if id.starts_with("find_") {
        find(s, body, edit, id);
        return;
    }

    let open = id == "run_log";
    let running = matches!(id, "run_suite" | "run_log");
    let stopped = id == "suite_stopped";
    let total = HISTORY.len() - 1;
    let (reply, rows) = if stopped {
        (Some("库测试已停止，两个文件的改动都已保留。"), 1)
    } else if running {
        (
            Some("两个用例连续通过了 20 轮。正在跑完整的库测试。"),
            if open { 7 } else { 3 },
        )
    } else {
        (None, 2)
    };
    // Keep the question stationary as the compact log becomes a receipt.
    let space = band(body, body.y, body.height - rows.max(3) - MESSAGE_GAP);
    let (_, y) = history(s, space, Layout::Plain, total, reply);
    let content = inset(body, INSET);
    let toggle = if open { "run_suite" } else { "run_log" };
    if running {
        let block = band(body, y, rows);
        s.text(body.x, y, Muted, if open { "▾" } else { "▸" });
        let end = s.bold(content.x, y, Text, "cargo test --lib");
        s.text(
            end + 3,
            y,
            Muted,
            if open { "Tab 收起" } else { "Tab 展开" },
        );
        s.end(content, y, Focus, "运行中  8.2s");
        let logs = [
            "running 48 tests",
            "test context::setup ... ok",
            "test context::fixture ... ok",
            "test context::budget ... ok",
            "test context::compact ... ok",
            "test context::pinned ... ok",
        ];
        for (i, line) in logs[logs.len() + 1 - rows as usize..].iter().enumerate() {
            let yy = y + 1 + i as u16;
            if let Some(prefix) = line.strip_suffix("ok") {
                let end = s.text(content.x, yy, Muted, prefix);
                s.text(end, yy, Good, "ok");
            } else {
                s.text(content.x, yy, Muted, line);
            }
        }
        s.hit(block, toggle);
        s.part(block, "CommandOutput");
    } else if stopped {
        s.link(content.x, y, Sub, "r 重新运行", "run_suite");
        s.part(row(body, y), "Notice");
    } else {
        for (i, (file, add, del)) in crate::work::FILES.iter().enumerate() {
            let yy = y + i as u16;
            let name = s.text(content.x, yy, Muted, "src/agent/context/");
            s.text(name, yy, Info, file);
            s.text(name + 15, yy, Good, add);
            s.text(name + 19, yy, Bad, del);
            s.hit(Rect::new(content.x, yy, 39, 1), ["diff", "diff_two"][i]);
        }
        s.part(band(body, y, 2), "Receipt");
    }
    Layout::Plain.dock(s, edit, 0, HISTORY.len(), running.then_some(toggle));
    s.key("r", "run_suite");
    s.key("v", "suite_passed");
    s.key("f", "find_parallel");
}

fn find(s: &mut Sheet, body: Rect, edit: Rect, id: &str) {
    let query = "并行";
    let matches = HISTORY
        .iter()
        .enumerate()
        .filter(|(_, (_, question, answers))| {
            question.contains(query) || answers.iter().any(|a| a.contains(query))
        })
        .map(|(i, _)| i)
        .collect::<Vec<_>>();
    let states = ["find_group", "find_serial", "find_parallel"];
    assert_eq!(matches.len(), states.len());
    let cursor = s.cursor(id, &states);
    let target = matches[cursor];
    let jump = HISTORY[target].0;
    // Use the lines after an early match too. Reserve the matched exchange
    // first, so it cannot disappear when a narrow window wraps a long reply.
    let cost = |i: usize| exchange_height(&exchange(body, i, None));
    let mut end = target + 1;
    let mut used = cost(target);
    while end < HISTORY.len() {
        let next = TURN_GAP + cost(end);
        if used + next > body.height {
            break;
        }
        used += next;
        end += 1;
    }
    let (first, _) = history(s, body, Layout::Plain, end, None);
    let mut turn = first;
    let mut cells = vec![];
    for p in &s.parts {
        if p.action == "UserTurn" {
            turn += 1;
        }
        if turn != target + 1 || !matches!(p.action.as_str(), "UserTurn" | "Reply") {
            continue;
        }
        // Keep the match intact even if it straddles the line break.
        for y in p.area.y..p.area.bottom() {
            for x in p.area.x + INSET..p.area.right() - INSET {
                if s.grid[(x, y)].symbol().trim().is_empty() {
                    continue;
                }
                cells.push((x, y));
            }
        }
    }
    let hit = cells
        .windows(2)
        .find(|pair| s.grid[pair[0]].symbol() == "并" && s.grid[pair[1]].symbol() == "行")
        .expect("search result must be visible");
    for &(x, y) in hit {
        s.highlight(Rect::new(x, y, 2, 1));
    }

    crate::dock::search(s, edit, query, &states, cursor, jump);
}
