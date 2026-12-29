//! Conversation history and context-window management.
//!
//! Token counting is a *character estimate* (4 chars ≈ 1 token): good enough
//! to decide when to trim, cheap, and dependency-free. Trimming drops whole
//! turns (a user task plus its tool round-trips) from the oldest end so tool
//! results are never orphaned from their assistant `tool_calls` — Anthropic,
//! for one, rejects messages whose `tool_result` lacks its `tool_use` parent.

use crate::llm::{Message, Role};

#[derive(Debug, Clone, PartialEq)]
pub struct History {
    /// Always present as messages[0] in every request, never trimmed away.
    pub system: Option<String>,
    /// Conversation in append order (system excluded).
    pub msgs: Vec<Message>,
    /// Message indexes the user pinned (`/pin`): trimming steps over the whole
    /// turn containing a pinned message, so a constraint survives the budget.
    /// Indexes shift when older turns are dropped, so they are stored as
    /// relative positions and rebased on every drain.
    pub pinned: std::collections::BTreeSet<usize>,
    /// Messages cumulatively dropped from the head (trim + compaction).
    /// Checkpoint epochs record the count when they open, so `/rewind` can
    /// translate their recorded boundary into today's index space.
    pub head_dropped: usize,
}

impl History {
    pub fn new(system: Option<String>) -> Self {
        Self {
            system,
            msgs: Vec::new(),
            pinned: std::collections::BTreeSet::new(),
            head_dropped: 0,
        }
    }

    pub fn push(&mut self, m: Message) {
        self.msgs.push(m);
    }

    /// Fresh index space: the head-drop count has no meaning after a reset,
    /// and old epochs are excluded from `/rewind` by session anyway.
    pub fn reset_msgs(&mut self) {
        self.msgs.clear();
        self.pinned.clear();
        self.head_dropped = 0;
    }
    /// `/rewind`: cut the conversation back to the given boundary (the
    /// message count where an older task started). Drops everything from
    /// the boundary on — the tail — so earlier pins keep their absolute
    /// indexes; pins at or past the boundary go with their messages.
    /// Returns how many messages were dropped.
    pub fn truncate_to(&mut self, boundary: usize) -> usize {
        let boundary = boundary.min(self.msgs.len());
        let dropped = self.msgs.len() - boundary;
        self.msgs.truncate(boundary);
        self.pinned.retain(|i| *i < boundary);
        dropped
    }

    /// Pin one message index (1-based in the transcript's display order is the
    /// UI's business; this takes the raw `msgs` index).
    pub fn pin(&mut self, idx: usize) -> bool {
        if idx >= self.msgs.len() {
            return false;
        }
        self.pinned.insert(idx);
        true
    }

    pub fn unpin(&mut self, idx: usize) -> bool {
        self.pinned.remove(&idx)
    }

    pub fn clear_pins(&mut self) {
        self.pinned.clear();
    }

    pub fn is_pinned(&self, idx: usize) -> bool {
        self.pinned.contains(&idx)
    }

    pub fn pins_len(&self) -> usize {
        self.pinned.len()
    }

    /// `(index, text)` for every pinned message, in order.
    pub fn pins_list(&self) -> Vec<(usize, String)> {
        self.pinned
            .iter()
            .filter_map(|i| self.msgs.get(*i).map(|m| (*i, m.text().to_string())))
            .collect()
    }

    /// Rebase pin indexes after `dropped` messages were removed from the head.
    fn rebase_pins(&mut self, dropped: usize) {
        if self.pinned.is_empty() {
            return;
        }
        self.pinned = self
            .pinned
            .iter()
            .filter_map(|i| i.checked_sub(dropped))
            .collect();
    }

    /// Start of the oldest pinned turn in the prospective remaining history.
    fn pin_floor(&self, start: usize) -> Option<usize> {
        let first = *self.pinned.range(start..).next()?;
        (start..=first.min(self.msgs.len() - 1))
            .rev()
            .find(|&i| self.msgs[i].role == Role::User)
    }

    pub fn msgs_len(&self) -> usize {
        self.msgs.len()
    }

    /// All messages for the next request: system first.
    pub fn messages(&self) -> Vec<Message> {
        let mut out = Vec::with_capacity(self.msgs.len() + 1);
        if let Some(s) = &self.system {
            out.push(Message::system(s.clone()));
        }
        out.extend(self.msgs.iter().map(Message::for_model));
        out
    }

    /// 4 chars ≈ 1 token, plus a flat margin of 32 per message overhead.
    /// Includes the system prompt.
    pub fn estimate_tokens(&self) -> u64 {
        self.system.as_deref().map(estimate_str).unwrap_or(0) + self.estimate_msgs_tokens()
    }

    /// Messages only, no system prompt — the `/context` breakdown needs the
    /// two numbers separately.
    pub fn estimate_msgs_tokens(&self) -> u64 {
        self.msgs.iter().map(estimate_msg_tokens).sum()
    }

    /// Drop whole turns (from oldest) until under `budget`. The most recent
    /// turn is never dropped — even if that means overshooting.
    pub fn trim_to_tokens(&mut self, budget: u64) {
        let cut = self.trim_boundary(self.estimate_tokens(), budget, Self::turn_cut);
        if cut > 0 {
            self.drop_head(cut);
        }
    }

    /// Index of the *second* user message, i.e. the boundary after the first
    /// complete turn, or `None` when fewer than two turns exist.
    fn turn_cut(msgs: &[Message]) -> Option<usize> {
        msgs.iter()
            .enumerate()
            .filter_map(|(i, m)| (m.role == Role::User).then_some(i))
            .nth(1)
    }

    /// Plan a non-destructive edit. Whole old conversations go first.
    /// A task that spans many rounds can also release completed tool groups
    /// without losing its original user instruction or an outstanding call.
    pub(super) fn summary_scope(&self, target: u64, keep_recent: u64) -> Option<SummaryScope> {
        let mut tokens = self.estimate_tokens();
        if tokens <= target {
            return None;
        }
        let latest = self.msgs.iter().rposition(|m| m.role == Role::User)?;
        let mut floor = self.msgs.len();
        let mut keep = keep_recent;
        while floor > 0 && keep > 0 {
            floor -= 1;
            keep = keep.saturating_sub(estimate_msg_tokens(&self.msgs[floor]));
        }
        // Keep the entire pinned turn and attachments in their native form.
        if let Some(pos) = self
            .msgs
            .iter()
            .enumerate()
            .position(|(i, msg)| self.is_pinned(i) || !msg.images.is_empty())
        {
            floor = floor.min(
                self.msgs[..=pos]
                    .iter()
                    .rposition(|m| m.role == Role::User)
                    .unwrap_or(0),
            );
        }
        let mut cut = 0;
        for end in 1..=latest.min(floor) {
            if self.msgs[end].role != Role::User {
                continue;
            }
            let turn = &self.msgs[cut..end];
            if !complete_groups(turn) {
                break;
            }
            tokens = tokens.saturating_sub(turn.iter().map(estimate_msg_tokens).sum::<u64>());
            cut = end;
            if tokens <= target {
                break;
            }
        }
        if cut > 0 {
            return Some(SummaryScope::Turns(cut));
        }
        if latest != 0 || floor <= 1 {
            return None;
        }
        let mut start = 1;
        let mut rounds = Vec::new();
        while start < floor {
            let Some(end) = group_end(&self.msgs, start) else {
                break;
            };
            if end > floor {
                break;
            }
            rounds.push(start..end);
            start = end;
        }
        // Keep the last group verbatim when possible. A completed group just
        // before the protected suffix can be summarized in full.
        let latest_group = rounds.last()?.clone();
        if rounds.len() > 1
            || self
                .msgs
                .get(latest_group.end)
                .is_some_and(|m| !m.tool_calls.is_empty())
        {
            let mut end = 1;
            for group in rounds {
                if group == latest_group
                    && self
                        .msgs
                        .get(group.end)
                        .is_none_or(|m| m.tool_calls.is_empty())
                {
                    break;
                }
                tokens = tokens.saturating_sub(
                    self.msgs[group.clone()]
                        .iter()
                        .map(estimate_msg_tokens)
                        .sum::<u64>(),
                );
                end = group.end;
                if tokens <= target {
                    break;
                }
            }
            if end > 1 {
                return Some(SummaryScope::Rounds(1..end));
            }
        }
        // A single oversized result can exceed the window on its own. Keep
        // the original assistant calls, IDs, error flags and sibling results.
        let index = (latest_group.start + 1..latest_group.end)
            .filter(|&i| {
                let text = self.msgs[i].text();
                !text.starts_with(TOOL_SUMMARY) && estimate_str(text) >= 256
            })
            .max_by_key(|&i| estimate_msg_tokens(&self.msgs[i]))?;
        Some(SummaryScope::Tool {
            group: latest_group,
            index,
        })
    }

    /// Legacy explicit extraction only. Automatic compaction always prepares,
    /// validates and archives a summary before committing any change.
    pub fn take_beyond_text(&mut self, target_tokens: u64) -> Option<String> {
        let cut = self.trim_boundary(self.estimate_tokens(), target_tokens, Self::turn_cut);
        if cut == 0 || !complete_groups(&self.msgs[..cut]) {
            return None;
        }
        let text = serialize_turns(&self.msgs[..cut]);
        self.drop_head(cut);
        Some(text)
    }

    fn trim_boundary(
        &self,
        mut tokens: u64,
        target_tokens: u64,
        next_cut: impl Fn(&[Message]) -> Option<usize>,
    ) -> usize {
        let mut start = 0;
        while tokens > target_tokens {
            let remaining = &self.msgs[start..];
            let Some(cut) = next_cut(remaining).filter(|&cut| cut > 0) else {
                break;
            };
            let end = start + cut;
            if self.pin_floor(start).is_some_and(|floor| end > floor) {
                break;
            }
            tokens -= remaining[..cut]
                .iter()
                .map(estimate_msg_tokens)
                .sum::<u64>();
            start = end;
        }
        start
    }

    pub(super) fn drop_head(&mut self, cut: usize) {
        self.msgs.drain(..cut);
        self.rebase_pins(cut);
        self.head_dropped += cut;
    }

    /// Append a compaction summary to the system prompt — it rides along on
    /// every future request without breaking user/assistant alternation.
    pub fn insert_summary(&mut self, text: String) {
        let label = format!("[Context summary of dropped conversation turns]\n{text}");
        self.system = Some(match &self.system {
            Some(s) => format!("{s}\n\n{label}"),
            None => label,
        });
    }
}

const TOOL_SUMMARY: &str = "[Compacted tool result]";

/// The exact mutable range can differ from the evidence shown to the
/// summarizer. In-progress tasks retain their user message verbatim.
#[derive(Debug, Clone)]
pub(super) enum SummaryScope {
    Turns(usize),
    Rounds(std::ops::Range<usize>),
    Tool {
        group: std::ops::Range<usize>,
        index: usize,
    },
}

impl SummaryScope {
    pub(super) fn range(&self) -> std::ops::Range<usize> {
        match self {
            Self::Turns(n) => 0..*n,
            Self::Rounds(range) => range.clone(),
            Self::Tool { index, .. } => *index..*index + 1,
        }
    }

    pub(super) fn transcript(&self, history: &History) -> String {
        match self {
            Self::Tool{group,index}=>format!("Summarize only the result for tool ID {:?}. Keep its outcome, changes, checks and remaining action. Other messages are context.\n{}",
                history.msgs[*index].tool_call_id.as_deref().unwrap_or_default(),serialize_turns(&history.msgs[..group.end])),
            _=>serialize_turns(&history.msgs[..self.range().end]),
        }
    }

    pub(super) fn apply(&self, history: &mut History, summary: &str) {
        match self {
            Self::Turns(n) => history.drop_head(*n),
            Self::Rounds(range) => {
                history.msgs.drain(range.clone());
                history.rebase_pins(range.len());
                history.head_dropped += range.len();
            }
            Self::Tool { index, .. } => {
                history.msgs[*index].content = Some(format!("{TOOL_SUMMARY}\n{summary}"));
                return;
            }
        }
        history.insert_summary(summary.to_owned());
    }
}

/// Consume exactly one assistant call group. Missing, duplicate or orphaned
/// results close the eligible prefix rather than shifting a cut through it.
fn group_end(msgs: &[Message], start: usize) -> Option<usize> {
    let owner = msgs.get(start)?;
    if owner.role != Role::Assistant || owner.tool_calls.is_empty() {
        return None;
    }
    let end = start + 1 + owner.tool_calls.len();
    let mut pending: std::collections::HashSet<_> =
        owner.tool_calls.iter().map(|c| c.id.as_str()).collect();
    for result in msgs.get(start + 1..end)? {
        if result.role != Role::Tool || !pending.remove(result.tool_call_id.as_deref()?) {
            return None;
        }
    }
    if msgs.get(end).is_some_and(|m| m.role == Role::Tool) {
        return None;
    }
    Some(end)
}

fn complete_groups(msgs: &[Message]) -> bool {
    let mut i = 0;
    while i < msgs.len() {
        if !msgs[i].tool_calls.is_empty() {
            let Some(end) = group_end(msgs, i) else {
                return false;
            };
            i = end;
        } else if msgs[i].role == Role::Tool {
            return false;
        } else {
            i += 1;
        }
    }
    true
}

fn serialize_turns(msgs: &[Message]) -> String {
    // Preserve every line of tool output, arguments, IDs and error markers.
    let transcript: Vec<_> = msgs.iter().map(Message::for_model).collect();
    serde_json::to_string(&transcript).expect("message values are JSON serializable")
}

pub(super) fn estimate_msg_tokens(m: &Message) -> u64 {
    let mut tokens = estimate_str(m.text()) + 32;
    for attachment in &m.images {
        tokens += if attachment.media_type == "application/pdf" {
            4096
        } else {
            1024
        };
    }
    for tc in &m.tool_calls {
        tokens += estimate_str(&tc.name) + estimate_str(&tc.arguments.to_string()) + 32;
    }
    tokens
}

fn estimate_str(s: &str) -> u64 {
    (s.chars().count() / 4).max(1) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::ToolCall;
    use serde_json::json;

    fn call(id: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            name: "t".into(),
            arguments: json!({}),
        }
    }

    #[test]
    fn oversized_parallel_result_is_complete_in_transcript_and_stays_paired() {
        let mut h = History::new(None);
        h.push(Message::user("do not overwrite the notes"));
        h.push(Message::assistant_with_calls(
            None,
            vec![call("one"), call("two")],
        ));
        h.push(Message::tool_result("two", "sibling", false));
        let raw = format!("start\n{}\nend-of-file", "x".repeat(140_000));
        h.push(Message::tool_result("one", raw, true));
        let before = h.clone();
        let scope = h.summary_scope(3000, 0).unwrap();
        assert_eq!(scope.range(), 3..4);
        let transcript = scope.transcript(&h);
        let (_, json) = transcript.split_once('\n').unwrap();
        assert_eq!(serde_json::from_str::<Vec<Message>>(json).unwrap(), h.msgs);
        assert!(
            h.summary_scope(3000, 1).is_none(),
            "protect the most recent result"
        );
        scope.apply(&mut h, "read failed");
        assert_eq!(before.msgs[..3], h.msgs[..3]);
        assert_eq!(h.msgs[3].tool_call_id.as_deref(), Some("one"));
        assert!(h.msgs[3].is_error && h.msgs[3].text().contains("read failed"));
        assert_eq!(h.head_dropped, 0);
        assert!(h.summary_scope(0, 0).is_none());
    }

    #[test]
    fn completed_rounds_can_fold_without_touching_an_incomplete_group() {
        let mut h = History::new(None);
        h.push(Message::user("original"));
        h.push(Message::assistant_with_calls(None, vec![call("a")]));
        h.push(Message::tool_result("a", "result", false));
        h.push(Message::assistant_with_calls(
            None,
            vec![call("b"), call("c")],
        ));
        h.push(Message::tool_result("b", "b".repeat(5000), false));
        let before = h.clone();
        let scope = h.summary_scope(0, 0).unwrap();
        assert_eq!(scope.range(), 1..3);
        assert!(!scope.transcript(&h).contains("bbbb"));
        scope.apply(&mut h, "read a");
        assert_eq!(&h.msgs[1..], &before.msgs[3..]);
        assert_eq!(h.msgs[0], before.msgs[0]);
        assert!(h.summary_scope(0, 0).is_none());
        h.push(Message::tool_result("b", "duplicate", false));
        assert!(h.summary_scope(0, 0).is_none());
        h.push(Message::user("new turn"));
        assert!(
            h.summary_scope(0, 0).is_none(),
            "a malformed group blocks the entire turn"
        );
    }

    #[test]
    fn recent_token_floor_and_pins_keep_whole_turns() {
        let mut h = History::new(None);
        for n in 0..3 {
            h.push(Message::user(format!("goal {n}")));
            h.push(Message::assistant(format!("answer {n}")));
        }
        let recent = h.msgs[4..].iter().map(estimate_msg_tokens).sum::<u64>();
        assert_eq!(h.summary_scope(0, recent).unwrap().range(), 0..4);
        assert_eq!(h.summary_scope(0, recent + 1).unwrap().range(), 0..2);
        h.pin(3);
        assert_eq!(h.summary_scope(0, 0).unwrap().range(), 0..2);
        h.pin(1);
        assert!(h.summary_scope(0, 0).is_none());
    }

    #[test]
    fn command_records_remain_local_even_when_the_transcript_is_summarized() {
        let mut result = Message::tool_result("old", "model-visible envelope", false);
        let legacy = serde_json::to_string(&result).unwrap();
        assert!(!legacy.contains("command_record"));
        assert_eq!(serde_json::from_str::<Message>(&legacy).unwrap(), result);
        result.command_record = Some(Box::new(crate::llm::CommandRecord {
            stdout: "sensitive uncapped output".into(),
            source: "local audit".into(),
            ..Default::default()
        }));
        assert_eq!(serialize_turns(&[result]), format!("[{legacy}]"));
    }

    #[test]
    fn messages_keeping_system_first() {
        let mut h = History::new(Some("S".into()));
        h.push(Message::user("hi"));
        h.push(Message::assistant("yo"));
        let m = h.messages();
        assert_eq!(m.len(), 3);
        assert_eq!(m[0].role, Role::System);
        assert_eq!(m[1].role, Role::User);
    }

    #[test]
    fn trim_drops_whole_turns_not_orphans() {
        let big = "x".repeat(2400); // ≈ 600 "tokens"
        let mut h = History::new(Some("S".into()));
        // turn 1: user + assistant(calls) + tool + assistant
        h.push(Message::user(big.clone()));
        h.push(Message::assistant_with_calls(None, vec![call("a")]));
        h.push(Message::tool_result("a", big.clone(), false));
        h.push(Message::assistant(big.clone()));
        // turn 2
        h.push(Message::user(big.clone()));
        h.push(Message::assistant("last"));

        // budget that only fits turn 2 (~600 tokens + system) — turn 1 must go
        h.trim_to_tokens(700);
        let msgs = h.messages();
        assert_eq!(msgs[0].role, Role::System);
        assert_eq!(
            msgs.iter().filter(|m| m.role == Role::User).count(),
            1,
            "turn 1 dropped entirely"
        );
        assert!(msgs
            .iter()
            .any(|m| m.role == Role::Assistant && m.text() == "last"));
        // no orphan tool results without their assistant call
        assert_eq!(
            msgs.iter().filter(|m| m.role == Role::Tool).count(),
            0,
            "turn 1 dropped entirely"
        );
    }

    #[test]
    fn take_beyond_text_terminates_on_a_mid_task_head() {
        // A history that starts mid-task (an older drop removed the head) and
        // holds only the newest round: nothing older is droppable, and asking
        // for target 0 must say so instead of looping forever.
        let mut h = History::new(Some("S".into()));
        h.push(Message::assistant_with_calls(None, vec![call("a")]));
        h.push(Message::tool_result("a", "x".repeat(5000), false));
        h.push(Message::assistant_with_calls(None, vec![call("b")]));
        h.push(Message::tool_result("b", "y".repeat(5000), false));

        assert!(h.take_beyond_text(0).is_none());
        assert_eq!(h.msgs_len(), 4, "the newest round stays intact");
    }

    #[test]
    fn take_beyond_text_stops_at_the_target() {
        let big = "x".repeat(400); // ≈ 100 est. tokens per message
        let mut h = History::new(Some("S".into()));
        for i in 0..4 {
            h.push(Message::user(format!("task {i} {big}")));
            h.push(Message::assistant_with_calls(
                None,
                vec![call(&format!("c{i}"))],
            ));
            h.push(Message::tool_result(format!("c{i}"), big.clone(), false));
            h.push(Message::assistant(big.clone()));
        }
        // dropping toward a target leaves the newest turn in place
        let dropped = h.take_beyond_text(200).expect("over target");
        assert!(dropped.contains("task 0"), "oldest turns go first");
        assert!(
            !dropped.contains("task 3"),
            "the newest turn must survive: {dropped}"
        );
        assert_eq!(h.msgs_len(), 4, "only the newest turn is left");
    }

    #[test]
    fn pins_can_be_listed_and_cleared() {
        let mut h = History::new(None);
        h.push(Message::user("first"));
        h.push(Message::assistant("answer"));
        assert!(h.pin(1));
        let list = h.pins_list();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].0, 1);
        assert_eq!(list[0].1, "answer");
        assert_eq!(h.pins_len(), 1);
        h.clear_pins();
        assert!(h.pins_list().is_empty());
        // pinning out of range is refused, not silently accepted
        assert!(!h.pin(99));
        // /clear drops the pins with the messages
        h.pin(0);
        h.reset_msgs();
        assert_eq!(h.pins_len(), 0);
    }

    #[test]
    fn pinned_message_survives_trimming() {
        let big = "x".repeat(400);
        let mut h = History::new(Some("S".into()));
        // turn 1 carries a constraint the user pins
        h.push(Message::user(format!("task 0 {big}")));
        h.push(Message::assistant("constraint: always use tabs"));
        // turns 2..4 are filler
        for i in 1..4 {
            h.push(Message::user(format!("task {i} {big}")));
            h.push(Message::assistant(big.clone()));
        }
        assert!(h.pin(1), "pin the constraint line");
        h.trim_to_tokens(300);
        let texts: Vec<&str> = h.msgs.iter().map(|m| m.text()).collect();
        assert!(
            texts.iter().any(|t| t.contains("always use tabs")),
            "the pinned turn must survive: {texts:?}"
        );
        // the pin index followed the remaining messages
        assert!(
            h.is_pinned(1) || h.is_pinned(0),
            "pin rebased: {:?}",
            h.pinned
        );

        // unpinned, the same history is trimmed away entirely
        let mut h2 = History::new(Some("S".into()));
        h2.push(Message::user(format!("task 0 {big}")));
        h2.push(Message::assistant("constraint: always use tabs"));
        for i in 1..4 {
            h2.push(Message::user(format!("task {i} {big}")));
            h2.push(Message::assistant(big.clone()));
        }
        h2.trim_to_tokens(300);
        assert!(!h2.msgs.iter().any(|m| m.text().contains("always use tabs")));
    }

    #[test]
    fn pinned_turn_is_never_cut_by_take_beyond_text() {
        let big = "x".repeat(400);
        let mut h = History::new(Some("S".into()));
        h.push(Message::user("keep me"));
        h.push(Message::assistant("ok"));
        for i in 0..4 {
            h.push(Message::user(format!("task {i} {big}")));
            h.push(Message::assistant(big.clone()));
        }
        h.pin(0);
        let dropped = h.take_beyond_text(10).unwrap_or_default();
        assert!(
            !dropped.contains("keep me"),
            "compaction must stop before the pinned turn: {dropped}"
        );
        assert!(h.msgs.iter().any(|m| m.text() == "keep me"));
    }

    #[test]
    fn trim_fewer_than_two_turns_keeps_everything() {
        let mut h = History::new(None);
        h.push(Message::user("x".repeat(5000)));
        h.push(Message::assistant("y".repeat(5000)));
        h.trim_to_tokens(10); // cannot drop: single turn is the latest turn
        assert_eq!(h.msgs_len(), 2);
    }

    #[test]
    fn truncate_to_cuts_the_tail_and_keeps_earlier_pins() {
        let mut h = History::new(None);
        h.push(Message::user("turn one"));
        h.push(Message::assistant("a1"));
        h.push(Message::user("turn two"));
        h.push(Message::assistant("a2"));
        h.pin(1); // a pin INSIDE the kept prefix
        h.pin(3); // a pin inside the cut tail

        let dropped = h.truncate_to(2);
        assert_eq!(dropped, 2);
        assert_eq!(h.msgs_len(), 2);
        assert!(h.is_pinned(1), "pins before the boundary keep their index");
        assert!(!h.is_pinned(3), "pins in the cut go with their messages");
        assert_eq!(h.truncate_to(99), 0, "cut past the end drops nothing");
    }

    #[test]
    fn head_drops_are_counted_so_boundaries_stay_translatable() {
        let big = "x".repeat(400);
        let mut h = History::new(Some("S".into()));
        // a first turn that a later trim will drop from the head
        h.push(Message::user(format!("task 0 {big}")));
        h.push(Message::assistant(big.clone()));
        h.push(Message::user("task 1"));
        h.push(Message::assistant("ok"));
        // epoch opens here, in the pre-trim index space
        let boundary = h.msgs_len();
        let head_dropped_at_open = h.head_dropped;
        h.push(Message::user("task 2"));
        h.push(Message::assistant("ok"));

        h.trim_to_tokens(300); // drops the first (unpinned) turn from the head
        assert!(h.head_dropped > head_dropped_at_open, "the drop is counted");
        // /rewind translates: boundary - (now - at_open) lands on task 2's
        // user message even though the indexes shifted under it
        let effective = boundary - (h.head_dropped - head_dropped_at_open);
        assert_eq!(h.msgs[effective].text(), "task 2");
        let dropped = h.truncate_to(effective);
        assert_eq!(dropped, 2, "cut lands exactly before the recorded task");
        assert_eq!(h.msgs_len(), 2);
    }
}
