//! The unified message model that every provider maps to and from.
//!
//! All providers (OpenAI-compatible, Anthropic, Ollama) speak different wire
//! protocols, but the agent loop only deals with these types. Each provider
//! implements a lossless translation `Message` ⇄ protocol format:
//!
//! | internal                | OpenAI-compat                    | Anthropic                          |
//! |-------------------------|----------------------------------|------------------------------------|
//! | `Role::System`          | `role:"system"` message          | top-level `system` param           |
//! | `Role::User`            | `role:"user"`                    | `{role:"user", content:[text]}`    |
//! | `Role::Assistant`+calls | `tool_calls:[{function:{...}}]`  | `content:[{type:"tool_use",...}]`  |
//! | `Role::Tool`            | `role:"tool"` + `tool_call_id`   | `{type:"tool_result",...}` (user)  |
//!
//! Tool-call arguments are always carried as a `serde_json::Value` (object).
//! If the model emitted malformed JSON, the raw string is kept so the agent
//! loop can surface the failure back to the model, which usually corrects
//! itself on the next round.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Who produced a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    /// Result of a tool execution, tied to a specific [`ToolCall::id`].
    Tool,
}

/// One tool invocation requested by the model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// JSON object with the tool's arguments (or a raw string if unparseable).
    #[serde(default)]
    pub arguments: Value,
}

impl ToolCall {
    /// Yes, some wire formats drop the id — synthesize a stable one.
    pub fn synthetic_id(i: usize) -> String {
        format!("call_{i}")
    }
}

/// One image or PDF attached to a user message or tool result.
///
/// The bytes travel base64-encoded because that is what both wires accept and
/// what a session file can carry: a resumed conversation must be able to
/// replay the screenshot the user sent. `media_type` is the IANA type
/// ("image/png"), never a guess from the extension alone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImagePart {
    pub media_type: String,
    pub data_base64: String,
}

impl ImagePart {
    pub fn new(media_type: impl Into<String>, bytes: &[u8]) -> Self {
        Self {
            media_type: media_type.into(),
            data_base64: crate::base64::encode(bytes),
        }
    }

    /// `data:` URL form, which is what the OpenAI wire wants.
    pub fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.media_type, self.data_base64)
    }
}

/// Local evidence from one command or background job query. These fields are
/// collected at the process and permission boundaries, never parsed from logs.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CommandRecord {
    pub stdout: String,
    pub stderr: String,
    pub code: Option<i32>,
    pub elapsed_ms: u64,
    pub automatic: bool,
    pub source: String,
    pub cwd: String,
    pub command: String,
    pub impact: String,
    pub background: bool,
    /// Job startup and execution errors are status messages, not pipe data.
    pub notice: String,
}

impl CommandRecord {
    /// Pure process output for copying. Neither pipe is trimmed or filtered.
    pub fn output(&self) -> String {
        let mut text = self.stdout.clone();
        if !text.is_empty()
            && !text.ends_with('\n')
            && !self.stderr.is_empty()
            && !self.stderr.starts_with('\n')
        {
            text.push('\n');
        }
        text.push_str(&self.stderr);
        text
    }

    /// Never include stdout/stderr here: a script can print any audit label.
    pub fn audit(&self) -> String {
        let mut rows = Vec::new();
        // Polling a job does not authorize its command a second time.
        if !self.source.is_empty() {
            let kind = if self.automatic {
                "Auto-approved"
            } else {
                "Manual"
            };
            rows.push(format!("{kind} · {}", self.source));
        }
        let mode = if self.background {
            "background"
        } else {
            "foreground"
        };
        rows.push(format!("Command ({mode}) · {}", self.command));
        rows.push(format!("cwd: {}", self.cwd));
        if let Some(code) = self.code {
            rows.push(format!("exit code: {code} · {} ms", self.elapsed_ms));
        }
        if !self.impact.is_empty() {
            rows.push(format!("Shell · {}", self.impact));
        }
        if !self.notice.is_empty() {
            rows.push(self.notice.clone());
        }
        rows.join("\n")
    }
}

/// A single message in the conversation history.
///
/// Invariants maintained by the agent loop:
/// - `Role::Tool` always carries `tool_call_id` matching a preceding
///   `Role::Assistant` message's `tool_calls`.
/// - `Role::Assistant` may carry `content`, `tool_calls`, or both.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// For `Role::Tool`: whether the tool reported a failure.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_error: bool,
    /// Attachments sent with user messages or tool results. Absent in sessions written before
    /// 0.20 (the field defaults to empty), so old files still load.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImagePart>,
    /// Session-only metadata. Never include this in a provider request,
    /// including a transcript sent for summarization.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_record: Option<Box<CommandRecord>>,
    /// A configured post-edit check speaks to the model in the user role.
    /// Session replay must keep it inside the task which initiated the check.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub check_feedback: bool,
    /// User instruction delivered inside a task, not a new turn. Local only.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub steering: bool,
    /// Display-only segments on assistant messages. Local replay follows
    /// the same retention and branching rules as the containing message.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub summaries: Vec<String>,
    /// Local history only. Unix seconds at user submission or the first
    /// public answer text. Older sessions deliberately have no timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<u64>,
}

impl Message {
    pub(crate) fn starts_turn(&self) -> bool {
        self.role == Role::User && !self.steering && !self.check_feedback
    }
    pub(crate) fn for_model(&self) -> Self {
        Self {
            role: self.role,
            content: self.content.clone(),
            tool_calls: self.tool_calls.clone(),
            tool_call_id: self.tool_call_id.clone(),
            is_error: self.is_error,
            images: self.images.clone(),
            command_record: None,
            check_feedback: false,
            steering: false,
            summaries: Vec::new(),
            timestamp: None,
        }
    }
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: Role::System,
            content: Some(content.into()),
            tool_calls: vec![],
            tool_call_id: None,
            is_error: false,
            command_record: None,
            check_feedback: false,
            steering: false,
            summaries: Vec::new(),
            timestamp: None,
            images: vec![],
        }
    }
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: Some(content.into()),
            tool_calls: vec![],
            tool_call_id: None,
            is_error: false,
            command_record: None,
            check_feedback: false,
            steering: false,
            summaries: Vec::new(),
            timestamp: None,
            images: vec![],
        }
    }
    /// A user message carrying images (see [`ImagePart`]). `text` may be
    /// empty when the user only pasted a screenshot.
    pub fn user_with_images(text: impl Into<String>, images: Vec<ImagePart>) -> Self {
        let content = text.into();
        Self {
            role: Role::User,
            content: if content.trim().is_empty() {
                None
            } else {
                Some(content)
            },
            tool_calls: vec![],
            tool_call_id: None,
            is_error: false,
            command_record: None,
            check_feedback: false,
            steering: false,
            summaries: Vec::new(),
            timestamp: None,
            images,
        }
    }
    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: Role::Assistant,
            content: Some(content.into()),
            tool_calls: vec![],
            tool_call_id: None,
            is_error: false,
            command_record: None,
            check_feedback: false,
            steering: false,
            summaries: Vec::new(),
            timestamp: None,
            images: vec![],
        }
    }
    /// Assistant message that requests tool calls; `text` may be empty.
    pub fn assistant_with_calls(text: Option<String>, calls: Vec<ToolCall>) -> Self {
        let content = text.filter(|t| !t.is_empty());
        Self {
            role: Role::Assistant,
            content,
            tool_calls: calls,
            tool_call_id: None,
            is_error: false,
            command_record: None,
            check_feedback: false,
            steering: false,
            summaries: Vec::new(),
            timestamp: None,
            images: vec![],
        }
    }
    pub fn tool_result(
        tool_call_id: impl Into<String>,
        content: impl Into<String>,
        is_error: bool,
    ) -> Self {
        Self {
            role: Role::Tool,
            content: Some(content.into()),
            tool_calls: vec![],
            tool_call_id: Some(tool_call_id.into()),
            is_error,
            command_record: None,
            check_feedback: false,
            steering: false,
            summaries: Vec::new(),
            timestamp: None,
            images: vec![],
        }
    }
    /// Plain text content, or `""` when this message carries none.
    pub fn text(&self) -> &str {
        self.content.as_deref().unwrap_or("")
    }
}

/// A tool's self-description turned into a JSON-schema the model respects.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON-Schema object: `{"type":"object","properties":{...},"required":[...]}`
    pub parameters: Value,
}

/// Everything one model round needs: the full history plus the tool catalog.
#[derive(Debug, Clone)]
pub struct LlmRequest {
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
}

/// Token usage as reported by the provider (absent fields stay `None`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    /// Fresh prompt tokens the provider billed as full-price input.
    /// OpenAI-compatible endpoints count the cached share IN here;
    /// Anthropic does not (see `cache_read_tokens`).
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    /// Prompt tokens served from the provider's cache (billed cheaper).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u64>,
    /// Prompt tokens written INTO the cache this round (Anthropic bills these).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<u64>,
    /// Total prompt size, cached or not: the denominator a cache hit rate and
    /// the estimate calibration actually need. OpenAI = `prompt_tokens`;
    /// Anthropic = input + cache_read + cache_write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_total_tokens: Option<u64>,
}

impl Usage {
    /// Accumulate another usage sample (absent counts add zero).
    pub fn add(&mut self, other: &Usage) {
        fn add(a: &mut Option<u64>, b: Option<u64>) {
            if a.is_some() || b.is_some() {
                *a = Some(a.unwrap_or(0) + b.unwrap_or(0));
            }
        }
        add(&mut self.input_tokens, other.input_tokens);
        add(&mut self.output_tokens, other.output_tokens);
        add(&mut self.cache_read_tokens, other.cache_read_tokens);
        add(&mut self.cache_write_tokens, other.cache_write_tokens);
        add(&mut self.prompt_total_tokens, other.prompt_total_tokens);
    }

    /// Share of the prompt that came from cache (percent), when the provider
    /// reports both numbers. Prefers `prompt_total_tokens` (exact on both
    /// wires); without it, falls back to the cached/input ratio, which is
    /// only exact on OpenAI-compatible endpoints.
    pub fn cache_hit_percent(&self) -> Option<u64> {
        if let (Some(cached), Some(total)) = (self.cache_read_tokens, self.prompt_total_tokens) {
            return Some((cached.min(total) * 100) / total.max(1));
        }
        let cached = self.cache_read_tokens?;
        let input = self.input_tokens?;
        let denom = input.max(1);
        Some((cached.min(input) * 100) / denom)
    }

    /// `(input, output, cache_read, cache_write)` with absent values as 0.
    pub fn totals(&self) -> (u64, u64, u64, u64) {
        (
            self.input_tokens.unwrap_or(0),
            self.output_tokens.unwrap_or(0),
            self.cache_read_tokens.unwrap_or(0),
            self.cache_write_tokens.unwrap_or(0),
        )
    }
}

/// The outcome of one model round.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LlmResponse {
    /// Provider-declared, displayable summaries. Never part of the answer.
    pub summaries: Vec<String>,
    /// Natural-language reply; empty when the model only calls tools.
    pub content: Option<String>,
    pub tool_calls: Vec<ToolCall>,
    /// Provider-specific stop reason (`"stop"`, `"end_turn"`, `"tool_use"`, ...).
    pub stop_reason: Option<String>,
    pub usage: Usage,
}

impl LlmResponse {
    pub fn length_limited(&self) -> bool {
        matches!(
            self.stop_reason.as_deref(),
            Some("length" | "max_tokens" | "max_output_tokens")
        )
    }
    pub fn has_tool_calls(&self) -> bool {
        !self.tool_calls.is_empty()
    }
    pub fn text_or_empty(&self) -> &str {
        self.content.as_deref().unwrap_or("")
    }
}

/// Progressive updates while a provider streams a round.
///
/// Partial tool arguments never leave the provider. Progress exposes counts only.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    SummaryStart,
    SummaryDelta(String),
    SummaryEnd,
    PreparingAgents(usize),
    /// A fragment of assistant text, in order.
    TextDelta(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn roundtrip(m: &Message) {
        let v = serde_json::to_value(m).unwrap();
        let back: Message = serde_json::from_value(v).unwrap();
        assert_eq!(&back, m);
    }

    #[test]
    fn message_time_survives_session_json_only() {
        for mut message in [Message::user("question"), Message::assistant("reply")] {
            let old = serde_json::to_value(&message).unwrap();
            assert!(old.get("timestamp").is_none());
            roundtrip(&message);
            message.timestamp = Some(1_735_689_600);
            roundtrip(&message);
            assert_eq!(serde_json::to_value(message.for_model()).unwrap(), old);
        }
    }

    #[test]
    fn message_roundtrip_variants() {
        roundtrip(&Message::system("be helpful"));
        roundtrip(&Message::user("hi"));
        roundtrip(&Message::assistant("doing"));
        roundtrip(&Message::tool_result("call_1", "42 things", true));
    }

    #[test]
    fn assistant_with_calls_roundtrip_and_shape() {
        let m = Message::assistant_with_calls(
            Some(String::new()),
            vec![ToolCall {
                id: "c1".into(),
                name: "read_file".into(),
                arguments: json!({"path": "a.txt"}),
            }],
        );
        // empty text must be dropped, not stored as Some("")
        assert!(m.content.is_none());
        let v = serde_json::to_value(&m).unwrap();
        assert_eq!(v["role"], "assistant");
        assert_eq!(v["tool_calls"][0]["arguments"]["path"], "a.txt");
        let back: Message = serde_json::from_value(v).unwrap();
        assert_eq!(back, m);
    }

    #[test]
    fn assistant_with_calls_no_text_roundtrip() {
        let m = Message::assistant_with_calls(
            None,
            vec![ToolCall {
                id: "c2".into(),
                name: "x".into(),
                arguments: Value::Object(json!({}).as_object().unwrap().clone()),
            }],
        );
        let v = serde_json::to_value(&m).unwrap();
        let back: Message = serde_json::from_value(v).unwrap();
        assert_eq!(back, m);
    }

    #[test]
    fn cache_hit_percent_is_exact_on_both_wires() {
        // Anthropic: input EXCLUDES the cached share; the wire total is the sum
        let anthropic = Usage {
            input_tokens: Some(1_000),
            cache_read_tokens: Some(49_000),
            cache_write_tokens: None,
            prompt_total_tokens: Some(50_000),
            output_tokens: None,
        };
        assert_eq!(anthropic.cache_hit_percent(), Some(98));
        // OpenAI: prompt_tokens already counts the cached share in
        let openai = Usage {
            input_tokens: Some(52_000),
            cache_read_tokens: Some(50_000),
            cache_write_tokens: None,
            prompt_total_tokens: Some(52_000),
            output_tokens: None,
        };
        assert_eq!(openai.cache_hit_percent(), Some(96));
        // no total reported → the old cached/input fallback
        let fallback = Usage {
            input_tokens: Some(52_000),
            cache_read_tokens: Some(50_000),
            cache_write_tokens: None,
            prompt_total_tokens: None,
            output_tokens: None,
        };
        assert_eq!(fallback.cache_hit_percent(), Some(96));
        // nothing measured → nothing claimed
        assert_eq!(Usage::default().cache_hit_percent(), None);
    }
}
