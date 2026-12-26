use std::sync::Arc;

use ratatui::backend::TestBackend;
use ratatui::Terminal;
use unicode_width::UnicodeWidthStr;

use super::theme::Theme;
use super::{Agent, Screen};

mod approval;
mod commands;
mod reader;
mod screen;
mod snapshots;
mod tasks;

pub(super) fn test_screen() -> Screen {
    Screen::new(
        "stub-provider",
        "sess",
        5,
        60_000,
        Theme::default(),
        false,
        "D:/tmp",
    )
}

pub(super) fn frame_rows(term: &Terminal<TestBackend>) -> Vec<String> {
    let buffer = term.backend().buffer();
    let mut out = Vec::new();
    for y in 0..buffer.area.height {
        let mut row = String::new();
        let mut column = 0;
        while column < buffer.area.width {
            let symbol = buffer[(column, y)].symbol();
            row.push_str(symbol);
            column += symbol.width().max(1) as u16;
        }
        out.push(row);
    }
    out
}

pub(super) fn screen_text(screen: &Screen) -> String {
    screen.transcript.plain_text()
}

pub(super) fn stub_agent() -> Agent {
    let provider: Arc<dyn crate::llm::Provider> =
        Arc::new(crate::llm::mock::MockProvider::new(vec![]));
    let ctx = crate::tools::ToolCtx {
        cwd: std::env::temp_dir(),
        sandbox_root: None,
        timeout: std::time::Duration::from_secs(5),
        output_limit: 4096,
        allow_commands: vec![],
        approver: Arc::new(crate::tools::AutoApprover),
        checkpointing: None,
        todos: None,
        permission: crate::tools::Permission::default(),
        subagent: None,
        staged: None,
        reviewer: None,
        jobs: None,
    };
    Agent::with_parallel(
        provider,
        crate::tools::ToolRegistry::builtin(),
        ctx,
        Some("system".into()),
        3,
        1_000,
        2,
    )
}
