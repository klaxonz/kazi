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

/// The selected result and its heading from the model's retained history.
pub(in crate::agent) fn last_tool_result(
    agent: &Agent,
    back: usize,
) -> Result<(String, &crate::llm::Message), String> {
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
        return Err("no tool output in this session yet".to_string());
    }
    let back = back.max(1);
    if back > total {
        return Err(format!("only {total} tool result(s) in this session"));
    }
    let m = tools[total - back];
    let name = m
        .tool_call_id
        .as_deref()
        .and_then(|id| names.get(id).copied())
        .unwrap_or("tool");
    let title = format!(
        "tool output {back} of {total} — {name}{}",
        if m.is_error { " (ERROR)" } else { "" }
    );
    Ok((title, m))
}

/// A bounded, standalone text report for console callers.
pub fn last_tool_text(agent: &Agent, back: usize) -> String {
    const CAP_LINES: usize = 200;
    const CAP_CHARS: usize = 12_000;
    let (title, m) = match last_tool_result(agent, back) {
        Ok(result) => result,
        Err(error) => return error,
    };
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
    format!("{title}\n{text}")
}

/// Use the same precision for the compact meter and its detail page.
pub(in crate::agent) fn context_percent(used: u64, limit: u64) -> String {
    let tenths = u128::from(used) * 1000 / u128::from(limit.max(1));
    if tenths == 0 && used > 0 {
        "<0.1%".into()
    } else if tenths % 10 == 0 {
        format!("{}%", tenths / 10)
    } else {
        format!("{}.{}%", tenths / 10, tenths % 10)
    }
}

/// `/context`: one auditable answer to "how full is the window, what gets
/// cut, and why". Estimated and measured prompt sizes, budget provenance and
/// what is left, the scope available to a forced summary, pinned turns,
/// the ledger of what was already dropped, the last
/// compaction's provenance, and what a summarizer failure retained.
pub fn context_report(agent: &Agent) -> String {
    render_context(agent, false)
}

/// The reader supplies its own heading. Keep the measured prompt and
/// remaining budget together even in a 60-column terminal.
pub(in crate::agent) fn context_panel(agent: &Agent) -> String {
    render_context(agent, true)
}

fn render_context(agent: &Agent, panel: bool) -> String {
    use crate::agent::context::estimate_msg_tokens as weight;
    use crate::config::compaction::Mode;
    use crate::llm::Role;

    /// Absolute transcript numbers are 1-based over every message ever
    /// pushed (`head_dropped + local index + 1`).
    fn range(from: usize, to: usize) -> String {
        match from.cmp(&to) {
            std::cmp::Ordering::Equal => format!("#{from}"),
            std::cmp::Ordering::Less => format!("#{from}–#{to}"),
            std::cmp::Ordering::Greater => "none".to_string(),
        }
    }

    let h = &agent.history;
    let limits = agent.context_budget();
    let budget = limits.effective;
    let sys = h
        .system
        .as_deref()
        .map(|s| (s.chars().count() as u64 / 4).max(1))
        .unwrap_or(0);
    // messages only: `estimate_tokens()` would fold the system prompt in again
    let hist = h.estimate_msgs_tokens();
    let specs = agent.request_tools();
    let tools = Agent::tool_weight(&specs);
    let calib = agent.token_calib();
    // the same calibrated number the footer bar and the compaction trigger use
    let calibrated = agent.calibrated_est_tokens();
    let percent = context_percent(calibrated, budget);
    let left = budget.saturating_sub(calibrated);
    let resolved = agent.compaction_policy();
    let policy = &resolved.policy;
    let (trigger, target) = (resolved.trigger, resolved.target);
    let boundary = match policy.mode {
        Mode::Percent => format!("{}% · {trigger} tokens · target {}% · {target} tokens",policy.trigger,policy.target),
        Mode::Auto => format!("{trigger} tokens · target {}% · {target} tokens\nAuto          10% headroom (min 8192, capped at 20%)",policy.target),
        Mode::Tokens => format!("{trigger} tokens · target {target} tokens"),
    };
    let auto = if policy.enabled {
        "Auto-compact at"
    } else {
        "Auto-compact off · configured at"
    };
    let stats = agent.context_stats();
    let mut strategy = format!(
        "{auto} {boundary} · /compact\nPolicy from   {} · {:?}\nCompactions   {} · ~{} tokens released · {} trims\n",
        resolved.source,policy.mode,stats.compactions,stats.released,stats.trims
    );
    if let Some(warning) = &resolved.warning {
        strategy.push_str(&format!("Warning       {warning}\n"));
    }
    if let Some(note) = &stats.last_note {
        strategy.push_str(&format!("Last result   {note}\n"));
    }
    if let Some(method) = &stats.last_method {
        strategy.push_str(&format!("Last method   {method}\n"));
    }
    let current = format!("{}/{}", agent.nick(), agent.provider_model());
    let mut capabilities = String::new();
    if let Some(warning) = &limits.warning {
        capabilities.push_str(&format!("Warning       {warning}\n"));
    }
    capabilities.push_str(&format!("Route         {current}\n"));
    if let Some(origin) = &limits.origin {
        capabilities.push_str(&format!("Limits via    {origin}\n"));
    }
    if limits.window.is_none() && limits.max_input.is_none() && limits.max_output.is_none() {
        capabilities.push_str("Window        unknown · input/output limits unknown\n");
    } else {
        let value =
            |v: Option<u64>| v.map_or_else(|| "unknown".to_owned(), |n| format!("{n} tokens"));
        let after_reserve = limits
            .window
            .filter(|_| limits.reserve > 0)
            .map(|n| format!(" · {} after reserve", n.saturating_sub(limits.reserve)))
            .unwrap_or_default();
        capabilities.push_str(&format!(
            "Window        {}{after_reserve}\nMax input     {}\nMax output    {}\n",
            value(limits.window),
            value(limits.max_input),
            value(limits.max_output.map(u64::from))
        ));
    }
    capabilities.push_str(&format!(
        "Reserved      {} for this reply\n",
        limits.reserve
    ));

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

    // --- bands ----------------------------------------------------------
    let mut pinned = Vec::new();
    let mut turn_start = 0;
    let mut pins = h.pinned.iter().copied().peekable();
    for (index, message) in h.msgs.iter().enumerate() {
        if message.role == Role::User {
            turn_start = index;
        }
        if pins.next_if_eq(&index).is_some() && pinned.last() != Some(&turn_start) {
            pinned.push(turn_start);
        }
    }
    let pinned_turns = pinned.len();
    let newest_turn = turn_start;
    // Force can summarize complete tool groups inside the active turn,
    // but still honors pinned turns, attachments and the recent text floor.
    let recent = (policy.keep_recent as f64 / calib).ceil() as u64;
    let scope = h.summary_scope(0, recent).map_or(0..0, |s| s.range());
    let eligible = scope.len();
    let eligible_tokens: u64 = h.msgs[scope].iter().map(weight).sum();
    let newest_tokens: u64 = h.msgs[newest_turn..].iter().map(weight).sum();
    let mut pinned_tokens = 0;
    let mut pin_ranges = Vec::new();
    for start in pinned {
        let end = h.msgs[start + 1..]
            .iter()
            .position(|m| m.role == Role::User)
            .map_or(h.msgs_len(), |n| start + 1 + n);
        pinned_tokens += h.msgs[start..end].iter().map(weight).sum::<u64>();
        pin_ranges.push(range(h.head_dropped + start + 1, h.head_dropped + end));
    }

    let mut out = if panel {
        let count = |n: u64, unit: &str| format!("{n} {unit}{}", if n == 1 { "" } else { "s" });
        let measured = match agent.measured_prompt_tokens() {
            Some(n) => format!("{} measured · scale ×{calib:.2}", count(n, "token")),
            None => "Not measured yet · ~4 chars per token".into(),
        };
        let pins = if pinned_turns == 0 {
            "None · /pin to keep instructions".into()
        } else {
            format!(
                "{} · ~{pinned_tokens} tokens",
                count(pinned_turns as u64, "turn")
            )
        };
        format!(
            "~{calibrated} / {budget} tokens   {percent}   ~{left} left\n\
             Limit from    {}\n\
             Last prompt   {measured}\n\
             {strategy}{capabilities}System        ~{sys} tokens{summary_note}\n\
             History       ~{hist} tokens · {} · latest turn ~{newest_tokens}\n\
             Tools         ~{tools} tokens · {} definitions\n\
             Force scope   ~{eligible_tokens} tokens · {} · keep {} recent tokens\n\
             Pinned        {pins}\n",
            limits.source,
            count(h.msgs_len() as u64, "message"),
            specs.len(),
            count(eligible as u64, "message"),
            policy.keep_recent
        )
    } else {
        let mut text = format!(
            "context\n  budget     {budget} tokens — {}\n  estimate   ~{calibrated} / {budget} ({percent}) · ~{left} left{}\n{capabilities}    system   ~{sys} tokens{summary_note}\n    history  ~{hist} tokens ({} messages)\n    tools    ~{tools} tokens ({} definitions)\n",
            limits.source,
            if (calib - 1.0).abs() > f64::EPSILON {
                format!(" · estimate ×{calib:.2}")
            } else {
                String::new()
            },
            h.msgs_len(),
            specs.len()
        );
        text.push_str(&format!(
            "\n  bands\n    newest turn   ~{newest_tokens} tokens\n    /compact force   ~{eligible_tokens} tokens in {eligible} message(s) · keep {} recent tokens\n    pinned        {pinned_turns} turn(s) ~{pinned_tokens} tokens (never dropped; /pin to manage)\n",
            policy.keep_recent
        ));
        if pinned_turns == 0 {
            text.push_str("    (nothing pinned — a long task can lose its oldest instructions)\n");
        }
        text
    };
    if pinned_turns > 0 {
        out.push_str(&format!(
            "    pinned ranges {} (absolute, 1-based)\n",
            pin_ranges.join(", ")
        ));
        out.push_str(&format!(
            "    /pin indexes  {:?} (current history, 0-based)\n",
            h.pinned
        ));
    }
    if h.head_dropped == 0 {
        if !panel {
            out.push_str(
                "    dropped       nothing yet — the whole conversation is still in the window\n",
            );
        }
    } else {
        out.push_str(&format!(
            "    dropped       {} message(s), {} turn(s) from the head ({} trim(s), {} compaction(s))\n",
            h.head_dropped, stats.dropped_turns, stats.trims, stats.compactions
        ));
        if let Some(trim) = &stats.last_trim {
            out.push_str(&format!(
                "      last trim   dropped {} ({} message(s), {} turn(s)), kept {}; ~{} → ~{} tokens\n",
                range(trim.from_msg, trim.to_msg),
                trim.dropped_msgs,
                trim.dropped_turns,
                range(trim.kept_from, trim.kept_to),
                trim.before_tokens,
                trim.after_tokens
            ));
        }
    }

    // --- compaction provenance -----------------------------------------
    if let Some(compaction) = &stats.last_compaction {
        out.push_str("\n  compaction\n");
        let planned = range(compaction.planned_from, compaction.planned_to);
        let kept = range(compaction.kept_from, compaction.kept_to);
        match &compaction.error {
                None => out.push_str(&format!(
                    "    last        `{}` replaced {} ({} message(s)) with {} summary ({} chars); ~{} → ~{} tokens\n",
                    compaction.model,
                    planned,
                    compaction.planned_msgs,
                    if compaction.structured {
                        "a structured `FILES:`"
                    } else {
                        "an unstructured"
                    },
                    compaction.summary_chars,
                    compaction.tokens_before,
                    compaction.tokens_after
                )),
                Some(error) => {
                    let kept_note = if compaction.kept_from == compaction.planned_from {
                        "original history kept intact"
                    } else {
                        "only the safety trim removed messages"
                    };
                    out.push_str(&format!("    failed      `{}` · {error}\n                planned {planned} · kept {kept} · {kept_note}\n", compaction.model));
                }
            }
        if stats.summarizer_failures > 1 {
            out.push_str(&format!(
                "    failures    {} summarizer failure(s) this session\n",
                stats.summarizer_failures
            ));
        }
    }

    // --- estimate vs. reality ------------------------------------------
    if !panel {
        if let Some(measured) = agent.measured_prompt_tokens() {
            out.push_str(&format!(
                "\n  measured   last round billed {measured} prompt tokens · estimate ×{calib:.2} → ~{calibrated} / {budget} ({percent}, ~{left} left)\n"
            ));
        } else {
            out.push_str(
                "\n  measured   none yet — the estimate assumes 4 chars ≈ 1 token, tool catalog included\n",
            );
        }
        out.push_str(&strategy);
    }
    if let Some((id, tokens, source)) = agent.fallback_budget().filter(|(id, _, _)| id != &current)
    {
        out.push_str(&format!(
            "  per model  fallback {id}: {tokens} tokens ({source}) — a switch recomputes the budget\n"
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

    /// Minimal agent for report tests: builtin catalog, no scripted rounds.
    fn report_agent(budget: u64) -> Agent {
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
        Agent::new(
            provider,
            crate::tools::ToolRegistry::builtin(),
            ctx,
            Some("sys".into()),
            4,
            budget,
        )
    }

    #[test]
    fn context_report_answers_remaining_and_where_the_budget_came_from() {
        use crate::llm::Message;
        let mut agent = report_agent(1_000);
        agent.context_budget.source = "agent.max_context_tokens".into();
        agent.history.push(Message::user("filler ".repeat(200)));
        agent.history.push(Message::assistant("answer"));

        let report = context_report(&agent);
        assert!(
            report.contains("budget     1000 tokens — agent.max_context_tokens"),
            "{report}"
        );
        assert!(
            report.contains(" left\n"),
            "budget remaining is stated: {report}"
        );
        assert!(report.contains("measured   none yet"), "{report}");

        // a measured round rewrites the headline in calibrated tokens
        agent.measured_prompt = Some(2_500);
        agent.token_calib = 2.0;
        let report = context_report(&agent);
        assert!(
            report.contains("billed 2500 prompt tokens"),
            "measured is reported: {report}"
        );
        assert!(
            report.contains("estimate ×2.00"),
            "the calibration factor is visible: {report}"
        );
    }

    #[test]
    fn context_panel_puts_estimate_and_last_measurement_first() {
        let mut agent = report_agent(60_000);
        agent.measured_prompt = Some(2_500);
        agent.token_calib = 1.25;
        let panel = context_panel(&agent);
        let rows = panel.lines().collect::<Vec<_>>();
        assert!(rows[0].contains("60000 tokens") && rows[0].contains(" left"));
        assert!(rows[1].contains(agent.context_budget_source()));
        assert!(rows[2].contains("2500 tokens measured") && rows[2].contains("×1.25"));
        assert!(rows.len() <= 14 && panel.contains("/compact") && !panel.starts_with("context"));
        assert_eq!(context_percent(1, 60_000), "<0.1%");
        assert_eq!(context_percent(30_720, 128_000), "24%");
        assert_eq!(context_percent(2_541, 60_000), "4.2%");
        assert_eq!(
            context_percent(u64::MAX, 1),
            format!("{}%", u128::from(u64::MAX) * 100)
        );
    }

    #[test]
    fn both_context_views_show_the_active_route_override_and_actual_savings() {
        use crate::config::compaction::{Mode, Policy};
        let mut agent = report_agent(32_000);
        let key = format!("{}/{}", agent.nick(), agent.provider_model());
        agent.compaction_settings.routes.insert(
            key.clone(),
            Policy {
                mode: Mode::Tokens,
                trigger: 50_000,
                target: 30_000,
                ..Default::default()
            },
        );
        agent.context_stats.compactions = 2;
        agent.context_stats.released = 21_000;
        agent.context_stats.last_method = Some("Structured".into());
        agent.context_stats.last_note = Some("Protected messages kept".into());
        for report in [context_panel(&agent), context_report(&agent)] {
            for needle in [
                "Auto-compact at 25600 tokens · target 19200 tokens",
                &format!("Policy from   {key}"),
                "Fixed trigger 50000",
                "Compactions   2 · ~21000 tokens released",
                "Last method   Structured",
                "Last result   Protected messages kept",
            ] {
                assert!(report.contains(needle), "{needle} in {report}");
            }
        }
        agent.compaction_settings.routes.clear();
        agent.compaction_settings.default.enabled = false;
        let panel = context_panel(&agent);
        assert!(panel.contains("Auto-compact off") && panel.contains("/compact"));
    }

    #[test]
    fn context_views_share_provider_limits_output_reserve_and_compaction_boundary() {
        let mut agent = report_agent(976_000);
        let limits = &mut agent.context_budget;
        limits.source = "discovered demo/route · context_tokens".into();
        limits.window = Some(1_000_000);
        limits.max_input = Some(1_000_000);
        limits.max_output = Some(384_000);
        limits.reserve = 24_000;
        limits.origin = Some("live".into());
        agent.measured_prompt = Some(3_200);
        agent.token_calib = 1.25;
        let used = agent.calibrated_est_tokens();
        let percent = context_percent(used, 976_000);
        let left = 976_000u64.saturating_sub(used);
        for report in [context_panel(&agent), context_report(&agent)] {
            for needle in [
                "discovered demo/route · context_tokens",
                "Limits via    live",
                "Window        1000000 tokens · 976000 after reserve",
                "Max input     1000000 tokens",
                "Max output    384000 tokens",
                "Reserved      24000 for this reply",
                "780800 tokens",
                &format!("~{used} / 976000"),
                &percent,
                &format!("~{left} left"),
            ] {
                assert!(report.contains(needle), "missing {needle} in {report}");
            }
        }
        agent.context_budget.warning = Some("Configured input 2000000 limited to 976000".into());
        agent.context_budget.origin = Some("cache".into());
        let panel = context_panel(&agent);
        assert!(
            panel.contains("Warning       Configured input 2000000 limited to 976000")
                && panel.contains("Limits via    cache"),
            "{panel}"
        );
    }

    #[test]
    fn context_report_names_what_was_dropped_and_who_summarized() {
        use crate::agent::{CompactionRecord, TrimRecord};
        use crate::llm::Message;

        let mut agent = report_agent(1_000);
        agent.history.head_dropped = 12;
        agent.history.push(Message::user("newest task"));
        agent.history.push(Message::assistant("answer"));
        assert!(agent.history.pin(1), "pin inside the newest turn");
        agent.context_stats.trims = 2;
        agent.context_stats.dropped_turns = 3;
        agent.context_stats.last_trim = Some(TrimRecord {
            dropped_msgs: 8,
            dropped_turns: 2,
            from_msg: 5,
            to_msg: 12,
            kept_from: 13,
            kept_to: 20,
            before_tokens: 900,
            after_tokens: 700,
        });
        agent.context_stats.compactions = 1;
        agent.context_stats.last_compaction = Some(CompactionRecord {
            model: "primary".into(),
            planned_msgs: 4,
            planned_from: 1,
            planned_to: 4,
            structured: true,
            summary_chars: 120,
            kept_from: 5,
            kept_to: 20,
            tokens_before: 1_200,
            tokens_after: 700,
            error: None,
        });

        let report = context_report(&agent);
        for needle in [
            "12 message(s), 3 turn(s) from the head",
            "pinned ranges #13–#14",
            "last trim   dropped #5–#12 (8 message(s), 2 turn(s)), kept #13–#20",
            "`primary` replaced #1–#4 (4 message(s)) with a structured `FILES:` summary (120 chars)",
            "pinned        1 turn(s)",
        ] {
            assert!(report.contains(needle), "missing {needle:?} in:\n{report}");
        }
    }

    #[test]
    fn context_report_shows_what_a_failed_summarizer_kept() {
        use crate::agent::CompactionRecord;

        let mut agent = report_agent(1_000);
        agent.history.head_dropped = 9;
        agent.context_stats.summarizer_failures = 2;
        agent.context_stats.last_compaction = Some(CompactionRecord {
            model: "primary".into(),
            planned_msgs: 9,
            planned_from: 1,
            planned_to: 9,
            kept_from: 10,
            kept_to: 14,
            tokens_before: 1_400,
            tokens_after: 1_100,
            error: Some("connection reset".into()),
            ..Default::default()
        });

        let report = context_report(&agent);
        for needle in [
            "`primary` · connection reset",
            "planned #1–#9 · kept #10–#14",
            "only the safety trim removed messages",
            "2 summarizer failure(s)",
        ] {
            assert!(report.contains(needle), "missing {needle:?} in:\n{report}");
        }
    }

    #[test]
    fn a_restored_session_can_drop_the_old_context_ledger() {
        use crate::agent::TrimRecord;

        let mut agent = report_agent(1_000);
        agent.history.head_dropped = 5;
        agent.context_stats.trims = 4;
        agent.context_stats.last_trim = Some(TrimRecord {
            dropped_msgs: 5,
            dropped_turns: 2,
            from_msg: 1,
            to_msg: 5,
            kept_from: 6,
            kept_to: 9,
            before_tokens: 900,
            after_tokens: 600,
        });
        assert!(context_report(&agent).contains("last trim"));
        assert!(context_panel(&agent).contains("last trim"));

        // what a session restore does: swap in a fresh History, then drop the
        // previous conversation's accounting (the method is crate-visible for
        // the TUI session loader)
        agent.history = crate::agent::context::History::new(Some("sys".into()));
        agent.reset_context_ledger();
        let report = context_report(&agent);
        assert!(report.contains("dropped       nothing yet"), "{report}");
        assert!(!report.contains("last trim"), "{report}");
    }

    #[test]
    fn context_report_shows_the_fallback_models_own_budget() {
        let cfg: crate::config::Config = toml::from_str(
            r#"
[agent]
auto_fallback = true
fallback = "gateway/auto/backup"
[providers.gateway]
type = "openai"
model = "primary"
no_auth = true
[models.backup]
context_tokens = 24000
"#,
        )
        .unwrap();
        let agent = Agent::local_cli_with_approver(
            &cfg,
            Some("gateway"),
            Some("primary"),
            std::sync::Arc::new(crate::tools::AutoApprover),
            crate::tools::PermissionMode::ReadOnly,
        )
        .unwrap();
        let report = context_report(&agent);
        assert!(
            report.contains(&format!(
                "{} tokens — built-in default",
                crate::agent::DEFAULT_MAX_CONTEXT_TOKENS
            )),
            "the current model's provenance is stated:\n{report}"
        );
        assert!(
            report.contains(
                "fallback gateway/auto/backup: 24000 tokens (models.\"backup\".context_tokens)"
            ),
            "per-model budgets are not shared implicitly:\n{report}"
        );
    }

    /// Scaled, reproducible benchmark for the report path: `/context` walks
    /// the history several times and must stay linear. Run with
    /// `KAZI_BENCH_CONTEXT_MSGS=1000,10000 cargo test --release --lib benchmark_context_report -- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark; set KAZI_BENCH_CONTEXT_MSGS"]
    fn benchmark_context_report_scaling() {
        use crate::llm::Message;
        use std::time::{Duration, Instant};

        let sizes = std::env::var("KAZI_BENCH_CONTEXT_MSGS")
            .unwrap_or_else(|_| "100,1000,10000".to_string());
        for size in sizes
            .split(',')
            .filter_map(|size| size.trim().parse::<usize>().ok())
        {
            let mut agent = report_agent(200_000);
            agent.context_budget.source = "models.\"bench\".context_tokens".into();
            for i in 0..size {
                match i % 3 {
                    0 => agent
                        .history
                        .push(Message::user(format!("task {i} {}", "x".repeat(60)))),
                    1 => agent.history.push(Message::assistant(format!(
                        "answer {i} {}",
                        "y".repeat(120)
                    ))),
                    _ => agent.history.push(Message::tool_result(
                        format!("call-{i}"),
                        format!("tool output {i}"),
                        false,
                    )),
                }
            }
            if size > 4 {
                agent.history.pin(size / 2);
            }
            agent.measured_prompt = Some(120_000);
            agent.token_calib = 1.1;

            let mut samples = Vec::with_capacity(20);
            for _ in 0..20 {
                let started = Instant::now();
                let report = context_report(&agent);
                std::hint::black_box(report.len());
                samples.push(started.elapsed());
            }
            samples.sort();
            let median = samples[samples.len() / 2];
            let best = samples[0];
            assert!(
                median < Duration::from_millis(250),
                "report for {size} messages must stay interactive, took {median:?}"
            );
            println!(
                "context report: {size:>6} messages · min {:.3} ms · median {:.3} ms",
                best.as_secs_f64() * 1e3,
                median.as_secs_f64() * 1e3
            );
        }
    }
}
