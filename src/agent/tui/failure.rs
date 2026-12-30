use crate::agent::AgentError;
use crate::llm::LlmError;

use super::{theme::sanitize_terminal, ModelState};

#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct Failure {
    pub title: std::borrow::Cow<'static, str>,
    pub status: Option<u16>,
    pub reason: String,
    pub hint: std::borrow::Cow<'static, str>,
    #[serde(default)]
    recovery: Option<Remedy>,
    pub model: String,
    // Raw upstream responses and executable UI actions stay in this process.
    #[serde(skip)]
    pub details: String,
    pub partial: bool,
    #[serde(skip)]
    pub model_state: Option<ModelState>,
}

/// Only a local recommendation is persisted. A provider or a session
/// document cannot supply an executable command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum Remedy {
    Model,
    Access,
    Compact,
    Edit,
    Costs,
}

impl Failure {
    fn new(
        title: &'static str,
        reason: impl Into<String>,
        hint: &'static str,
        recovery: Option<Remedy>,
    ) -> Self {
        Self {
            title: title.into(),
            reason: reason.into(),
            hint: hint.into(),
            recovery,
            status: None,
            model: String::new(),
            details: String::new(),
            partial: false,
            model_state: None,
        }
    }

    pub fn describe(error: &AgentError) -> Self {
        let mut failure = match error {
            AgentError::Provider(error) => Self::provider(error),
            AgentError::VisionUnsupported { nick, .. } => Self::new(
                "Images unsupported",
                format!("Image input is disabled for {nick}."),
                "Choose a compatible model or start a session without attachments.",
                Some(Remedy::Model),
            ),
            AgentError::DelegateFailed(reason) => Self::new(
                "Agent retry failed",
                reason.clone(),
                "Open /agents to review the failure.",
                None,
            ),
            AgentError::IncompleteOutput(reason) => Self::new(
                "Incomplete response",
                *reason,
                "Review the partial result before continuing or increasing the output budget.",
                None,
            ),
            AgentError::Compaction(reason) => Self::new(
                "Compaction failed",
                reason.clone(),
                "Review /context or retry /compact force.",
                Some(Remedy::Compact),
            ),
            AgentError::GoalPaused(reason) => Self::new(
                "Goal paused",
                reason.clone(),
                "Review /goal before using /goal resume.",
                None,
            ),
            AgentError::CompactionPaused => Self::new(
                "Compaction paused",
                "The updated context is ready.",
                "Use /retry continue to resume without replaying completed tools.",
                None,
            ),
            AgentError::ContextOverflow(note) => Self::new(
                "Context overflow",
                note.clone(),
                "Review /context, use /compact force or switch models.",
                Some(Remedy::Compact),
            ),
            AgentError::ContextFull { used, budget } => Self::new(
                "Context full",
                format!("Estimated input {used} tokens exceeds the {budget} token budget."),
                "Shorten the request or switch to a larger model.",
                Some(Remedy::Model),
            ),
            AgentError::RoundsExceeded(limit) => Self::new(
                "Round limit reached",
                format!("The task used all {limit} rounds."),
                "Ask for a smaller step or adjust agent.max_rounds.",
                None,
            ),
            AgentError::BudgetExceeded { spent, budget } => Self::new(
                "Task budget reached",
                format!("This task spent ${spent:.4} against a ${budget:.2} budget."),
                "Review costs before continuing.",
                Some(Remedy::Costs),
            ),
            AgentError::Cancelled => Self::new("Task cancelled", "", "", None),
        };
        if matches!(error, AgentError::Provider(_)) && failure.can_switch() {
            failure.model_state = Some(match failure.status {
                Some(401..=404) => ModelState::Unavailable,
                Some(429) => ModelState::Limited,
                _ => ModelState::Failed,
            });
        }
        failure.details = match error {
            AgentError::Provider(LlmError::Api { body, .. }) if !body.trim().is_empty() => {
                body.clone()
            }
            _ => error.to_string(),
        };
        failure
    }

    pub fn can_switch(&self) -> bool {
        matches!(self.recovery, Some(Remedy::Model | Remedy::Access))
    }

    pub fn recovery_command(&self) -> Option<(&'static str, &'static str)> {
        Some(match self.recovery? {
            Remedy::Access => ("auth", "Check access"),
            Remedy::Compact => ("compact", "Compact chat"),
            Remedy::Edit => ("retry edit", "Edit prompt"),
            Remedy::Model => ("model", "Switch model"),
            Remedy::Costs => ("cost", "View costs"),
        })
    }

    pub fn test_summary(&self) -> String {
        let reason = super::clip(&self.reason, 96);
        let message = if reason.is_empty() {
            self.title.to_string()
        } else if reason
            .to_ascii_lowercase()
            .starts_with(&self.title.to_ascii_lowercase())
        {
            reason
        } else {
            format!("{} · {reason}", self.title)
        };
        match self.status {
            Some(status) => format!("HTTP {status} · {message}"),
            None => message,
        }
    }

    pub fn diagnostic(&self) -> String {
        let code = self
            .status
            .map_or(String::new(), |status| format!("  HTTP {status}"));
        if self.details.is_empty() {
            return format!(
                "{}{}\n{}\n\n{}\n{}",
                self.title, code, self.model, self.reason, self.hint
            );
        }
        let body = serde_json::from_str::<serde_json::Value>(&self.details)
            .and_then(|value| serde_json::to_string_pretty(&value))
            .unwrap_or_else(|_| self.details.clone());
        format!("{}{}\n{}\n\n{}", self.title, code, self.model, body)
    }

    fn provider(error: &LlmError) -> Self {
        match error {
            LlmError::Api { status, body } => Self::http(*status, body),
            LlmError::Auth(text) => {
                let (status, body) = text
                    .strip_prefix("request rejected by the provider (HTTP ")
                    .and_then(|rest| rest.split_once("): "))
                    .and_then(|(code, body)| Some((code.parse().ok()?, body)))
                    .unwrap_or((0, text.as_str()));
                Self::http(status, body.split("\n  →").next().unwrap_or_default())
            }
            LlmError::RateLimited { retry_after_ms } => {
                let hint = retry_after_ms.map_or_else(
                    || "Wait a moment before trying again.".to_string(),
                    |ms| format!("Wait {}s before trying again.", ms.div_ceil(1000)),
                );
                let mut failure = Self::new("Rate limited", hint, "", Some(Remedy::Model));
                failure.status = Some(429);
                failure
            }
            LlmError::Network(error) if error.is_timeout() => Self::timeout(),
            LlmError::Network(_) => Self::new(
                "Connection failed",
                "Could not reach the provider.",
                "Check your connection and the provider address.",
                Some(Remedy::Model),
            ),
            LlmError::Stream(_) => Self::new(
                "Response interrupted",
                "The stream ended before the reply was complete.",
                "Review any partial output before retrying.",
                Some(Remedy::Model),
            ),
            LlmError::Format(_) => Self::new(
                "Unreadable response",
                "The response did not match the expected format.",
                "Check the provider configuration or switch models.",
                Some(Remedy::Model),
            ),
        }
    }

    fn timeout() -> Self {
        Self::new(
            "Request timed out",
            "The provider did not respond in time.",
            "Retry in a moment or switch models.",
            Some(Remedy::Model),
        )
    }

    fn http(status: u16, body: &str) -> Self {
        let parsed = serde_json::from_str::<serde_json::Value>(body).ok();
        let message = match &parsed {
            Some(value) => [
                &value["error"]["message"],
                &value["message"],
                &value["detail"],
                &value["error"],
                value,
            ]
            .into_iter()
            .find_map(|field| field.as_str())
            .unwrap_or_default(),
            None => body.trim(),
        };
        let message = sanitize_terminal(message)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let message = if message.starts_with(['{', '[', '<'])
            || message.contains("://")
            || message.contains("{\"")
        {
            ""
        } else {
            message.as_str()
        };
        let mut signals = message.to_ascii_lowercase();
        if let Some(value) = &parsed {
            for key in ["code", "type"] {
                if let Some(code) = value["error"][key].as_str().or_else(|| value[key].as_str()) {
                    signals.push(' ');
                    signals.push_str(&code.to_ascii_lowercase());
                }
            }
        }
        let has = |needles: &[&str]| needles.iter().any(|needle| signals.contains(needle));
        let reason = |fallback| {
            if message.is_empty() {
                fallback
            } else {
                message
            }
        };
        let mut failure = if status == 402
            || has(&[
                "insufficient_quota",
                "insufficient balance",
                "insufficient credits",
                "quota exhausted",
                "exceeded your current quota",
                "credit balance",
                "余额不足",
                "额度不足",
            ]) {
            Self::new(
                "Provider quota exhausted",
                "The provider reports insufficient credit or quota.",
                "Check billing or choose another provider.",
                Some(Remedy::Model),
            )
        } else if has(&[
            "context_length_exceeded",
            "context window",
            "maximum context length",
            "context length exceeded",
            "too many input tokens",
            "prompt is too long",
            "上下文长度",
        ]) {
            Self::new(
                "Context limit reached",
                "The conversation is too long for this model.",
                "Use /compact to shorten this chat or /new to start fresh.",
                Some(Remedy::Compact),
            )
        } else if status == 401
            || has(&[
                "invalid_api_key",
                "invalid api key",
                "incorrect api key",
                "incorrect_api_key",
                "invalid credentials",
                "authentication_error",
                "expired token",
            ])
        {
            Self::new(
                "Authentication failed",
                "The provider did not accept the credentials.",
                "Check the active key with /auth, then update the provider credentials.",
                Some(Remedy::Access),
            )
        } else if let Some((name, service)) = message
            .split_once(" is switched off in ")
            .or_else(|| message.split_once(" is disabled in "))
        {
            let service = service.split([',', ';', '.']).next().unwrap_or_default();
            Self::new(
                "Model unavailable",
                format!("{name} is disabled in {service}."),
                if has(&["providers"]) {
                    "Enable it under Providers or choose another model."
                } else {
                    "Choose another model or re-enable the provider."
                },
                Some(Remedy::Model),
            )
        } else if status == 403 || status == 0 || has(&["model_not_in_plan"]) {
            Self::new(
                "Access denied",
                reason("The provider rejected this request."),
                "Check model permissions and plan access.",
                Some(Remedy::Model),
            )
        } else if has(&[
            "model_not_found",
            "model not found",
            "unknown model",
            "no such model",
        ]) || (status == 404 && has(&["model", "not served"]))
        {
            Self::new(
                "Model unavailable",
                reason("The provider could not find the selected model."),
                "Select an available model or check the model ID.",
                Some(Remedy::Model),
            )
        } else {
            match status {
                404 => Self::new(
                    "Resource not found",
                    reason("The provider could not find the requested resource."),
                    "Check the model ID and provider address.",
                    Some(Remedy::Model),
                ),
                408 | 504 => Self::timeout(),
                429 => Self::new(
                    "Rate limited",
                    "Wait a moment before trying again.",
                    "",
                    Some(Remedy::Model),
                ),
                400 | 422 => Self::new(
                    "Request rejected",
                    reason("The provider could not process this request."),
                    "Review the error details, then edit the prompt or request settings.",
                    Some(Remedy::Edit),
                ),
                413 => Self::new(
                    "Request too large",
                    "The request exceeds the provider's size limit.",
                    "Shorten the prompt or remove large attachments.",
                    Some(Remedy::Edit),
                ),
                500..=599 => Self::new(
                    "Provider error",
                    reason("The provider could not complete this request."),
                    "Try again later or switch models.",
                    Some(Remedy::Model),
                ),
                _ => Self::new(
                    "Request rejected",
                    reason("The provider did not accept this request."),
                    "Check the request and model settings.",
                    Some(Remedy::Model),
                ),
            }
        };
        failure.status = (status != 0).then_some(status);
        failure
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnoses_provider_failures_without_mistaking_access_for_authentication() {
        for (status, body, title, command) in [
            (401, "invalid API key", "Authentication failed", "auth"),
            (
                403,
                r#"{"error":{"message":"MODEL_NOT_IN_PLAN"}}"#,
                "Access denied",
                "model",
            ),
            (
                402,
                "Insufficient Balance",
                "Provider quota exhausted",
                "model",
            ),
            (
                400,
                r#"{"error":{"code":"context_length_exceeded"}}"#,
                "Context limit reached",
                "compact",
            ),
            (
                404,
                r#"{"error":{"type":"model_not_found"}}"#,
                "Model unavailable",
                "model",
            ),
            (404, "<html>Not found</html>", "Resource not found", "model"),
            (504, "Timeout", "Request timed out", "model"),
            (
                503,
                r#"{"message":"Unavailable"}"#,
                "Provider error",
                "model",
            ),
        ] {
            let error = LlmError::http(status, body);
            let failure = Failure::describe(&error.into());
            assert_eq!(failure.status, Some(status));
            assert_eq!(failure.title, title);
            assert_eq!(failure.recovery_command().unwrap().0, command);
            assert!(!failure.reason.contains(['{', '<']));
        }
    }

    #[test]
    fn model_test_summary_has_one_cause_and_the_status() {
        let error = LlmError::http(404, "Model unavailable for this account.");
        let failure = Failure::describe(&error.into());
        assert_eq!(
            failure.test_summary(),
            "HTTP 404 · Model unavailable for this account."
        );
    }

    #[test]
    fn rate_limit_honours_the_providers_wait_time() {
        let error = LlmError::http_with(429, "", Some(2100));
        let failure = Failure::describe(&error.into());
        assert_eq!(failure.status, Some(429));
        assert!(failure.reason.contains("3s"));
    }

    #[test]
    fn recovery_actions_follow_the_cause_and_survive_reopening() {
        for (status, body, action) in [
            (400, "Unknown parameter", Some(Remedy::Edit)),
            (422, "Incorrect value", Some(Remedy::Edit)),
            (413, "Attachment too large", Some(Remedy::Edit)),
            (400, "Too many input tokens", Some(Remedy::Compact)),
            (403, "Incorrect API key", Some(Remedy::Access)),
            (403, "Model not in plan", Some(Remedy::Model)),
            (429, "", Some(Remedy::Model)),
            (503, "", Some(Remedy::Model)),
        ] {
            let error = LlmError::http_with(status, body, Some(5200));
            let live = Failure::describe(&error.into());
            assert_eq!(live.recovery, action);
            let mut stored = serde_json::to_value(&live).unwrap();
            stored["command"] = serde_json::json!(["quit", "Do not run"]);
            let reopened: Failure = serde_json::from_value(stored).unwrap();
            assert!(reopened.details.is_empty());
            assert_eq!(reopened.recovery_command(), live.recovery_command());
            if action == Some(Remedy::Compact) {
                assert!(reopened.hint.contains("/compact") && reopened.hint.contains("/new"));
            }
            if status == 429 {
                assert!(reopened.reason.contains("6s"));
            }
        }
    }

    #[test]
    fn provider_text_stays_readable_and_control_codes_do_not_reach_the_terminal() {
        for body in [
            r#"{"nested":null}"#,
            r#"{"error":{"message":"truncated"#,
            "<!doctype html>",
            "\x1b[31m服务暂停\n请稍后再试\x1b[0m",
        ] {
            let failure = Failure::describe(&LlmError::http(503, body).into());
            assert!(!failure.reason.contains(['{', '<', '\n', '\x1b']));
            if body.contains("服务") {
                assert!(failure.reason.contains("服务暂停 请稍后再试"));
            }
            assert_eq!(failure.details, body);
        }
    }
}
