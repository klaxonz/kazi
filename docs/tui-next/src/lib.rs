pub mod activity;
mod brand;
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

pub fn draw(id: &str, w: u16, h: u16, ascii: bool) -> Sheet {
    let mut s = Sheet::new(w, h, ascii);
    match id {
        "idle" | "draft" => shell::welcome(&mut s, id),
        "progress" | "focus" | "working" | "completed" | "denied" => work::workspace(&mut s, id),
        "approval" | "risk" | "allow" | "deny" | "reason" | "reason_choice" | "allow_all"
        | "risk_reason" | "risk_deny" | "risk_allow" | "risk_all" | "risk_reason_choice" => {
            review::approval(&mut s, id)
        }
        "compacted" => picker::result(&mut s, id),
        "saved_first" | "saved_second" | "no_write" | "risk_declined" => picker::result(&mut s, id),
        "review_changes" | "review_two" | "review_other" | "review_one" | "one_first"
        | "other_two" | "none_two" | "review_none" | "diff" | "diff_two" | "diff_plain"
        | "diff_plain_two" | "conflict" => review::patch(&mut s, id),
        "commands" | "cmd_two" | "cmd_three" | "cmd_four" | "arguments" | "args_two"
        | "mentions" | "palette" | "prompts" | "search" | "nohits" | "command_draft"
        | "file_draft" | "model_draft" | "settings_draft" | "prompt_draft" | "readonly_draft"
        | "file_two" | "file_three" | "compact_draft" | "context_draft" | "copy_draft"
        | "cost_draft" => input::dock(&mut s, id),
        "groups" | "expanded" | "parallel" | "shell" => activity::tools(&mut s, id),
        "queue" | "queued" | "queue_live" | "queue_added" | "followups" => {
            activity::queue(&mut s, id)
        }
        "retrying" | "failure" | "interrupted" | "recovered" => activity::problem(&mut s, id),
        "session_switch" | "sessions" | "branch_point" | "rewind" | "scope" | "files_only"
        | "both" | "plan" | "jobs" | "tasks" | "permissions" | "perm_review" | "perm_read"
        | "perm_plan" | "perm_yolo" | "models" | "settings" | "receipt" => {
            picker::lists(&mut s, id)
        }
        "exit_draft" | "undo" => picker::confirm(&mut s, id),
        "saved" | "discarded" | "undone" | "rewound" | "mode_applied" | "model_selected"
        | "published" => picker::result(&mut s, id),
        "fix_draft" | "branch_draft" | "restored_draft" => input::dock(&mut s, id),
        "reading" | "reader" | "code_plain" => reader::reading(&mut s, id),
        "browse" | "long" | "copied" | "preview" | "resumed" => reader::browse(&mut s, id),
        "help" | "help_commands" | "diagnostic" | "performance" => reader::info(&mut s, id),
        _ => unreachable!("unknown scenario {id}"),
    }
    s.key("Ctrl+T", "@theme");
    s
}
