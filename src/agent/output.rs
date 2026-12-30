//! Output recovery belongs to a single task. Only assistant text is persisted:
//! synthetic repair instructions never become user turns or rewind boundaries.
use super::{context::History, AgentError, AgentEvent};
use crate::llm::{LlmRequest, LlmResponse, Message};

const MAX_REPAIRS: u32 = 3;

#[derive(Default)]
pub(super) struct Output {
    attempts: u32,
    repair: Option<Repair>,
    /// The first visible delta owns the time, even if output recovery
    /// requires another provider round to finish this same message.
    pub timestamp: Option<u64>,
}

#[derive(Clone, Copy)]
enum Repair {
    Text,
    Tools,
}

impl Output {
    /// A failed round never creates a tool call. Join any visible text to
    /// the assistant prefix already retained for automatic continuation.
    pub fn retain_partial(&self, history: &mut History, text: String) {
        if text.is_empty() {
            return;
        }
        if let Some(prefix) = history
            .msgs
            .last_mut()
            .filter(|m| m.role == crate::llm::Role::Assistant && m.tool_calls.is_empty())
        {
            prefix
                .content
                .get_or_insert_with(String::new)
                .push_str(&text);
        } else if !text.trim().is_empty() {
            let mut message = Message::assistant(text);
            message.timestamp = self.timestamp;
            history.push(message);
        }
    }

    pub fn prepare(&self, req: &mut LlmRequest) {
        let Some(repair) = self.repair else { return };
        let instruction = match repair {
            Repair::Text => {
                req.tools.clear();
                "Your answer reached the output limit. Continue exactly where it stopped, in the same language. Output only the missing remainder, without repeating the prefix or adding a preamble. Complete all requested items."
            }
            Repair::Tools => "The last tool batch was incomplete or malformed. NONE of that batch ran. Reissue the needed calls with valid JSON object arguments in smaller batches (at most two calls now). Keep delegate prompts concise and self-contained. Never repeat previously completed actions.",
        };
        req.messages.push(Message::user(instruction));
    }

    /// Validate a whole batch before any approval, hook or side effect. Never
    /// splice fragments of generated JSON into an executable call.
    pub fn recover(
        &mut self,
        resp: &LlmResponse,
        history: &mut History,
        remaining: u32,
    ) -> Result<Option<AgentEvent>, AgentError> {
        let tools = resp.has_tool_calls();
        if tools && matches!(self.repair, Some(Repair::Text)) {
            return Err(AgentError::IncompleteOutput(
                "unexpected tools during text continuation",
            ));
        }
        let mut ids = std::collections::HashSet::new();
        let malformed = resp.tool_calls.iter().any(|call| {
            call.name.is_empty()
                || call.id.is_empty()
                || !ids.insert(&call.id)
                || !call.arguments.is_object()
                || (call.name == "delegate"
                    && call
                        .arguments
                        .get("prompt")
                        .and_then(|s| s.as_str())
                        .is_none_or(|s| s.trim().is_empty()))
        });
        if !resp.length_limited() && !malformed {
            if matches!(
                resp.stop_reason.as_deref(),
                Some("content_filter" | "refusal" | "pause_turn")
            ) {
                return Err(AgentError::IncompleteOutput(
                    "provider stopped before completing the response",
                ));
            }
            if !tools && matches!(resp.stop_reason.as_deref(), Some("tool_calls" | "tool_use")) {
                return Err(AgentError::IncompleteOutput(
                    "provider omitted the requested tool calls",
                ));
            }
            if !tools && resp.text_or_empty().trim().is_empty() {
                return Err(AgentError::IncompleteOutput("provider returned no answer"));
            }
            return Ok(None);
        }

        if tools {
            self.repair = Some(Repair::Tools);
        } else {
            if resp.text_or_empty().is_empty() {
                return Err(AgentError::IncompleteOutput(
                    "output limit reached without progress",
                ));
            }
            self.append(history, resp)?;
            self.repair = Some(Repair::Text);
        }
        if self.attempts >= MAX_REPAIRS || remaining == 0 {
            return Err(AgentError::IncompleteOutput(if tools {
                "tool arguments still incomplete, last batch was not run"
            } else {
                "output limit reached, partial answer retained"
            }));
        }
        self.attempts += 1;
        Ok(Some(AgentEvent::RecoveringOutput {
            tools,
            attempt: self.attempts,
        }))
    }

    pub fn append(&self, history: &mut History, resp: &LlmResponse) -> Result<(), AgentError> {
        let text = resp.text_or_empty();
        if matches!(self.repair, Some(Repair::Text)) {
            let prior = history
                .msgs
                .last_mut()
                .and_then(|m| m.content.as_mut())
                .expect("continuation follows the saved assistant prefix");
            if prior == text {
                return Err(AgentError::IncompleteOutput(
                    "continuation repeated the answer",
                ));
            }
            prior.push_str(text);
        } else {
            let mut message = Message::assistant(text);
            message.timestamp = self.timestamp;
            history.push(message);
        }
        history
            .msgs
            .last_mut()
            .unwrap()
            .summaries
            .extend_from_slice(&resp.summaries);
        Ok(())
    }
}
