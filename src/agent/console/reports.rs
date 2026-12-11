use crate::agent::Agent;

/// `/status` — provider, budget, usage, history size.
pub fn status_text_with_cost(agent: &Agent) -> String {
    let mut out = status_text(agent);
    if let Some(cost) = agent.cost_usd() {
        out.push_str(&format!(
            "\ncost(task):     {} (cache read {} tokens)",
            money(cost),
            agent.usage().cache_read_tokens.unwrap_or(0)
        ));
    }
    out
}

pub fn status_text(agent: &Agent) -> String {
    let u = agent.usage();
    let mut out = format!(
        "provider/model: {}\nround budget:   {}\nest. context:   {} tokens\nusage(task):    in {} / out {} tokens\nmessages:       {}",
        agent.provider().describe(),
        agent.max_rounds(),
        agent.calibrated_est_tokens(),
        u.input_tokens.unwrap_or(0),
        u.output_tokens.unwrap_or(0),
        agent.history.msgs_len()
    );
    if let Some(measured) = agent.measured_prompt_tokens() {
        out.push_str(&format!(
            "\nlast round:     billed {measured} prompt tokens (estimate ×{:.2})",
            agent.token_calib()
        ));
    }
    out
}

/// `/last [n]` argument: how many tool results back (default 1).
pub fn parse_back(arg: &str) -> Option<usize> {
    match arg.trim() {
        "" => Some(1),
        n => n.parse::<usize>().ok().filter(|n| *n >= 1),
    }
}

/// `/last [n]` — the newest tool output in full, `n` results back. The TUI
/// only ever shows a one-line preview; this is how you audit what the model
/// actually read.
pub fn last_tool_text(agent: &Agent, back: usize) -> String {
    const CAP_LINES: usize = 200;
    const CAP_CHARS: usize = 12_000;
    let msgs = &agent.history.msgs;

    // tool call id → tool name, taken from the assistant turns that asked
    let mut names: std::collections::HashMap<&str, &str> = Default::default();
    for m in msgs {
        for tc in &m.tool_calls {
            names.insert(tc.id.as_str(), tc.name.as_str());
        }
    }
    let tools: Vec<&crate::llm::Message> = msgs
        .iter()
        .filter(|m| m.role == crate::llm::Role::Tool)
        .collect();
    let total = tools.len();
    if total == 0 {
        return "no tool output in this session yet".to_string();
    }
    let back = back.max(1);
    if back > total {
        return format!("only {total} tool result(s) in this session");
    }
    let m = tools[total - back];
    let name = m
        .tool_call_id
        .as_deref()
        .and_then(|id| names.get(id).copied())
        .unwrap_or("tool");
    let mut text: String = m
        .text()
        .lines()
        .take(CAP_LINES)
        .collect::<Vec<_>>()
        .join("\n");
    if m.text().lines().count() > CAP_LINES {
        text.push_str("\n…[truncated]");
    }
    if text.chars().count() > CAP_CHARS {
        text = text.chars().take(CAP_CHARS).collect::<String>() + "\n…[truncated]";
    }
    format!(
        "tool output {back} of {total} — {name}{}\n{text}",
        if m.is_error { " (ERROR)" } else { "" }
    )
}

/// `/compact [force]` — squeeze the oldest messages into a system-prompt
/// summary. Without `force` it acts only when the context is over budget.
pub async fn compact_text(agent: &mut Agent, force: bool) -> String {
    match agent.compact(force).await {
        Ok(note) => note,
        Err(e) => format!("compact failed: {e}"),
    }
}

/// `/context`: where the estimated tokens go right now, plus what the
/// automatic machinery will do next — the numbers a user actually asks about.
/// `/context`: where the estimated tokens go right now, plus what the
/// automatic machinery will do next. The history is split into the three
/// bands the trimmer actually keeps (pinned head, droppable middle, newest
/// rounds), so "the model forgot" is never a mystery.
pub fn context_report(agent: &Agent) -> String {
    let h = &agent.history;
    let sys = h
        .system
        .as_deref()
        .map(|s| s.chars().count() as u64 / 4)
        .unwrap_or(0);
    // messages only: `estimate_tokens()` would fold the system prompt in again
    let hist = h.estimate_msgs_tokens();
    let specs = agent.registry().specs();
    let tools: u64 = specs
        .iter()
        .map(|t| (t.name.len() + t.description.len() + t.parameters.to_string().len()) as u64 / 4)
        .sum();
    let budget = agent.max_context_tokens().max(1);
    let total = sys + hist + tools;
    let summary_blocks = h
        .system
        .as_deref()
        .map(|s| {
            s.matches("[Context summary of dropped conversation turns]")
                .count()
        })
        .unwrap_or(0);
    let summary_note = match summary_blocks {
        0 => String::new(),
        1 => " (1 compaction summary inside)".to_string(),
        n => format!(" ({n} compaction summaries inside)"),
    };
    // --- the three bands ------------------------------------------------
    let pinned_turns = h
        .pinned
        .iter()
        .map(|i| {
            // a pin keeps its whole turn: count from the user message that
            // opened it
            let start = h.msgs[..=*i]
                .iter()
                .rposition(|m| m.role == crate::llm::Role::User)
                .unwrap_or(*i);
            start
        })
        .collect::<std::collections::BTreeSet<_>>();
    let pinned_msgs = pinned_turns.len();
    let pinned_tokens: u64 = h
        .msgs
        .iter()
        .enumerate()
        .filter(|(i, _)| pinned_turns.iter().any(|s| *s <= *i))
        .map(|(_, m)| m.text().chars().count() as u64 / 4 + 32)
        .sum();
    // droppable = completed turns before the newest one (what a trim eats)
    let users: Vec<usize> = h
        .msgs
        .iter()
        .enumerate()
        .filter(|(_, m)| m.role == crate::llm::Role::User)
        .map(|(i, _)| i)
        .collect();
    let newest_turn = users.last().copied().unwrap_or(0);
    let droppable_msgs = newest_turn.saturating_sub(pinned_msgs.min(newest_turn));
    let droppable_tokens = if newest_turn == 0 {
        0
    } else {
        h.msgs[..newest_turn]
            .iter()
            .map(|m| m.text().chars().count() as u64 / 4 + 32)
            .sum()
    };
    let mut out = format!(
        "context estimate:\n  system   ~{sys} tokens{summary_note}\n  history  ~{hist} tokens ({} messages)\n  tools    ~{tools} tokens ({} in catalog)\n  total    ~{total} / {budget} token budget ({}%)\n",
        h.msgs_len(),
        specs.len(),
        total * 100 / budget
    );
    out.push_str(&format!(
        "\n  bands\n    newest turn   ~{} tokens (never dropped)\n    droppable     ~{droppable_tokens} tokens in {droppable_msgs} message(s) — a trim eats these first\n    pinned        {pinned_msgs} turn(s) ~{pinned_tokens} tokens (never dropped; /pin to manage)\n",
        hist.saturating_sub(droppable_tokens)
    ));
    if pinned_msgs == 0 {
        out.push_str("    (nothing pinned — this long task can lose its oldest instructions)\n");
    }
    out.push_str(&format!(
        "\n  auto-compact fires at {}% of the budget; over-budget rounds are plain-trimmed oldest-first, /compact replaces the trimmed part with a summary",
        Agent::compact_threshold_percent()
    ));
    // --- estimate vs. reality -------------------------------------------
    let calib = agent.token_calib();
    if let Some(measured) = agent.measured_prompt_tokens() {
        let calibrated = (total as f64 * calib).round() as u64;
        out.push_str(&format!(
            "\n  measured: last round billed {measured} prompt tokens; estimate ×{calib:.2} → ~{calibrated} / {budget} ({}%)",
            calibrated * 100 / budget
        ));
    } else if (calib - 1.0).abs() > f64::EPSILON {
        out.push_str(&format!(
            "\n  measured: estimate runs ×{calib:.2} of the real count (no fresh round to compare)"
        ));
    }
    out
}
pub fn money(usd: f64) -> String {
    if usd.abs() < 0.01 {
        format!("${usd:.4}")
    } else {
        format!("${usd:.2}")
    }
}

/// What `/cost` needs from the TUI. Kept as a plain snapshot so `console` does
/// not depend on the screen's private state, and so the report is testable
/// without a terminal.
#[derive(Debug, Clone, Copy, Default)]
pub struct CostContext {
    /// USD accumulated by finished tasks in this run.
    pub session_usd: f64,
    /// True once at least one finished task was actually priced.
    pub session_priced: bool,
    pub tasks_done: u32,
    pub session_in: u64,
    pub session_out: u64,
    /// USD so far in the running task (`None` = unpriced or not started).
    pub task_usd: Option<f64>,
}

/// `/cost`: this task, this run, cache share, and where the numbers came
/// from. An unpriced model prints tokens — kazi never invents a price.
pub fn cost_report(agent: &Agent, ctx: CostContext) -> String {
    let u = agent.usage();
    let (input, output, cache_read, cache_write) = u.totals();
    let mut out = String::from("cost\n");
    match agent.cost_usd() {
        Some(task) => out.push_str(&format!(
            "  this task   {} (in {input} · out {output} · cache read {cache_read} / write {cache_write})\n",
            money(task)
        )),
        None => out.push_str(&format!(
            "  this task   unpriced — in {input} · out {output} · cache read {cache_read} / write {cache_write}\n"
        )),
    }
    if ctx.session_priced {
        out.push_str(&format!(
            "  this run    {} over {} finished task(s)\n",
            money(ctx.session_usd),
            ctx.tasks_done
        ));
    } else {
        out.push_str(&format!(
            "  this run    unpriced — {} finished task(s), in {} / out {} tokens\n",
            ctx.tasks_done, ctx.session_in, ctx.session_out
        ));
    }
    if let Some(pct) = u.cache_hit_percent() {
        out.push_str(&format!(
            "  cache       {pct}% of this task's prompt came from cache\n"
        ));
    }
    if agent.cost_usd().is_none() {
        out.push_str(
            "  (no [usage.prices] entry for this model: kazi shows tokens rather than\n   guessing — add one as [usage.prices.\"<model>\"])\n",
        );
    }
    if let Some(budget) = agent.max_usd_per_task() {
        out.push_str(&format!(
            "  budget      {} per task (agent.max_usd_per_task)\n",
            money(budget)
        ));
    }
    out.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_tool_text_walks_back_through_tool_results() {
        use crate::llm::{Message, ToolCall};
        let provider: std::sync::Arc<dyn crate::llm::Provider> =
            std::sync::Arc::new(crate::llm::mock::MockProvider::new(vec![]));
        let ctx = crate::tools::ToolCtx {
            cwd: std::env::temp_dir(),
            sandbox_root: None,
            timeout: std::time::Duration::from_secs(1),
            output_limit: 1024,
            allow_commands: vec![],
            approver: std::sync::Arc::new(crate::tools::AutoApprover),
            checkpointing: None,
            todos: None,
            permission: crate::tools::Permission::default(),
            subagent: None,
            staged: None,
            reviewer: None,
            jobs: None,
        };
        let mut agent = Agent::new(
            provider,
            crate::tools::ToolRegistry::builtin(),
            ctx,
            Some("sys".into()),
            4,
            1_000,
        );
        assert!(last_tool_text(&agent, 1).contains("no tool output"));

        agent.history.push(Message::assistant_with_calls(
            None,
            vec![ToolCall {
                id: "c1".into(),
                name: "read_file".into(),
                arguments: serde_json::json!({"path": "x"}),
            }],
        ));
        agent
            .history
            .push(Message::tool_result("c1", "line one\nline two", false));

        let text = last_tool_text(&agent, 1);
        assert!(text.contains("read_file"), "{text}");
        assert!(
            text.contains("line two"),
            "full output, not a preview: {text}"
        );
        assert!(last_tool_text(&agent, 2).contains("only 1 tool result"));
        assert_eq!(parse_back(""), Some(1));
        assert_eq!(parse_back("3"), Some(3));
        assert_eq!(parse_back("0"), None);
        assert_eq!(parse_back("nope"), None);
    }
}
