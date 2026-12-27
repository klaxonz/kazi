use crate::agent::{context::History, session, Agent};
use crate::tools::checkpoint;

use super::commands::usage_for;

/// `/resume` with no argument: what is stored, newest first, with size and age.
pub fn sessions_text() -> String {
    let have = session::list_summaries();
    if have.is_empty() {
        return "no stored sessions yet — sessions save automatically after each task".to_string();
    }
    let mut out = String::from("stored sessions (newest first):\n");
    for s in have.iter().take(20) {
        let topic = s
            .topic
            .clone()
            .unwrap_or_default()
            .replace(['\n', '\r'], " ");
        out.push_str(&format!(
            "  {:<28} {:>4} msgs  {:>3}  {}\n",
            s.name,
            s.messages,
            age_label(s.saved_at),
            topic
        ));
    }
    if have.len() > 20 {
        out.push_str(&format!("  … +{} more\n", have.len() - 20));
    }
    out.push_str(&usage_for("/resume"));
    out
}

/// Human age label for a save timestamp (`3m`, `4h`, `2d`).
fn age_label(saved_at: u64) -> String {
    let secs = session::now_secs().saturating_sub(saved_at);
    match secs {
        0..=59 => "now".to_string(),
        60..=3599 => format!("{}m", secs / 60),
        3600..=86_399 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86_400),
    }
}

/// Session names matching a (possibly partial) prefix, newest first.
fn matching_sessions(prefix: &str) -> Vec<String> {
    session::list()
        .into_iter()
        .filter(|n| n.starts_with(prefix))
        .collect()
}

/// `/resume <prefix>`: load a stored session into the agent. Returns the
/// resolved session name (so the caller repoints auto-save at it) plus the
/// text the TUI prints.
pub async fn resume_text(agent: &mut Agent, prefix: &str) -> (Option<String>, String) {
    match session::resolve(prefix) {
        Some(name) => resume_exact(agent, &name),
        None => {
            let matches = matching_sessions(prefix);
            let text = if matches.len() > 1 {
                format!(
                    "`{prefix}` is ambiguous — {} sessions match: {}",
                    matches.len(),
                    matches.join(", ")
                )
            } else {
                format!("no stored session matches `{prefix}` (bare /resume lists them)")
            };
            (None, text)
        }
    }
}

pub(crate) fn resume_exact(agent: &mut Agent, name: &str) -> (Option<String>, String) {
    match session::load(name) {
        Ok(file) => {
            let sys = file.system.or_else(|| agent.history.system.clone());
            agent.history = History::new(sys);
            agent.history.msgs = file.messages;
            let count = agent.history.msgs_len();
            (
                Some(name.to_owned()),
                format!("loaded {name} ({count} messages) — auto-save now targets `{name}`"),
            )
        }
        Err(error) => (None, format!("resume failed: {error}")),
    }
}

/// `/new` and `/clear`: reset the history and pick a fresh autosave target.
/// Returns `(session name, note)` — callers store the name themselves.
pub fn start_new_session(agent: &mut Agent, topic: Option<&str>) -> (String, String) {
    agent.reset();
    let name = pick_session_name(topic);
    let note = format!("new session -> {name}");
    (name, note)
}

/// Turn a user-supplied topic into a safe file/stem name:
/// keep letters/digits (incl. CJK), spaces→`-`, drops filesystem-hostile
/// chars, trims to 32 chars, falls back to `""` when nothing survives.
pub fn slugify(topic: &str) -> String {
    let banned = ['<', '>', ':', '"', '/', '\\', '|', '?', '*'];
    let cleaned: String = topic
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .chars()
        .filter(|c| !banned.contains(c) && !c.is_control())
        .map(|c| if c == ' ' { '-' } else { c })
        .collect();
    let trimmed = cleaned
        .trim_matches('-')
        .chars()
        .take(32)
        .collect::<String>();
    trimmed.trim_end_matches(['-', '.', ' ']).to_string()
}

/// Pick the autosave target for a fresh session: the given slug (dotted with
/// `-2`, `-3`... on collision — never clobber an existing session file), or
/// the timestamp default.
fn pick_session_name(topic: Option<&str>) -> String {
    let base = match topic.map(slugify).filter(|s| !s.is_empty()) {
        Some(n) => n,
        None => return session::default_name(),
    };
    let mut name = base.clone();
    let mut n = 2;
    while session::load(&name).is_ok() {
        name = format!("{base}-{n}");
        n += 2;
    }
    name
}

/// Replay the last `tasks` checkpointed tasks via the agent's store.
/// Executed by the TUI's `/undo`.
pub fn undo_tasks(agent: &Agent, tasks: usize) -> std::io::Result<Vec<(u64, checkpoint::Undone)>> {
    match &agent.ctx.checkpointing {
        Some(cp) => cp.rewind(tasks),
        None => Ok(Vec::new()),
    }
}

/// Capture the checkpoint opened by the task that just returned, including
/// one that failed or was cancelled after making edits.
pub fn task_changes(agent: &Agent, epoch: u64) -> std::io::Result<Option<checkpoint::TaskChanges>> {
    match &agent.ctx.checkpointing {
        Some(cp) => cp.task_changes(epoch),
        None => Ok(None),
    }
}

/// Undo the changes captured for this task in the current conversation.
pub fn undo_task_changes(
    agent: &Agent,
    changes: &checkpoint::TaskChanges,
) -> Result<checkpoint::Undone, String> {
    agent
        .ctx
        .checkpointing
        .as_ref()
        .ok_or_else(|| "no checkpoints in this session".to_string())?
        .undo_task_changes(changes)
}

/// Listing cap for the undo report — a big refactor can touch many files.
const UNDO_LIST_CAP: usize = 25;

/// `/undo [n]` — the report the TUI prints into its transcript.
pub fn undo_text(agent: &Agent, tasks: usize) -> String {
    let replayed = match undo_tasks(agent, tasks) {
        Ok(replayed) => replayed,
        Err(e) => return format!("undo failed: {e}"),
    };
    if replayed.is_empty() {
        return "nothing to undo (no checkpointed task left)".to_string();
    }
    let restored: usize = replayed.iter().map(|(_, d)| d.restored.len()).sum();
    let removed: usize = replayed.iter().map(|(_, d)| d.removed.len()).sum();
    let failed: usize = replayed.iter().map(|(_, d)| d.failed.len()).sum();
    let mut out = if replayed.len() == 1 {
        format!("restored the last task's checkpoint — {restored} restored, {removed} removed")
    } else {
        format!(
            "rewound {} tasks — {restored} restored, {removed} removed",
            replayed.len()
        )
    };
    if failed > 0 {
        out.push_str(&format!(", {failed} failed"));
    }
    if replayed.len() == 1 {
        // one task: name every path, like a receipt
        let (_, done) = &replayed[0];
        for (label, paths) in [
            ("restored ", &done.restored),
            ("removed  ", &done.removed),
            ("failed   ", &done.failed),
        ] {
            for p in paths.iter().take(UNDO_LIST_CAP) {
                out.push_str(&format!("\n  {label}{}", p.display()));
            }
            if paths.len() > UNDO_LIST_CAP {
                out.push_str(&format!(
                    "\n  {label}… +{} more",
                    paths.len() - UNDO_LIST_CAP
                ));
            }
        }
    } else {
        // several tasks: a per-task tally, then only the files that failed
        for (epoch, done) in &replayed {
            let label = agent
                .ctx
                .checkpointing
                .as_ref()
                .and_then(|cp| cp.epoch_meta(*epoch))
                .map(|m| format!(" · {}", m.task))
                .unwrap_or_default();
            out.push_str(&format!(
                "\n  task {epoch}{label}: {} restored, {} removed{}",
                done.restored.len(),
                done.removed.len(),
                if done.failed.is_empty() {
                    String::new()
                } else {
                    format!(", {} failed", done.failed.len())
                }
            ));
        }
        for (epoch, done) in &replayed {
            for p in done.failed.iter().take(UNDO_LIST_CAP) {
                out.push_str(&format!("\n  failed (task {epoch}) {}", p.display()));
            }
        }
    }
    if failed > 0 {
        out.push_str("\n  (failed files stay undoable — /undo retries them)");
    }
    out
}

pub(in crate::agent) enum RewindOutcome {
    NoCheckpoint,
    Failed(String),
    Rewound {
        oldest_epoch: u64,
        summary: String,
        report: String,
    },
}

pub fn rewind_text(agent: &mut Agent, tasks: usize) -> String {
    match rewind_session(agent, tasks) {
        RewindOutcome::NoCheckpoint => "No checkpoints left for this session in this run.".into(),
        RewindOutcome::Failed(error) => error,
        RewindOutcome::Rewound { report, .. } => report,
    }
}

/// `/rewind [n]` — replay the newest n checkpointed tasks of THIS
/// conversation AND cut the history back to where the oldest of them began,
/// so the disk and the model's memory agree on what happened. Unlike
/// `/undo` this needs the agent's history, so it refuses while a task runs.
pub(in crate::agent) fn rewind_session(agent: &mut Agent, tasks: usize) -> RewindOutcome {
    let Some(cp) = agent.ctx.checkpointing.clone() else {
        return RewindOutcome::NoCheckpoint;
    };
    let replayed = match cp.rewind_conversation(tasks) {
        Ok(replayed) => replayed,
        Err(e) => {
            return RewindOutcome::Failed(format!(
                "Rewind failed. Chat kept. Some files may have changed.\n{e}"
            ))
        }
    };
    if replayed.is_empty() {
        return RewindOutcome::NoCheckpoint;
    }
    let restored: usize = replayed.iter().map(|(_, _, d)| d.restored.len()).sum();
    let removed: usize = replayed.iter().map(|(_, _, d)| d.removed.len()).sum();
    let failed: usize = replayed.iter().map(|(_, _, d)| d.failed.len()).sum();
    let mut out = format!(
        "rewound {} task(s) — {restored} restored, {removed} removed",
        replayed.len()
    );
    if failed > 0 {
        out = format!("Rewind incomplete. Chat kept.\n{restored} restored, {removed} removed, {failed} failed");
    }
    for (epoch, meta, done) in &replayed {
        out.push_str(&format!(
            "\n  task {epoch} · {}: {} restored, {} removed{}",
            meta.task,
            done.restored.len(),
            done.removed.len(),
            if done.failed.is_empty() {
                String::new()
            } else {
                format!(", {} failed", done.failed.len())
            }
        ));
    }
    for (epoch, _, done) in &replayed {
        for p in done.failed.iter().take(UNDO_LIST_CAP) {
            out.push_str(&format!("\n  failed (task {epoch}) {}", p.display()));
        }
    }
    if failed > 0 {
        out.push_str("\nReview the files before retrying /rewind.");
        return RewindOutcome::Failed(out);
    }
    // the cut: back to where the OLDEST rewound task began, translated
    // through whatever the context budget dropped from the head since.
    // Within one launch the translation is exact; anything older never
    // reaches this point (the launch id in the meta filters it out).
    let (oldest_epoch, oldest, _) = replayed.last().expect("checked non-empty");
    let boundary = oldest.boundary.saturating_sub(
        agent
            .history
            .head_dropped
            .saturating_sub(oldest.head_dropped),
    );
    let cut = agent.history.truncate_to(boundary);
    agent.reset_context_ledger();
    out.push_str(&format!(
        "\nconversation cut back {cut} message(s) — the next round no longer knows the rewound tasks"
    ));
    let count = replayed.len();
    let noun = if count == 1 { "task" } else { "tasks" };
    let mut summary = format!("Rewound {count} {noun}");
    for (number, action) in [(restored, "restored"), (removed, "removed")] {
        if number > 0 {
            let noun = if number == 1 { "file" } else { "files" };
            summary.push_str(&format!(" · {number} {noun} {action}"));
        }
    }
    RewindOutcome::Rewound {
        oldest_epoch: *oldest_epoch,
        summary,
        report: out,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pick_session_name_never_clobbers() {
        let base = format!("pick-test-{}", std::process::id());
        session::save(&base, None, &[]).unwrap();
        let name = pick_session_name(Some(&base));
        assert_ne!(name, base, "existing session must not be reused");
        assert!(name.starts_with(&format!("{base}-")));
        std::fs::remove_file(
            session::sessions_dir()
                .unwrap()
                .join(format!("{base}.json")),
        )
        .unwrap();
    }

    #[test]
    fn keeps_cjk_and_words_with_dash() {
        assert_eq!(slugify("修 kproxy 的代理问题"), "修-kproxy-的代理问题");
        assert_eq!(slugify("fix kproxy proxy"), "fix-kproxy-proxy");
    }

    #[test]
    fn strips_filesystem_hostile_chars() {
        assert_eq!(slugify("fix:kproxy/proxy?*"), "fixkproxyproxy");
        assert_eq!(slugify("a<b>c\"d"), "abcd");
        assert_eq!(slugify("x\\y|z"), "xyz");
    }

    #[test]
    fn empty_and_junk_topics_fall_back() {
        assert_eq!(slugify(""), "");
        assert_eq!(slugify("///:"), "");
        assert_eq!(slugify(" leading space "), "leading-space");
    }

    #[test]
    fn truncates_to_32_chars() {
        let long = "abcdefgh".repeat(6);
        assert_eq!(slugify(&long).chars().count(), 32);
        assert!(!slugify(&long).ends_with('-'));
    }
}
