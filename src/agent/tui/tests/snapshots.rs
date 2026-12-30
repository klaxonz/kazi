use ratatui::backend::TestBackend;
use ratatui::Terminal;

use super::{frame_rows, test_screen};
use crate::agent::tui::approval::PendingApproval;
use crate::agent::tui::overlay::{self, Help, Overlay, Palette};
use crate::agent::tui::settings::SettingsPanel;
use crate::agent::tui::transcript::{TaskAudit, TaskCheck, TaskReceipt, TaskStatus, TurnUsage};
use crate::agent::tui::{next_ask_id, split_provider_desc, ApprovalAsk, AskOrigin, Screen};
use crate::tools::PermissionMode;

/// One scenario paints a transcript into a fresh screen.
type Snapshot = fn(&mut Screen);

fn scenarios() -> Vec<(&'static str, Snapshot, &'static str)> {
    // (name, paint function, one-line description for the index)
    vec![
        (
            "idle",
            snap_idle,
            "welcome with project history and a quiet editor",
        ),
        ("draft", snap_draft, "a multiline draft before sending"),
        (
            "mentions",
            snap_mentions,
            "path completion in the middle of an existing message",
        ),
        (
            "plan",
            snap_plan,
            "current step, completion count and plan reader",
        ),
        (
            "jobs",
            snap_jobs,
            "live background jobs with the selected command and its output",
        ),
        (
            "rewind",
            snap_rewind,
            "select a previous question before reviewing the scope",
        ),
        (
            "scope",
            snap_scope,
            "check chat and file consequences before rewinding",
        ),
        (
            "undo",
            snap_undo,
            "preview exact checkpoint ownership and file operations",
        ),
        (
            "risk",
            snap_risk,
            "a force push with consequences, directory and explicit choices",
        ),
        (
            "commands",
            snap_commands,
            "inline command choices and the selected result",
        ),
        (
            "arguments",
            snap_arguments,
            "parameter choices before filling a command",
        ),
        (
            "followups",
            snap_followups,
            "interrupted task, paused messages and an unsent draft",
        ),
        (
            "exit_draft",
            snap_exit_draft,
            "explicit local save, discard, or return to a private draft",
        ),
        (
            "queue",
            snap_queue,
            "paused follow-ups and their target model",
        ),
        (
            "copied",
            snap_copied,
            "temporary confirmation beside the draft",
        ),
        (
            "failure",
            snap_failure,
            "a provider error with recovery actions",
        ),
        (
            "models",
            snap_models,
            "model availability and a selected backup after a failure",
        ),
        (
            "session_switch",
            snap_switch,
            "previous session, private draft and current conversation",
        ),
        (
            "branch_point",
            snap_branch_point,
            "revising an earlier question in a separate conversation",
        ),
        (
            "sessions",
            snap_sessions,
            "full-text results, favorites and a conversation preview",
        ),
        (
            "performance",
            snap_performance,
            "model timings, success rate and cost after a fallback",
        ),
        (
            "interrupted",
            snap_interrupted,
            "review before repeating a task that made progress",
        ),
        (
            "retrying",
            snap_retrying,
            "a rate limit and countdown before the next attempt",
        ),
        (
            "diagnostic",
            snap_diagnostic,
            "the original response in the error reader",
        ),
        (
            "recovered",
            snap_recovered,
            "a previous error after a successful reply",
        ),
        (
            "working",
            snap_working,
            "plan compass, compact tool rows and a streaming answer above the editor",
        ),
        (
            "long",
            snap_conversation,
            "nine turns in the default conversation column",
        ),
        (
            "shell",
            snap_shell,
            "a sequence of commands and compact results",
        ),
        ("help", snap_help, "the help overlay, hanging-indented wrap"),
        (
            "approval",
            snap_approval,
            "a command awaiting a decision with no default authorization",
        ),
        (
            "prompts",
            snap_prompts,
            "recent prompts in transcript search",
        ),
        (
            "search",
            snap_search,
            "matched text in messages and tool results",
        ),
        (
            "palette",
            snap_palette,
            "command search above an unfinished message",
        ),
        (
            "permissions",
            snap_permissions,
            "reviewing a permission change from the composer",
        ),
        (
            "nohits",
            snap_no_hits,
            "empty search with the current query",
        ),
        (
            "diff",
            snap_diff,
            "a multi-file patch with wrapped lines and hunk headers",
        ),
        (
            "reading",
            snap_reading,
            "Chinese prose, nested lists, links and a responsive table",
        ),
        (
            "reader",
            snap_reader,
            "a matching line in a fenced code block",
        ),
        (
            "groups",
            snap_groups,
            "eight calls with failure, cancellation, denial and skipped work",
        ),
        (
            "expanded",
            snap_expanded,
            "individual calls with one result expanded in place",
        ),
        (
            "parallel",
            snap_parallel_sidebar,
            "concurrent calls with the optional plan sidebar",
        ),
        (
            "progress",
            snap_progress,
            "live command output and a queued follow-up during a plan",
        ),
        (
            "preview",
            snap_preview,
            "a saved session opened at a search result",
        ),
        (
            "review_changes",
            snap_review_changes,
            "selecting files and reading a patch before any write",
        ),
        (
            "conflict",
            snap_conflict,
            "reviewing external edits before an explicit overwrite",
        ),
        (
            "settings",
            snap_settings,
            "aligned settings and their scope",
        ),
        ("receipt", snap_receipt, "task details after a failed check"),
        (
            "tasks",
            snap_tasks,
            "searchable history with a selected task and its check result",
        ),
        (
            "completed",
            snap_completed,
            "a completed task with file counts, a passing check and review actions",
        ),
        (
            "browse",
            snap_browse,
            "a focused tool row and new output in the composer footer",
        ),
    ]
}

fn sample(setup: Snapshot) -> Screen {
    let mut s = test_screen();
    s.session_name = "fix-flaky-test".into();
    s.git_branch = Some("main".into());
    s.provider_desc = "openai-compatible deepseek-chat (https://api.deepseek.com/v1)".into();
    let (m, e) = split_provider_desc(&s.provider_desc.clone());
    s.provider_model = m;
    s.model_provider = Some("deepseek".into());
    s.provider_endpoint = e;
    setup(&mut s);
    s
}

#[test]
fn every_scene_survives_resize_without_reusing_out_of_bounds_actions() {
    use crate::agent::tui::theme::{Theme, ThemeName};
    use unicode_width::UnicodeWidthStr;
    // Keep the same state between frames. This exercises cached layouts,
    // scroll anchors, collapsed panels, query hits and target invalidation.
    for (name, setup, _) in scenarios() {
        let mut s = sample(setup);
        for (index, (w, h)) in [
            (140, 40),
            (116, 15),
            (100, 30),
            (60, 20),
            (48, 10),
            (31, 9),
            (19, 6),
            (12, 4),
            (8, 3),
            (80, 24),
            (160, 44),
        ]
        .into_iter()
        .enumerate()
        {
            s.theme = Theme::for_name(ThemeName::ALL[index % ThemeName::ALL.len()]);
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal.draw(|f| s.draw(f)).unwrap();
            let inside = |area: ratatui::layout::Rect| {
                assert!(
                    area.is_empty() || (area.right() <= w && area.bottom() <= h),
                    "{name} {w}x{h} {area:?}"
                );
            };
            for area in s.composer_hits.borrow().regions() {
                inside(area);
            }
            if let Some(hit) = s.overlay_hit.get() {
                inside(hit.area);
                inside(hit.footer);
                if let Some(area) = hit.feedback {
                    inside(area);
                }
                assert!(hit.step > 0);
                if hit.shown > 0 && !hit.area.is_empty() {
                    assert!(
                        (hit.shown - 1) * usize::from(hit.step) < usize::from(hit.area.height),
                        "{name} {w}x{h} {hit:?}"
                    );
                }
            }
            for line in frame_rows(&terminal) {
                assert_eq!(line.width(), usize::from(w), "{name} {w}x{h} {line:?}");
                assert!(!line.chars().any(char::is_control));
            }
        }
    }
}

#[test]
fn menus_use_the_last_row_until_help_is_requested() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
    for (name, setup, _) in scenarios() {
        let mut s = sample(setup);
        let Some(menu) = s.overlay.as_ref() else {
            continue;
        };
        if !menu.can_toggle_keys() || matches!(menu, Overlay::Changeset(_)) {
            continue;
        }
        for (w, h) in [(60, 20), (80, 24), (120, 34), (210, 57)] {
            let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
            term.draw(|f| s.draw(f)).unwrap();
            let original = frame_rows(&term);
            let quiet = s.overlay_hit.get().unwrap();
            match name {
                "permissions" => assert!(original.last().unwrap().contains("Enter apply")),
                "models" => assert!(original.last().unwrap().contains("F8 retry")),
                _ => assert!(quiet.footer.is_empty(), "{name} {w}x{h}"),
            }
            assert!(original[0].trim_end().ends_with("F1"));
            assert!(!s.menu_key(KeyEvent::new(KeyCode::F(1), KeyModifiers::CONTROL)));
            let mut held = KeyEvent::from(KeyCode::F(1));
            held.kind = KeyEventKind::Repeat;
            assert!(s.menu_key(held) && !s.menu_keys);
            assert!(s.menu_key(KeyCode::F(1).into()));
            term.draw(|f| s.draw(f)).unwrap();
            let open = s.overlay_hit.get().unwrap();
            assert!(!open.footer.is_empty(), "{name} {w}x{h}");
            assert_eq!(open.footer.bottom(), h);
            assert!(
                frame_rows(&term)[usize::from(open.footer.y)].contains("Esc"),
                "{name} {w}x{h}"
            );
            // Hit areas cover only the displayed choices. Short lists
            // may already show every item, even with the legend expanded.
            assert!(quiet.shown >= open.shown, "{name} {w}x{h}");
            if name == "settings" {
                assert!(quiet.area.height > open.area.height, "{name} {w}x{h}");
            }
            assert!(s.menu_key(KeyCode::F(1).into()));
            term.draw(|f| s.draw(f)).unwrap();
            assert_eq!(frame_rows(&term), original, "{name} {w}x{h}");
        }
        assert!(s.menu_key(KeyCode::F(1).into()));
        s.close_overlay();
        assert!(!s.menu_keys);
    }
}

#[test]
fn confirmations_do_not_survive_an_invisible_overlay() {
    use ratatui::crossterm::event::KeyCode;
    for (name, setup, _) in scenarios().into_iter().filter(|(name, ..)| {
        matches!(
            *name,
            "scope" | "undo" | "sessions" | "review_changes" | "conflict" | "diff"
        )
    }) {
        let mut s = sample(setup);
        let key = match name {
            "undo" => KeyCode::Char('y'),
            "conflict" => KeyCode::Char('o'),
            "sessions" => {
                let Some(Overlay::Sessions(browser)) = s.overlay.as_mut() else {
                    panic!("missing sessions")
                };
                assert!(browser.handle_delete_key(KeyCode::Delete.into()));
                KeyCode::Enter
            }
            "diff" => {
                let Some(Overlay::Diff(d)) = s.overlay.as_mut() else {
                    panic!("missing diff")
                };
                d.confirm_undo = true;
                KeyCode::Char('y')
            }
            _ => KeyCode::Enter,
        };
        for (w, h) in [(120, 34), (8, 3), (60, 20)] {
            let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
            term.draw(|f| s.draw(f)).unwrap();
            let panel = s.overlay.as_ref().unwrap();
            let hit = s.overlay_hit.get();
            assert!(panel.accepts_key(hit, KeyCode::Esc.into(), s.theme));
            if name == "diff" {
                use ratatui::crossterm::event::{KeyEvent, KeyEventKind, KeyModifiers};
                let mut held = KeyEvent::from(key);
                held.kind = KeyEventKind::Repeat;
                assert!(!panel.accepts_key(hit, held, s.theme));
                assert!(!panel.accepts_key(
                    hit,
                    KeyEvent::new(key, KeyModifiers::CONTROL),
                    s.theme
                ));
            }
            assert_eq!(
                panel.accepts_key(hit, key.into(), s.theme),
                w >= 60,
                "{name} at {w}x{h}"
            );
        }
    }
}

#[path = "dialogue.rs"]
mod dialogue;

fn snap_conversation(s: &mut Screen) {
    s.cwd = "~/Code/kazi".into();
    s.provider_model = "deepseek-chat".into();
    s.model_provider = Some("magpie".into());
    s.mode = PermissionMode::Review;
    s.max_context = 128_000;
    s.compaction_policy = crate::config::compaction::Policy::default().resolve(s.max_context);
    s.est_tokens = 30_720;
    for (index, (_, prompt, answers)) in dialogue::HISTORY.iter().enumerate() {
        s.transcript.push_user(*prompt);
        for answer in *answers {
            s.transcript.push_assistant(*answer);
        }
        if index + 1 == dialogue::HISTORY.len() {
            s.transcript
                .push_assistant("$ cargo test --lib -- context::pinned context::compact");
        }
        let audit = TaskAudit {
            usage: Some(TurnUsage {
                input: 6200,
                output: 500,
                cached: 0,
                usd: Some(0.0004),
            }),
            ..Default::default()
        };
        s.transcript.push_task_receipt(TaskReceipt {
            audit,
            id: index as u64 + 1,
            goal: (*prompt).into(),
            elapsed: std::time::Duration::from_millis(7500),
            status: TaskStatus::Completed,
            check: None,
            changes: None,
            undone: false,
        });
    }
}

/// Drive all four composer states with the same Chinese conversation as the
/// offline prototype. The test renders the production widgets, including
/// Markdown, receipts, cursor placement and scrolling at every size.
#[test]
fn single_column_conversation() {
    use ratatui::backend::Backend;

    let export = std::env::var_os("KAZI_TUI_STUDY").map(std::path::PathBuf::from);
    if let Some(path) = &export {
        std::fs::create_dir_all(path).unwrap();
    }
    let mut s = sample(snap_conversation);
    for (state, draft, running) in [
        ("empty", "", false),
        ("one", "保留并行，先跑完这两个用例。", false),
        (
            "two",
            "保留并行，先跑完这两个用例。\n再检查临时目录有没有清理干净。",
            false,
        ),
        ("running", "", true),
    ] {
        s.input.clear();
        s.input.insert_str(draft);
        s.busy = running;
        if running {
            s.transcript.push_user("保留并行，先跑完这两个用例。");
            s.transcript.append_delta("正在检查两个用例的输出。");
        }
        for (w, h) in [
            (60, 20),
            (80, 24),
            (100, 30),
            (120, 34),
            (140, 40),
            (160, 44),
            (210, 57),
        ] {
            let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
            term.draw(|f| s.draw(f)).unwrap();
            let rows = frame_rows(&term);
            let cursor = term.backend_mut().get_cursor_position().unwrap();
            if let Some(path) = &export {
                let record =
                    serde_json::json!({"grid":styled_frame(&term),"cursor":[cursor.x,cursor.y]});
                std::fs::write(
                    path.join(format!("{state}-{w}.json")),
                    serde_json::to_vec(&record).unwrap(),
                )
                .unwrap();
            }
            assert_eq!(cursor.y, h - 1, "{state} at {w}");
            let top = h as usize - if state == "two" { 3 } else { 2 };
            let meta = &rows[top];
            assert!(
                ["◎ deepseek-chat", "Review", "24%", "128k"]
                    .iter()
                    .all(|v| meta.contains(v)),
                "{meta}"
            );
            let text = rows[..top].join("\n");
            assert!(text.contains("context::compact"), "{text}");
            assert!(!text.contains("$0.0004"), "{text}");
            // Normal short answers hide cost by default. Opting in restores
            // the latest completed turn's cost, never a stale running total.
            let prefs = s.reading_prefs;
            let mut with_cost = prefs;
            with_cost.stats.cost = true;
            s.set_reading(with_cost);
            term.draw(|f| s.draw(f)).unwrap();
            let stats = frame_rows(&term)[..top].join("\n");
            assert_eq!(
                stats.matches("$0.0004").count(),
                usize::from(!running),
                "{stats}"
            );
            s.set_reading(prefs);
            assert!(
                !text.contains(" You ") && !text.contains("▚ kazi"),
                "{text}"
            );
            if state == "empty" {
                assert!(rows[top - 1].trim().is_empty());
            } else if running {
                assert!(rows[top - 1].trim().is_empty() && text.contains("正在检查"));
                assert!(rows[top + 1].contains('■') && !rows[top + 1].contains("Queue"));
            } else {
                assert!(rows[top - 1].trim().is_empty());
                assert!(!text.contains("Enter Send") && !text.contains("Ctrl+J new line"));
                for (i, line) in draft.lines().enumerate() {
                    assert!(rows[top + 1 + i].contains(line));
                }
            }
        }
    }
}

/// Render the real workspace at a batch of terminal sizes and dump it, so
/// a layout review can look at the UI instead of guessing from the code.
/// Writes `docs/tui/<scenario>-<w>x<h>.txt`. Opt-in:
///   KAZI_TUI_SNAPSHOT=1 cargo test tui_snapshots -- --nocapture
#[test]
fn tui_snapshots() {
    let frames = std::env::var_os("KAZI_TUI_FRAMES").map(std::path::PathBuf::from);
    if std::env::var("KAZI_TUI_SNAPSHOT").ok().as_deref() != Some("1") && frames.is_none() {
        return;
    }
    let dir = frames
        .as_deref()
        .unwrap_or_else(|| std::path::Path::new("docs/tui"));
    std::fs::create_dir_all(dir).unwrap();
    let scenarios = scenarios();
    let sizes = [
        (60u16, 20u16),
        (80, 24),
        (100, 30),
        (120, 34),
        (140, 40),
        (160, 44),
        (210, 57),
    ];
    let mut index = String::from(
        "# kazi TUI snapshots\n\n\
         Real frames from `Screen::draw`, captured at seven terminal sizes \
         (60x20 up to 210x57). Separate 270x72 tests cover wide transcripts, \
         mouse input and full-screen source reading.\n\n\
         [Open the local viewer](../tui-next/index.html#app/idle) for coloured frames,\n\
         [read the design system](DESIGN.md) or [browse the Rust components](../../src/agent/tui/ui/).\n\n\
         To refresh the reference files from the repository root, run\n\n\
         ```sh\n\
         KAZI_TUI_SNAPSHOT=1 cargo test --locked --lib tui_snapshots\n\
         python docs/tui-next/build.py --capture\n\
         ```\n\n\
         The first command writes fixed-width text files. The second records all\n\
         five themes and ASCII variants for the viewer. Regular tests leave both\n\
         sets of reference files untouched.\n\n\
         | scenario | what it shows |\n|---|---|\n",
    );
    // table first, links after: interleaving them breaks the markdown table
    for (name, _, what) in &scenarios {
        index.push_str(&format!("| `{name}` | {what} |\n"));
    }
    index.push('\n');
    for (name, setup, _) in scenarios {
        for (w, h) in sizes {
            let mut s = sample(setup);
            let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
            term.draw(|f| s.draw(f)).unwrap();
            let rows = frame_rows(&term);
            assert_eq!(rows.len(), usize::from(h), "{name}-{w}x{h}");
            for (i, row) in rows.iter().enumerate() {
                assert_eq!(
                    unicode_width::UnicodeWidthStr::width(row.as_str()),
                    usize::from(w),
                    "{name}-{w}x{h} row {i}"
                );
            }
            let text = rows.join("\n");
            if frames.is_some() {
                // Preserve real per-theme decisions (including monochrome's
                // inverse video), not just substitutions in a dark frame.
                use super::super::theme::{Theme, ThemeName};
                let mut variants = Vec::new();
                for name in ThemeName::ALL {
                    for ascii in [false, true] {
                        if name == ThemeName::Mono && !ascii {
                            continue;
                        }
                        s.theme = Theme::for_name(name);
                        if ascii {
                            s.theme.glyphs = Theme::for_name(ThemeName::Mono).glyphs;
                        }
                        term.draw(|f| s.draw(f)).unwrap();
                        variants.push(styled_frame(&term));
                    }
                }
                let path = dir.join(format!("{name}-{w}x{h}.json"));
                std::fs::write(path, serde_json::to_vec(&variants).unwrap()).unwrap();
            }
            std::fs::write(dir.join(format!("{name}-{w}x{h}.txt")), format!("{text}\n")).unwrap();
        }
        index.push_str(&format!(
            "\n`{name}`: {}",
            sizes
                .iter()
                .map(|(w, h)| format!("[{w}x{h}]({name}-{w}x{h}.txt)"))
                .collect::<Vec<_>>()
                .join(" · ")
        ));
        index.push('\n');
    }
    std::fs::write(dir.join("README.md"), index).unwrap();
}

/// The offline viewer uses measured cells. Never infer a colour, action or
/// terminal width from a plain text snapshot.
type StyledRun = (u16, u16, String, String, String, u16);
fn styled_frame(term: &Terminal<TestBackend>) -> Vec<Vec<StyledRun>> {
    use ratatui::style::Color;
    use unicode_width::UnicodeWidthStr;
    let color = |c| match c {
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        _ => String::new(),
    };
    let b = term.backend().buffer();
    let mut rows = Vec::new();
    for y in b.area.y..b.area.bottom() {
        let mut runs = Vec::new();
        let mut x = b.area.x;
        while x < b.area.right() {
            let start = x;
            let cell = &b[(x, y)];
            let mut line = String::new();
            while x < b.area.right() && b[(x, y)].style() == cell.style() {
                let s = b[(x, y)].symbol();
                line.push_str(s);
                x += s.width().max(1) as u16;
            }
            runs.push((
                start,
                x - start,
                line,
                color(cell.fg),
                color(cell.bg),
                cell.modifier.bits(),
            ));
        }
        rows.push(runs);
    }
    rows
}

/// Browse mode: the keyboard is in the transcript, a card is focused, and
/// rows have arrived below the fold.
fn snap_browse(s: &mut Screen) {
    snap_long(s);
    s.browse.set(true);
    let previous = s.transcript.step_focus(s.transcript.last_tool(), -1);
    s.focus.set(s.transcript.step_focus(previous, -1));
    s.new_lines.set(42);
}

fn snap_prompts(s: &mut Screen) {
    s.transcript
        .push_user("Which tests cover the context budget?");
    s.transcript
        .push_assistant("The context tests run with cargo test --lib.");
    s.transcript.push_user("Run the pinned message tests");
    s.transcript
        .start_tool("build", "run_command", "cargo test --lib pinned");
    s.transcript.finish_tool(
        "build",
        "run_command",
        false,
        "test agent::context::tests::pinned ... ok",
        None,
        140,
    );
    s.transcript
        .push_assistant("The pinned message test passed.");
    s.transcript
        .push_user("What happens when the window shrinks?");
    s.transcript
        .push_assistant("Pinned messages stay in the context.");
    s.input.set_text("Show me the diff".into());
    s.open_search();
}

fn snap_search(s: &mut Screen) {
    snap_prompts(s);
    for ch in "pinned".chars() {
        s.search_key(ratatui::crossterm::event::KeyCode::Char(ch).into());
    }
    s.search_key(ratatui::crossterm::event::KeyCode::Down.into());
}

/// The command palette (Ctrl+K) open over a live transcript.
fn snap_palette(s: &mut Screen) {
    snap_working(s);
    s.input.set_text("Check the remaining tests".into());
    s.overlay = Some(Overlay::Palette(Palette::default()));
}

/// The full-screen diff reader (/diff).
fn snap_diff(s: &mut Screen) {
    snap_working(s);
    s.overlay = Some(Overlay::Diff(overlay::DiffView::new(
        "apply_patch src/agent/context.rs",
        "--- a/context.rs\n+++ b/context.rs\n@@ -40,7 +40,7 @@\n-    let n = compact(&mut msgs);\n+    compact(&mut msgs);\n+    let n = msgs.len();\n--- a/tests.rs\n+++ b/tests.rs\n@@ -52,3 +52,2 @@\n-    // stale\n+    assert_eq!(messages.last().unwrap().text(), \"保留最后一条消息，避免在调整窗口宽度时跳到别处\");",
    )));
}

fn snap_reading(s: &mut Screen) {
    s.transcript
        .push_user("切换主题后，怎么回到刚才读到的地方？");
    s.transcript.push_assistant("# 阅读长回答\n切换主题时，kazi 会保留正在阅读的消息。正文会随窗口宽度重新换行。\n## 验证步骤\n- 查看 [测试报告](https://example.org/reports/terminal/reading/2026/long-answer)\n  - 逐个检查混合中文与 English 的长行，确认续行和列表正文对齐。\n- [x] 切换主题，检查阅读位置\n- [ ] 缩小窗口，核对换行\n\n> [!TIP]\n> 折叠工具后仍可搜索输出。\n\n| 场景 | 位置 | 预期结果 |\n|---|---|---|\n| 切换主题 | src/agent/tui/transcript/render.rs | 仍显示同一条消息及其附近的正文 |\n| 返回 | 代码块 | 保留原始草稿 |\n\n```rust\nif let Some(answer) = conversation.last() {\n    show(answer);\n}\n```");
}

fn snap_reader(s: &mut Screen) {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    s.transcript.push_assistant("### Reading position\n```rust\nfn current_row(rows: &[Row], offset: usize) -> usize {\n    rows.partition_point(|row| row.start <= offset).saturating_sub(1)\n}\n```");
    s.search.query = "offset".into();
    s.open_transcript_entry(0);
    s.reader_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
    s.reader_key(KeyEvent::new(KeyCode::F(3), KeyModifiers::NONE));
}

fn snap_progress(s: &mut Screen) {
    s.transcript
        .push_user("Fix the flaky test and run the suite");
    s.transcript
        .push_assistant("I found a shared test directory. Each test now gets its own fixture.");
    for (id, path) in [
        ("a", "src/agent/context.rs"),
        ("b", "src/agent/context/tests.rs"),
    ] {
        s.transcript.start_tool(id, "read_file", path);
        s.transcript
            .finish_tool(id, "read_file", false, "fn fixture() {}", None, 90);
    }
    s.transcript
        .start_tool("c", "apply_patch", "src/agent/context/tests.rs");
    s.transcript.finish_tool(
        "c",
        "apply_patch",
        false,
        "patched",
        Some("@@ -12 +12 @@\n-let dir = shared();\n+let dir = tempdir();".into()),
        42,
    );
    s.consume(super::super::AgentEvent::ToolStart {
        intent: None,
        arguments: serde_json::Value::Null,
        id: "d".into(),
        name: "run_command".into(),
        summary: "cargo test --lib".into(),
    });
    s.started.set(Some(
        std::time::Instant::now() - std::time::Duration::from_secs(8),
    ));
    s.activity_since = s.started.get();
    s.transcript.command_progress("d", 8, "running 62 tests\ntest context::compact ... ok\ntest context::pinned ... ok\ntest context::fixture ... ok\n");
    s.todos = vec![
        ("Reproduce failure".into(), "completed".into()),
        ("Isolate fixtures".into(), "completed".into()),
        ("Run test suite".into(), "in_progress".into()),
        ("Review the diff".into(), "pending".into()),
    ];
    s.queued.push_back("Update test notes".into());
    s.queued.push_back("Run clippy".into());
    s.busy = true;
}

fn snap_parallel_sidebar(s: &mut Screen) {
    snap_parallel(s);
    s.sidebar = true;
    s.todos = vec![
        ("Find the failing target".into(), "completed".into()),
        ("Check build and tests".into(), "in_progress".into()),
        ("Review the patch".into(), "pending".into()),
    ];
}

fn snap_parallel(s: &mut Screen) {
    s.transcript
        .push_user("Check the failing build and review the patch");
    for (i, (name, summary)) in [
        ("read_file", "src/lib.rs"),
        ("read_file", "src/main.rs"),
        ("run_command", "cargo check"),
        ("edit_file", "src/lib.rs"),
        ("run_command", "cargo test"),
        ("run_command", "cargo fmt"),
        ("read_file", "build.log"),
        ("run_command", "cargo doc"),
    ]
    .iter()
    .enumerate()
    {
        s.consume(super::super::AgentEvent::ToolStart {
            intent: None,
            arguments: serde_json::Value::Null,
            id: i.to_string(),
            name: name.to_string(),
            summary: summary.to_string(),
        });
        if matches!(i, 0 | 1 | 2 | 6) {
            s.consume(super::super::AgentEvent::ToolRunning { id: i.to_string() });
        }
    }
    s.busy = true;
}

fn snap_groups(s: &mut Screen) {
    snap_parallel(s);
    for (i, result) in [
        "pub fn build() {}",
        "fn main() {}",
        "error: missing target",
        "updated",
        "ok",
        "the user declined to run this command",
        "cancelled",
        "not started",
    ]
    .iter()
    .enumerate()
    .rev()
    {
        let id = i.to_string();
        let name = s.active_tools.remove(&id).unwrap();
        s.transcript.finish_tool(
            &id,
            &name,
            matches!(i, 2 | 5..=7),
            *result,
            (i == 3).then(|| "@@ -1 +1 @@\n-old\n+new".into()),
            42,
        );
    }
    s.busy = false;
}

fn snap_expanded(s: &mut Screen) {
    snap_groups(s);
    assert!(s.transcript.toggle_output(1));
}

fn snap_preview(s: &mut Screen) {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut browser = overlay::Sessions::sample();
    browser.handle_browser_key(KeyEvent::new(KeyCode::F(3), KeyModifiers::NONE));
    s.overlay = Some(Overlay::Sessions(browser));
}

/// The help overlay ("/" and F1): the densest text screen in the app.
fn snap_help(s: &mut Screen) {
    snap_working(s);
    s.overlay = Some(Overlay::Help(Help::default()));
}

/// The approval prompt: the one modal that blocks the agent.
fn snap_approval(s: &mut Screen) {
    command_approval(s, "$ cargo test --lib\n  cwd: D:/Code/init/kazi");
}

fn snap_risk(s: &mut Screen) {
    command_approval(
        s,
        "$ git push --force origin main\n  cwd: D:/Code/init/kazi",
    );
}

fn command_approval(s: &mut Screen, summary: &str) {
    snap_working(s);
    let (tx, _rx) = tokio::sync::oneshot::channel();
    s.push_approval(PendingApproval {
        selection: None,
        ask: ApprovalAsk {
            command: Some(crate::tools::shell::CommandApproval {
                command: summary
                    .lines()
                    .next()
                    .unwrap()
                    .trim_start_matches("$ ")
                    .into(),
                cwd: "D:/Code/init/kazi".into(),
                background: false,
                purpose: None,
                scoped: true,
                resolved_cwd: None,
            }),
            id: next_ask_id(),
            task: 3,
            origin: AskOrigin::Main,
            tool: "run_command".into(),
            summary: summary.into(),
            reply: tx,
        },
        more: false,
        reason_mode: false,
        reason: String::new(),
        scroll: 0,
    });
}

fn snap_permissions(s: &mut Screen) {
    snap_working(s);
    let mut panel = SettingsPanel::permissions(s.mode);
    panel.move_cursor(1);
    s.overlay = Some(Overlay::Settings(panel));
}

fn snap_no_hits(s: &mut Screen) {
    snap_prompts(s);
    s.input.clear();
    for ch in "missing".chars() {
        s.search_key(ratatui::crossterm::event::KeyCode::Char(ch).into());
    }
}

fn snap_settings(s: &mut Screen) {
    s.provider_model = "auto/deepseek-v4.1-flash".into();
    s.model_provider = Some("magpie".into());
    s.overlay = Some(Overlay::Settings(SettingsPanel::new(
        true,
        vec!["default".into()],
    )));
}

// Rendering the gallery and exercising resizes can request the same
// scene concurrently within a single Windows clock tick.
fn snapshot_directory() -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    loop {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("kazi-tui-snapshot-{}-{id}", std::process::id()));
        match std::fs::create_dir(&path) {
            Ok(()) => return path,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => panic!("creating {}: {e}", path.display()),
        }
    }
}

pub(super) fn snap_completed(s: &mut Screen) {
    let goal = "Keep pinned messages when compacting context";
    let root = snapshot_directory();
    let checkpoints = crate::tools::checkpoint::Checkpointing::new(root.join("store"));
    let epoch = checkpoints.open_task_epoch(goal, 0, 0);
    for (name, before, after) in [
        (
            "context.rs",
            "messages.truncate(limit);\n",
            "let pinned = take_pinned(messages);\nmessages.truncate(limit);\nmessages.extend(pinned);\n",
        ),
        (
            "tests.rs",
            "",
            "#[test]\nfn compact_keeps_pinned() {\n    let mut msgs = pinned_fixture();\n    compact(&mut msgs);\n    assert!(msgs.iter().any(is_pinned));\n}\n",
        ),
    ] {
        let path = root.join(name);
        if !before.is_empty() {
            std::fs::write(&path, before).unwrap();
        }
        checkpoints.snapshot(&path);
        std::fs::write(&path, after).unwrap();
    }
    let mut changes = checkpoints.task_changes(epoch).unwrap().unwrap();
    std::fs::remove_dir_all(root).unwrap();
    // Render stable project paths, independent of the machine's temp directory.
    changes.epoch = 7;
    changes.files[0].path = "src/agent/context.rs".into();
    changes.files[1].path = "src/agent/context/tests.rs".into();
    s.transcript.push_user(goal);
    s.transcript.push_assistant(
        "Pinned messages now survive compaction. I added a regression test for a tight context budget.",
    );
    s.transcript.push_task_receipt(TaskReceipt {
        audit: TaskAudit {
            usage: Some(TurnUsage {
                input: 8234,
                output: 195,
                cached: 7400,
                usd: Some(0.0008),
            }),
            ..Default::default()
        },
        id: 12,
        goal: goal.into(),
        elapsed: std::time::Duration::from_millis(12_400),
        status: TaskStatus::Completed,
        check: Some(TaskCheck {
            command: "cargo test --lib".into(),
            passed: true,
        }),
        changes: Some(changes),
        undone: false,
    });
}

pub(super) fn snap_tasks(s: &mut Screen) {
    for (id, goal, status, passed) in [
        (8, "Refactor the provider", TaskStatus::Cancelled, None),
        (
            9,
            "Explain how context trimming works",
            TaskStatus::Completed,
            None,
        ),
        (10, "运行回归测试", TaskStatus::Completed, Some(false)),
        (
            11,
            "Isolate the failing test",
            TaskStatus::Completed,
            Some(true),
        ),
    ] {
        s.transcript.push_task_receipt(TaskReceipt {
            audit: Default::default(),
            id,
            goal: goal.into(),
            elapsed: std::time::Duration::from_secs(id),
            status,
            check: passed.map(|passed| TaskCheck {
                command: "cargo test --lib".into(),
                passed,
            }),
            changes: None,
            undone: false,
        });
    }
    snap_completed(s);
    s.open_tasks("");
}

pub(super) fn snap_receipt(s: &mut Screen) {
    s.transcript
        .push_user("Explain why the test sometimes fails");
    s.transcript
        .push_assistant("The fixture shares a mutable directory between tests.");
    s.transcript.push_task_receipt(TaskReceipt {
        audit: TaskAudit {
            usage: Some(TurnUsage {
                input: 2489,
                output: 92,
                cached: 1630,
                usd: Some(0.0003),
            }),
            ..Default::default()
        },
        id: 3,
        goal: "Explain why the test sometimes fails".into(),
        elapsed: std::time::Duration::from_millis(2400),
        status: TaskStatus::Completed,
        check: Some(TaskCheck {
            command: "cargo test --lib".into(),
            passed: false,
        }),
        changes: None,
        undone: false,
    });
    s.open_task_receipt(Some(3));
}

/// A brand-new session: nothing has been asked yet.
fn snap_idle(s: &mut Screen) {
    s.max_context = 1_000_000;
    s.compaction_policy = crate::config::compaction::Policy::default().resolve(s.max_context);
    s.est_tokens = 64_000;
    s.cwd = "/Users/dev/Code/kazi".into();
    s.model_provider = Some("magpie".into());
    s.provider_model = "auto/deepseek-v4.1-flash".into();
    s.reasoning_effort = Some("high".into());
    s.session_name = "chat-abcdef12".into();
    s.recent_sessions.rows = [
        (
            "fix-flaky-test",
            "Isolate a shared test directory",
            "12m ago",
            true,
        ),
        (
            "context-budget",
            "Keep pinned messages on compaction",
            "2h ago",
            false,
        ),
        (
            "gateway-retry",
            "Review the timeout policy",
            "Yesterday",
            false,
        ),
    ]
    .into_iter()
    .map(
        |(name, topic, age, favorite)| super::super::welcome::Recent {
            name: name.into(),
            topic: topic.into(),
            age: age.into(),
            favorite,
        },
    )
    .collect();
}

fn snap_commands(screen: &mut Screen) {
    snap_idle(screen);
    screen.input.insert_str("/c");
    screen.move_command_sel(2);
}

fn snap_arguments(screen: &mut Screen) {
    snap_idle(screen);
    screen.input.insert_str("/permission re");
    screen.complete_argument(&crate::config::Config::default(), None, None);
}

fn snap_review_changes(screen: &mut Screen) {
    screen.overlay = Some(Overlay::Changeset(overlay::Changeset::new(vec![
        overlay::ChangesetFile {
            path: "src/greeting.py".into(), added: 2, removed: 2, accepted: true,
            diff: "@@ -1,2 +1,2 @@\n def greet(name):\n-    return 'Hello ' + name\n+    return f'Hello, {name}!'\n@@ -22,2 +22,2 @@\n def closing(name):\n-    return 'Bye ' + name\n+    return f'Bye, {name}!'".into(),
..Default::default()
        },
        overlay::ChangesetFile {
            path: "tests/test_greeting.py".into(), added: 1, removed: 1, accepted: false,
            diff: "@@ -5 +5 @@\n-    assert greet('Ada') == 'Hello Ada'\n+    assert greet('Ada') == 'Hello, Ada!'".into(),
..Default::default()
        }
    ], Some(3))));
}

fn snap_conflict(screen: &mut Screen) {
    let mut panel = overlay::Changeset::new(vec![overlay::ChangesetFile {
        path: "src/config.rs".into(), added: 1, removed: 1, accepted: true,
        diff: "--- src/config.rs\n+++ src/config.rs\n@@ -1 +1 @@\n-const LIMIT: usize = 8;\n+const LIMIT: usize = 12;".into(),
..Default::default()
    }], Some(7));
    panel.conflict = true;
    screen.overlay = Some(Overlay::Changeset(panel));
}

fn snap_followups(screen: &mut Screen) {
    snap_idle(screen);
    screen.current_task = 1;
    screen.begin_task("Review both handlers.");
    screen.show_task_result(TaskStatus::Cancelled, None);
    screen.busy = false;
    screen.queue_paused = true;
    screen.enqueue("Check accounts.".into());
    screen.enqueue("Check payments.".into());
    screen.input.insert_str("Summarize the results");
}

fn snap_exit_draft(screen: &mut Screen) {
    snap_idle(screen);
    screen.state.enabled = true;
    screen.input.set_text("Check deployment on Thursday".into());
    screen.enqueue("Review the checklist".into());
    screen.queue_paused = true;
    screen.request_exit();
}

fn snap_queue(screen: &mut Screen) {
    snap_idle(screen);
    screen.queue_paused = true;
    screen.provider_model = "remote-magpie/auto/deepseek-v4.1-flash".into();
    screen.state.persist_queue = true;
    screen.enqueue("Check the parser on Windows.".into());
    screen.enqueue("Summarize changes for the release notes.".into());
    screen.queued[0].progress = super::super::state::Progress::Interrupted;
    screen.overlay = Some(Overlay::Queue(overlay::Queue::default()));
}

fn snap_copied(screen: &mut Screen) {
    snap_idle(screen);
    screen
        .transcript
        .push_user("Which command checks the library?");
    screen
        .transcript
        .push_assistant("Run `cargo test --lib` from the project directory.");
    screen.input.insert_str("Check the CLI too");
    screen.flash("Copied");
}

pub(super) fn snap_failure(screen: &mut Screen) {
    snap_idle(screen);
    screen.cwd = "D:/Code/kazi".into();
    screen.provider_model = "clinepass/cline-pass/deepseek-v4.1-flash".into();
    screen.current_task = 1;
    screen.begin_task("你好");
    let body = r#"{"error":{"code":null,"message":"ClinePass is switched off in Magpie, so \"clinepass/cline-pass/deepseek-v4.1-flash\" is not served. Switch it on again in Magpie's Providers to use it.","param":null,"type":"not_found_error"}}"#;
    let error = crate::llm::LlmError::http(404, body).into();
    let failure = super::super::failure::Failure::describe(&error);
    screen.show_task_result(TaskStatus::Failed(Box::new(failure)), None);
    screen.busy = false;
    screen.started.set(None);
}

fn snap_diagnostic(screen: &mut Screen) {
    snap_failure(screen);
    screen.open_failure_details(1);
}

pub(super) fn snap_models(screen: &mut Screen) {
    use super::super::model_switch::ModelState;
    snap_failure(screen);
    let cfg = toml::from_str(
        "[agent]\nfallback = 'magpie/auto/deepseek-v4.1-flash'\n[providers.magpie]\ntype = 'openai'",
    ).unwrap();
    screen.recent_models = vec![
        "magpie/auto/deepseek-v4.1-flash".into(),
        "local/qwen3".into(),
    ];
    for model in &screen.recent_models {
        screen.model_states.insert(model.clone(), ModelState::Ready);
    }
    let mut picker = screen.model_picker(1, &cfg, vec!["magpie/auto/other".into()]);
    let mut rows = screen.recent_models.clone();
    rows.push("magpie/auto/other".into());
    let sources = rows
        .iter()
        .map(|id| {
            (
                id.clone(),
                if id.starts_with("local/") {
                    "Cached".into()
                } else {
                    "Live".into()
                },
            )
        })
        .collect();
    let statuses = [
        ("magpie".into(), "Live · 3 models · now".into()),
        ("local".into(), "Cached · 1 model · 18m ago".into()),
    ]
    .into();
    picker.update_catalog(rows, sources, statuses, false, false);
    screen.overlay = Some(Overlay::Picker(picker));
}

fn snap_switch(screen: &mut Screen) {
    snap_idle(screen);
    let mut browser = overlay::Sessions::sample();
    while !browser.filter.is_empty() {
        browser.pop();
    }
    browser.include_local(
        "review-tests",
        vec!["review-notes".into()],
        vec!["gateway-retry".into()],
        Some("gateway-retry"),
    );
    screen.overlay = Some(Overlay::Sessions(browser));
}

fn snap_branch_point(screen: &mut Screen) {
    use crate::llm::Message;
    snap_idle(screen);
    let mut panel = overlay::BranchPoint::new(
        "gateway-retry".into(),
        vec![
            Message::user("Check gateway retry limits"),
            Message::assistant("Two attempts with a short backoff."),
            Message::user("Verify the timeout in payments"),
            Message::assistant("The timeout is 320 ms."),
            Message::user("Compare fallback regions"),
        ],
    );
    panel.select(1);
    screen.overlay = Some(Overlay::Branch(panel));
}

fn snap_sessions(screen: &mut Screen) {
    snap_idle(screen);
    screen.overlay = Some(Overlay::Sessions(overlay::Sessions::sample()));
}

fn snap_performance(screen: &mut Screen) {
    snap_idle(screen);
    screen
        .model_stats
        .entry("magpie/primary".into())
        .or_default()
        .fail();
    screen
        .model_stats
        .entry("magpie/auto/deepseek-v4.1-flash".into())
        .or_default()
        .record(
            true,
            &crate::llm::Usage {
                input_tokens: Some(980),
                output_tokens: Some(105),
                ..Default::default()
            },
            Some(0.0012),
            1500,
            Some(320),
        );
    screen.report("Model usage", screen.model_report());
}

pub(super) fn snap_interrupted(screen: &mut Screen) {
    snap_idle(screen);
    screen.current_task = 4;
    screen.begin_task("Check the test results");
    screen.consume(crate::agent::AgentEvent::TextDelta {
        text: "The test runner reported two failures in".into(),
    });
    screen.flush_streaming();
    let error = crate::llm::LlmError::Stream("connection closed".into()).into();
    let failure = super::super::failure::Failure::describe(&error);
    screen.show_task_result(TaskStatus::Failed(Box::new(failure)), None);
    screen.busy = false;
    screen.started.set(None);
}

fn snap_retrying(screen: &mut Screen) {
    snap_idle(screen);
    screen.begin_task("Explain the failing test");
    let wait = crate::llm::retry::RetryWait {
        attempt: 2,
        limit: 3,
        until: tokio::time::Instant::now() + std::time::Duration::from_secs(8),
        rate_limited: true,
    };
    let (_, receiver) = tokio::sync::watch::channel(Some(wait));
    screen.retry_wait = Some(receiver);
}

fn snap_recovered(screen: &mut Screen) {
    snap_failure(screen);
    screen.provider_model = "remote-magpie/auto/deepseek-v4.1-flash".into();
    screen.current_task = 2;
    screen.begin_task("你好啊");
    screen
        .transcript
        .push_assistant("你好，我在。有什么可以帮你的？");
    screen.show_task_result(TaskStatus::Completed, None);
    screen.busy = false;
    screen.started.set(None);
}

fn snap_working(s: &mut Screen) {
    s.transcript
        .push_user("fix the flaky test in src/agent/context.rs and show me the diff");
    s.transcript.push_assistant(
        "I will look at the test first, then run it to see the failure.\n\n- read the failing test\n- reproduce it\n- patch the assertion",
    );
    s.transcript
        .start_tool("t1", "read_file", "src/agent/context.rs");
    s.transcript.finish_tool(
        "t1",
        "read_file",
        false,
        "fn compact(msgs: &mut Vec<Message>) {\n    // keep the pinned tail\n}",
        None,
        120,
    );
    s.transcript
        .start_tool("t2", "run_command", "cargo test --lib");
    s.transcript.finish_tool(
        "t2",
        "run_command",
        true,
        "error[E0308]: mismatched types\n  --> src/agent/context.rs:42:9\n   |\n42 |     let n = compact(&mut msgs);\n   |             ^^^^^^^ expected `usize`, found `()`",
        None,
        830,
    );
    s.transcript
        .start_tool("t3", "apply_patch", "src/agent/context.rs");
    s.transcript.finish_tool(
        "t3",
        "apply_patch",
        false,
        "patched",
        Some("@@ -40,7 +40,7 @@\n-    let n = compact(&mut msgs);\n+    compact(&mut msgs);\n+    let n = msgs.len();".to_string()),
        40,
    );
    s.transcript
        .append_delta("The failure was a stale `let n =` binding — ");
    s.todos = vec![
        ("read the failing test".into(), "completed".into()),
        ("reproduce it".into(), "completed".into()),
        ("patch the assertion".into(), "in_progress".into()),
        ("run the suite again".into(), "pending".into()),
    ];
    s.busy = true;
    s.started.set(Some(std::time::Instant::now()));
    s.rounds = 3;
    s.tokens_in = 18_400;
    s.tokens_out = 1_200;
    s.est_tokens = 44_000;
    s.reasoning_effort = Some("high".into());
    s.task_cost = Some(0.013);
    s.jobs_running = 1;
}

/// A run of shell calls — the shape that made folded rows useless: every
/// result arrives wrapped in `exit code` / `--- stdout ---` / `--- end ---`,
/// so the two preview rows used to be the envelope and the output itself was
/// always behind "… N more lines".
fn snap_shell(s: &mut Screen) {
    s.model_provider = Some("clinepass".into());
    s.session_name = "chat-6ad9c9ce".into();
    s.provider_model = "clinepass/cline-pass/deepseek-v4.1-flash".into();
    s.mode = PermissionMode::Yolo;
    s.transcript
        .push_rule("kazi · sess · clinepass/deepseek-v4.1-flash");
    s.transcript.push_user("今天是什么日志");
    let calls: [(&str, bool, &str, u64); 5] = [
        (
            "date /t & time /t",
            false,
            "exit code: 0\n--- stdout ---\n2026/10/22 星期四\n16:12:03.44\n--- stderr ---\n\n--- end (46 ms) ---",
            60,
        ),
        (
            "powershell -NoProfile -Command \"Get-Date -Format 'yyyy-MM-dd dddd HH:mm'\"",
            false,
            "exit code: 0\n--- stdout ---\n2026-10-22 星期四 16:12\n--- stderr ---\n\n--- end (210 ms) ---",
            210,
        ),
        (
            "wmic os get localdatetime",
            true,
            "exit code: 1\n--- stdout ---\n\n--- stderr ---\n'wmic' is not recognized as an internal or external command\n--- end (12 ms) ---",
            12,
        ),
        (
            "chcp 65001 >nul & powershell -NoProfile -Command \"$d=Get-Date; $d.ToString('yyyy-MM-dd')\"",
            false,
            "exit code: 0\n--- stdout ---\nActive code page: 65001\n2026-10-22\n--- stderr ---\n\n--- end (246 ms) ---",
            246,
        ),
        (
            "git status --short",
            false,
            "exit code: 0\n--- stdout ---\n M src/agent/tui.rs\n M src/agent/tui/transcript.rs\n?? docs/tui/DESIGN.md\n--- stderr ---\n\n--- end (88 ms) ---",
            88,
        ),
    ];
    for (i, (cmd, err, out, ms)) in calls.iter().enumerate() {
        s.transcript
            .start_tool(format!("t{i}"), "run_command", *cmd);
        s.transcript
            .finish_tool(&format!("t{i}"), "run_command", *err, *out, None, *ms);
    }
    s.transcript
        .append_delta("今天是 **2026年10月22日，星期四**（当前时间约 16:12）。");
    s.busy = true;
    s.started.set(Some(std::time::Instant::now()));
    s.est_tokens = 12_400;
}

fn snap_long(s: &mut Screen) {
    s.transcript
        .push_rule("kazi · sess · deepseek/deepseek-chat");
    for i in 0..10 {
        s.transcript
            .push_user(format!("question {i}: why does the test fail?"));
        s.transcript.push_assistant(format!(
            "Answer {i}.\n\nThe compact() helper drops the pinned tail when the budget is tight, so the model loses the instructions it got at the start.\n\n```rust\nlet n = compact(&mut msgs);\n```"
        ));
        s.transcript.start_tool(
            format!("t{i}"),
            "run_command",
            format!("cargo test --lib test_{i}"),
        );
        s.transcript.finish_tool(
            &format!("t{i}"),
            "run_command",
            false,
            "test result: ok. 12 passed; 0 failed",
            None,
            300,
        );
    }
    s.est_tokens = 58_000;
    s.scroll_up(20);
}

fn snap_draft(s: &mut Screen) {
    snap_idle(s);
    s.input.insert_str("Review the test isolation changes.\nKeep the fixtures independent and explain any failures.");
}

fn snap_mentions(s: &mut Screen) {
    snap_idle(s);
    s.input
        .insert_str("Review @src/agent/co before running the tests");
    for _ in " before running the tests".chars() {
        s.input.left();
    }
    s.mentions.sample(
        &s.input,
        &["commands.rs", "console.rs", "context.rs", "context/"],
    );
    s.move_command_sel(2);
}

fn snap_plan(s: &mut Screen) {
    snap_progress(s);
    s.overlay = Some(Overlay::Work(overlay::Work::plan(&s.todos, false)));
}

fn snap_jobs(s: &mut Screen) {
    snap_progress(s);
    s.overlay = Some(Overlay::Work(overlay::Work::sample_jobs()));
}

fn snap_rewind(s: &mut Screen) {
    let mut agent = super::stub_agent();
    for prompt in [
        "Identify the flaky tests",
        "Give each test a private fixture",
        "Run the full suite",
    ] {
        agent.history.msgs.push(crate::llm::Message::user(prompt));
        agent
            .history
            .msgs
            .push(crate::llm::Message::assistant("Done"));
    }
    s.open_history_review(&agent);
    let Some(Overlay::Rewind(review)) = &mut s.overlay else {
        panic!()
    };
    review.panel.select(1);
    review.panel.set_changes(vec![None, Some((2, false)), None]);
}

fn snap_scope(s: &mut Screen) {
    snap_rewind(s);
    let Some(Overlay::Rewind(review)) = &mut s.overlay else {
        panic!()
    };
    review.panel.set_review(
        vec![
            ("src/fixtures.rs".into(), false),
            ("tests/isolation.rs".into(), true),
        ],
        None,
        None,
    );
    review.panel.select(2);
}

fn snap_undo(s: &mut Screen) {
    // Use a real two-file checkpoint in a private temporary directory. Only
    // replace the display paths to make the frame independent of the machine.
    let dir = snapshot_directory();
    let checkpoints = crate::tools::checkpoint::Checkpointing::new(dir.join("history"));
    checkpoints.identify(&s.session_name);
    checkpoints.open_task_epoch("Give each test a private fixture", 1, 0);
    let old = dir.join("fixtures.rs");
    let new = dir.join("isolation.rs");
    std::fs::write(&old, "before").unwrap();
    checkpoints.snapshot(&old);
    checkpoints.snapshot(&new);
    std::fs::write(&old, "after").unwrap();
    std::fs::write(&new, "new").unwrap();
    let mut preview = checkpoints.preview_undo(1).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    let epoch = &mut preview.epochs[0];
    assert_eq!(epoch.paths.len(), 2);
    for path in &mut epoch.paths {
        *path = if path.ends_with("fixtures.rs") {
            "src/fixtures.rs"
        } else {
            "tests/isolation.rs"
        }
        .into();
    }
    s.overlay = Some(Overlay::Undo(overlay::UndoReview::new(preview)));
}
