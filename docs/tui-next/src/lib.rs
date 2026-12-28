pub mod activity;
mod brand;
mod conversation;
pub mod dock;
pub mod input;
pub mod kit;
#[path = "../../../src/agent/tui/ui/layout.rs"]
pub mod layout;
pub mod native;
pub mod picker;
pub mod reader;
pub mod review;
pub mod shell;
#[path = "../../../src/agent/tui/ui/signature.rs"]
mod signature;
pub mod theme;
#[path = "../../../src/agent/tui/ui/tokens.rs"]
mod tokens;
pub mod work;

pub use conversation::Layout as ConversationLayout;
use kit::Sheet;
pub const SIZES: [(u16, u16); 7] = [
    (60, 20),
    (80, 24),
    (100, 30),
    (120, 34),
    (140, 40),
    (160, 44),
    (210, 57),
];
pub const CATALOG: &str = include_str!("../scenes.tsv");
/// Additional portrait grids keep the same text size when opening a file or
/// the test log in a narrow window. The product comparison uses SIZES.
pub const PORTRAIT: [(u16, u16); 13] = [
    (60, 28),
    (60, 36),
    (60, 44),
    (60, 52),
    (60, 60),
    (80, 32),
    (80, 40),
    (80, 48),
    (80, 56),
    (100, 38),
    (100, 46),
    (120, 42),
    (140, 50),
];

pub fn draw(id: &str, w: u16, h: u16, ascii: bool) -> Sheet {
    draw_with_layout(id, w, h, ascii, ConversationLayout::Plain)
}

pub fn draw_with_layout(
    id: &str,
    w: u16,
    h: u16,
    ascii: bool,
    layout: ConversationLayout,
) -> Sheet {
    let mut s = Sheet::new(w, h, ascii);
    match id {
        "idle" | "draft" => shell::welcome(&mut s, id),
        "added_progress"
        | "added_progress_tools"
        | "added_progress_output"
        | "added_sidebar"
        | "added_sidebar_tools"
        | "added_sidebar_output"
        | "progress"
        | "sidebar"
        | "working"
        | "completed"
        | "denied"
        | "progress_tools"
        | "sidebar_tools"
        | "progress_output"
        | "sidebar_output"
        | "working_tools" => work::workspace(&mut s, id),
        "approval" | "risk" | "allow" | "deny" | "reason" | "reason_choice" | "allow_all"
        | "risk_reason" | "risk_deny" | "risk_allow" | "risk_all" | "risk_reason_choice" => {
            review::approval(&mut s, id)
        }
        "compacted" => picker::result(&mut s, id),
        "saved_first" | "saved_second" | "no_write" | "risk_declined" => picker::result(&mut s, id),
        "review_changes" | "review_two" | "review_other" | "review_one" | "one_first"
        | "other_two" | "none_two" | "review_none" | "diff" | "diff_two" | "diff_plain"
        | "diff_plain_two" | "conflict" => review::patch(&mut s, id),
        "mention_tui" | "mention_cli" | "palette_permission" | "palette_settings"
        | "prompt_pinned" | "prompt_budget" | "pinned_draft" | "budget_draft" | "search_user"
        | "search_answer" | "search_last" | "commands" | "cmd_two" | "cmd_three" | "cmd_four"
        | "arguments" | "args_two" | "mentions" | "palette" | "prompts" | "search" | "nohits"
        | "command_draft" | "file_draft" | "model_draft" | "settings_draft" | "prompt_draft"
        | "readonly_draft" | "file_two" | "file_three" | "compact_draft" | "context_draft"
        | "copy_draft" | "cost_draft" => input::dock(&mut s, id),
        "groups" | "expanded" | "parallel" | "shell" => activity::tools(&mut s, id),
        "added_followups" | "added_queue" | "added_queued" | "queue" | "queued" | "queue_live"
        | "queue_added" | "followups" => activity::queue(&mut s, id),
        "retrying" | "failure" | "interrupted" | "recovered" => activity::problem(&mut s, id),
        "working_plan" | "session_current" | "session_gateway" | "session_build" | "task_check"
        | "task_trace" | "task_gateway" | "model_current" | "model_default" | "settings_model"
        | "settings_theme" | "settings_tools" | "settings_rail" | "session_switch" | "sessions"
        | "branch_point" | "rewind" | "scope" | "files_only" | "both" | "plan" | "jobs"
        | "tasks" | "permissions" | "perm_review" | "perm_read" | "perm_plan" | "perm_yolo"
        | "models" | "settings" | "receipt" => picker::lists(&mut s, id),
        "exit_draft" | "undo" => picker::confirm(&mut s, id),
        "saved" | "discarded" | "undone" | "rewound" | "mode_applied" | "default_selected"
        | "model_selected" | "published" => picker::result(&mut s, id),
        "fix_draft" | "branch_draft" | "restored_draft" => input::dock(&mut s, id),
        "reading" | "reader" | "code_plain" => reader::reading(&mut s, id),
        "run_suite" | "run_log" | "suite_passed" | "suite_stopped" | "find_parallel"
        | "find_serial" | "find_group" => conversation::replay(&mut s, id),
        "long" | "long_draft" | "long_2" | "long_3" | "long_4" | "long_5" | "long_6" | "long_7"
        | "long_8" => {
            conversation::transcript(&mut s, id, layout);
        }
        "browse" | "copied" | "preview" | "resumed" => reader::browse(&mut s, id),
        "help" | "help_commands" | "diagnostic" | "performance" => reader::info(&mut s, id),
        _ => unreachable!("unknown scenario {id}"),
    }
    s.key("Ctrl+T", "@theme");
    s
}
