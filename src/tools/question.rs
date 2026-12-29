//! Interactive decisions are registered only for a live TUI. The tool never
//! changes execution permissions, even when the user accepts a recommendation.
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};

use super::{Tool, ToolCtx, ToolError};

const MAX_QUESTIONS: usize = 8;
const MAX_OPTIONS: usize = 12;

#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Kind {
    #[default]
    Single,
    Multiple,
    Text,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Choice {
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub recommended: bool,
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Question {
    pub question: String,
    #[serde(default, rename = "type")]
    pub kind: Kind,
    #[serde(default)]
    pub options: Vec<Choice>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Form {
    questions: Vec<Question>,
}

pub(crate) struct Request {
    pub questions: Vec<Question>,
    pub reply: oneshot::Sender<Option<String>>,
}

impl Request {
    pub(crate) fn closed(&self) -> bool {
        self.reply.is_closed()
    }
}

pub(crate) struct AskUser(pub mpsc::UnboundedSender<Request>);

impl AskUser {
    async fn ask(&self, args: &Value) -> Result<String, ToolError> {
        let form: Form = serde_json::from_value(args.clone())
            .map_err(|e| ToolError::new(format!("Invalid ask_user arguments: {e}")))?;
        if !(1..=MAX_QUESTIONS).contains(&form.questions.len()) {
            return Err(ToolError::new(format!(
                "Provide 1 to {MAX_QUESTIONS} questions."
            )));
        }
        for (i, q) in form.questions.iter().enumerate() {
            let invalid = |why: &str| ToolError::new(format!("Question {}: {why}", i + 1));
            if q.question.trim().is_empty() {
                return Err(invalid("missing question"));
            }
            match q.kind {
                Kind::Text if !q.options.is_empty() => {
                    return Err(invalid("text questions cannot have options"))
                }
                Kind::Single | Kind::Multiple if !(1..=MAX_OPTIONS).contains(&q.options.len()) => {
                    return Err(invalid("select questions need 1 to 12 options"));
                }
                _ => {}
            }
            for (i, option) in q.options.iter().enumerate() {
                if option.label.trim().is_empty()
                    || q.options[..i]
                        .iter()
                        .any(|prev| prev.label.trim() == option.label.trim())
                {
                    return Err(invalid("each option needs a unique, non-empty label"));
                }
            }
        }
        let (reply, rx) = oneshot::channel();
        let closed =
            || ToolError::new("Question closed without an answer. No option was selected.");
        self.0
            .send(Request {
                questions: form.questions,
                reply,
            })
            .map_err(|_| closed())?;
        rx.await.map_err(|_|closed())?.ok_or_else(||ToolError::new(
            "Cancelled by user. No answer was submitted. Do not assume a recommendation or proceed with steps that require an answer."
        ))
    }
}

#[async_trait]
impl Tool for AskUser {
    fn name(&self) -> &str {
        "ask_user"
    }
    fn description(&self) -> &str {
        "Ask only for a missing decision that changes the implementation. Batch related questions. Send this tool alone before dependent work. Include concrete choices and explain recommendations. Preserve selected answers and conditions in the plan. Cancellation and recommendations are not answers. A decision does not grant tool permissions."
    }
    fn parameters(&self) -> Value {
        json!({
            "type":"object","additionalProperties":false,
            "required":["questions"],
            "properties":{"questions":{
                "type":"array","minItems":1,"maxItems":MAX_QUESTIONS,
                "items":{"type":"object","additionalProperties":false,
                    "required":["question"],
                    "properties":{
                        "question":{"type":"string","minLength":1},
                        "type":{"type":"string","enum":["single","multiple","text"],"default":"single"},
                        "options":{"type":"array","maxItems":MAX_OPTIONS,
                            "description":"Required for single or multiple. Omit for text. Other answers and conditions are built in.",
                            "items":{"type":"object","additionalProperties":false,
                                "required":["label"],
                                "properties":{
                                    "label":{"type":"string","minLength":1},
                                    "description":{"type":"string"},
                                    "recommended":{"type":"boolean"},
                                    "reason":{"type":"string","description":"Why this choice is recommended, in the user's language."}
                                }
                            }
                        }
                    }
                }
            }}
        })
    }

    async fn run(&self, args: &Value, _: &ToolCtx) -> Result<String, ToolError> {
        self.ask(args).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn invalid_clarifications_never_open_empty_or_ambiguous_forms() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let tool = AskUser(tx);
        for input in [
            json!({"questions":[]}),
            json!({"questions":[{"question":"  ","type":"text"}]}),
            json!({"questions":[{"question":"Which?","type":"multiple","options":[]}]}),
            json!({"questions":[{"question":"Which?","options":[{"label":"One"},{"label":" One "}]}]}),
            json!({"questions":[{"question":"Which?","type":"text","options":[{"label":"One"}]}]}),
            json!({"questions":[{"question":"Which?","type":"bad"}]}),
        ] {
            assert!(tool.ask(&input).await.is_err());
            assert!(rx.try_recv().is_err());
        }
    }
}
