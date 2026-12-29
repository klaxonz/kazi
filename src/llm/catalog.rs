//! Provider-reported model capabilities. No inference from model names.
use super::{LlmError, ProviderKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    #[serde(default)]
    pub levels: Vec<String>,
    pub context_tokens: Option<u64>,
    pub max_input_tokens: Option<u64>,
    pub max_output_tokens: Option<u32>,
    pub tools: Option<bool>,
    pub vision: Option<bool>,
}

impl ModelInfo {
    /// Best effort for already-local data only. A network refresh must
    /// validate every page with fetch() before replacing a cached catalog.
    pub fn parse_list(data: &Value) -> Vec<Self> {
        data["data"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| Self::parse(row).ok())
            .collect()
    }

    fn parse(row: &Value) -> Result<Self, LlmError> {
        let id = row["id"]
            .as_str()
            .filter(|id| !id.is_empty() && id.trim() == *id && !id.chars().any(char::is_control))
            .ok_or_else(|| invalid("missing or malformed model ID"))?;
        let limit = |keys: &[&str]| {
            keys.iter()
                .filter_map(|key| row.pointer(key))
                .find(|v| !v.is_null() && v.as_u64() != Some(0))
                .map(|value| {
                    value
                        .as_u64()
                        .ok_or_else(|| invalid("expected a numeric token limit"))
                })
                .transpose()
                .map(|n| n.filter(|n| *n > 0))
        };
        let context_tokens = limit(&[
            "/context_tokens",
            "/context_window",
            "/context_length",
            "/context_window_tokens",
            "/max_context_tokens",
            "/limits/context_tokens",
            "/top_provider/context_length",
        ])?;
        let max_input_tokens = limit(&[
            "/max_input_tokens",
            "/max_prompt_tokens",
            "/limits/max_input_tokens",
            "/top_provider/max_input_tokens",
        ])?;
        let max_output_tokens = limit(&[
            "/max_output_tokens",
            "/max_completion_tokens",
            "/limits/max_output_tokens",
            "/top_provider/max_completion_tokens",
        ])?
        .map(|n| u32::try_from(n).map_err(|_| invalid("max output tokens out of range")))
        .transpose()?;
        let flag = |keys: &[&str]| {
            keys.iter().find_map(|key| {
                let v = row.pointer(key)?;
                v.as_bool().or_else(|| v["supported"].as_bool())
            })
        };
        // A parameter or input mode named in a list is explicit evidence.
        // Absence is not an explicit "false".
        let lists = |keys: &[&str], name: &str| {
            keys.iter()
                .any(|path| {
                    row.pointer(path)
                        .and_then(Value::as_array)
                        .is_some_and(|items| items.iter().any(|v| v == name))
                })
                .then_some(true)
        };
        let tools = flag(&[
            "/tools",
            "/supports_tools",
            "/supports_tool_calls",
            "/supports_tool_calling",
            "/tool_calling",
            "/capabilities/tools",
            "/capabilities/tool_use",
            "/capabilities/tool_calling",
        ])
        .or_else(|| lists(&["/supported_parameters", "/capabilities"], "tools"));
        let vision = flag(&[
            "/vision",
            "/supports_vision",
            "/supports_image_input",
            "/image_input",
            "/capabilities/vision",
            "/capabilities/image_input",
        ])
        .or_else(|| {
            lists(
                &["/input_modalities", "/architecture/input_modalities"],
                "image",
            )
        })
        .or_else(|| lists(&["/capabilities"], "vision"));
        let mut levels = Vec::new();
        let mut add = |s: &str| {
            if !s.is_empty()
                && s.len() <= 64
                && s.chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
                && !levels.iter().any(|v| v == s)
            {
                levels.push(s.to_owned());
            }
        };
        for field in [
            "/reasoning_levels",
            "/reasoning_efforts",
            "/supported_reasoning_levels",
            "/supported_reasoning_efforts",
            "/reasoning/supported_efforts",
            "/capabilities/reasoning_levels",
        ] {
            if let Some(values) = row.pointer(field).and_then(Value::as_array) {
                for value in values {
                    if value.get("supported") == Some(&Value::Bool(false)) {
                        continue;
                    }
                    if let Some(s) = value.as_str().or_else(|| value["effort"].as_str()) {
                        add(s);
                    }
                }
            }
        }
        let native = &row["capabilities"]["effort"];
        if native["supported"] != false {
            if let Some(entries) = native.as_object() {
                let mut supported = entries
                    .iter()
                    .filter(|(_, v)| v["supported"] == true)
                    .map(|(k, _)| k.as_str())
                    .collect::<Vec<_>>();
                // Capability flags form an unordered map. Keep array order above.
                let order = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];
                supported.sort_by_key(|s| order.iter().position(|v| v == s).unwrap_or(order.len()));
                for level in supported {
                    add(level);
                }
            }
        }
        Ok(Self {
            id: id.to_owned(),
            levels,
            context_tokens,
            max_input_tokens,
            max_output_tokens,
            tools,
            vision,
        })
    }
}

fn invalid(reason: &str) -> LlmError {
    LlmError::Format(format!("invalid model list: {reason}"))
}

fn incomplete(reason: &str) -> LlmError {
    LlmError::Format(format!("incomplete model list: {reason}"))
}

/// A single, disposable candidate catalog for the whole refresh. Never expose
/// a prefix to callers, including when the last page fails to decode.
#[derive(Default)]
struct Catalog {
    models: Vec<ModelInfo>,
    positions: HashMap<String, usize>,
    total: Option<u64>,
    seen: HashSet<String>,
}

impl Catalog {
    fn page(&mut self, body: &Value, secret: Option<&str>) -> Result<Option<String>, LlmError> {
        let Some(rows) = body["data"].as_array() else {
            return Err(invalid("expected a data array"));
        };
        if body
            .get("error")
            .is_some_and(|e| !e.is_null() && e != false)
            || body["object"] == "error"
            || body["type"] == "error"
            || body["success"] == false
        {
            return Err(invalid("provider returned an error envelope"));
        }
        let has_more = body
            .get("has_more")
            .map(|more| {
                more.as_bool()
                    .ok_or_else(|| invalid("has_more must be boolean"))
            })
            .transpose()?;
        for key in ["/total", "/total_count", "/pagination/total", "/meta/total"] {
            if let Some(value) = body.pointer(key).filter(|v| !v.is_null()) {
                let n = value
                    .as_u64()
                    .ok_or_else(|| invalid("expected a numeric total"))?;
                if self.total.replace(n).is_some_and(|prev| prev != n) {
                    return Err(incomplete("total changed during pagination"));
                }
            }
        }
        // Never send provider credentials to a server-supplied continuation
        // URL. Only the documented same-endpoint cursor scheme is supported.
        for path in [
            "/next",
            "/next_url",
            "/next_page",
            "/next_cursor",
            "/next_page_token",
            "/nextPageToken",
            "/links/next",
            "/pagination/next",
            "/pagination/next_cursor",
            "/pagination/next_page",
            "/pagination/next_page_token",
            "/pagination/has_next",
            "/meta/next_page",
            "/has_next",
            "/has_next_page",
            "/pagination/has_more",
            "/meta/next_cursor",
            "/meta/has_more",
            "/hasMore",
            "/truncated",
            "/partial",
        ] {
            if body
                .pointer(path)
                .is_some_and(|v| !v.is_null() && v != false && v != "")
            {
                return Err(incomplete("unsupported pagination or truncated response"));
            }
        }
        if body["complete"] == false
            || (has_more.is_none() && !body["last_id"].is_null())
            || [
                "/total_pages",
                "/pagination/total_pages",
                "/meta/total_pages",
            ]
            .iter()
            .any(|key| {
                body.pointer(key)
                    .is_some_and(|v| !v.is_null() && v.as_u64() != Some(1))
            })
        {
            return Err(incomplete("missing final page marker"));
        }
        if !self.seen.is_empty() && (has_more.is_none() || rows.is_empty()) {
            return Err(incomplete("missing final page"));
        }
        for row in rows {
            let info = ModelInfo::parse(row)?;
            if let Some(key) = secret.filter(|s| !s.is_empty()) {
                let echoed = |s: &str| s == key || (key.len() >= 8 && s.contains(key));
                if echoed(&info.id) || info.levels.iter().any(|level| echoed(level)) {
                    return Err(invalid("unexpected credential in model metadata"));
                }
            }
            if let Some(&index) = self.positions.get(&info.id) {
                let existing = &mut self.models[index];
                existing.context_tokens = existing.context_tokens.or(info.context_tokens);
                existing.max_input_tokens = existing.max_input_tokens.or(info.max_input_tokens);
                existing.max_output_tokens = existing.max_output_tokens.or(info.max_output_tokens);
                existing.tools = existing.tools.or(info.tools);
                existing.vision = existing.vision.or(info.vision);
                for level in info.levels {
                    if !existing.levels.contains(&level) {
                        existing.levels.push(level);
                    }
                }
            } else {
                self.positions.insert(info.id.clone(), self.models.len());
                self.models.push(info);
            }
        }
        if !body["last_id"].is_null() && rows.last().is_none_or(|row| row["id"] != body["last_id"])
        {
            return Err(incomplete("inconsistent last_id"));
        }
        if has_more == Some(true) {
            let cursor = body["last_id"]
                .as_str()
                .ok_or_else(|| incomplete("missing last_id"))?;
            if !self.seen.insert(cursor.to_owned()) {
                return Err(incomplete("repeated cursor"));
            }
            return Ok(Some(cursor.to_owned()));
        }
        if self.total.is_some_and(|n| n != self.models.len() as u64) {
            return Err(incomplete("model count does not match total"));
        }
        Ok(None)
    }
}

fn network(error: reqwest::Error) -> LlmError {
    LlmError::Network(error.without_url())
}

pub(super) async fn fetch(
    base: &str,
    secret: Option<&str>,
    kind: ProviderKind,
) -> Result<Vec<ModelInfo>, LlmError> {
    let anthropic = kind == ProviderKind::Anthropic;
    let path = if anthropic { "/v1/models" } else { "/models" };
    let url = format!("{base}{path}");
    // Disable redirects for discovery, including redirects with x-api-key.
    let http = reqwest::Client::builder()
        .user_agent(concat!("kazi/", env!("CARGO_PKG_VERSION")))
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(network)?;
    let mut catalog = Catalog::default();
    let mut cursor: Option<String> = None;
    for _ in 0..100 {
        let mut req = http.get(&url);
        if anthropic {
            req = req.header("anthropic-version", super::anthropic::API_VERSION);
        }
        if let Some(key) = secret.filter(|key| !key.is_empty()) {
            req = if anthropic {
                req.header("x-api-key", key)
            } else {
                req.bearer_auth(key)
            };
        }
        if let Some(last) = cursor.as_deref() {
            req = req.query(&[(if anthropic { "after_id" } else { "after" }, last)]);
        }
        let response = req.send().await.map_err(network)?;
        let status = response.status();
        if !status.is_success() {
            // Proxy bodies can include the request headers, key or signed URL.
            return Err(LlmError::http_with(
                status.as_u16(),
                "model discovery failed",
                super::retry_after_ms(&response),
            ));
        }
        if status == reqwest::StatusCode::PARTIAL_CONTENT
            || response
                .headers()
                .contains_key(reqwest::header::CONTENT_RANGE)
            || response
                .headers()
                .get_all(reqwest::header::LINK)
                .iter()
                .any(|value| {
                    value
                        .to_str()
                        .is_ok_and(|value| value.to_ascii_lowercase().contains("next"))
                })
        {
            return Err(incomplete("partial HTTP response"));
        }
        let body = response.json::<Value>().await.map_err(|e| {
            if e.is_decode() {
                invalid("expected JSON")
            } else {
                network(e)
            }
        })?;
        cursor = catalog.page(&body, secret)?;
        if cursor.is_none() {
            return Ok(catalog.models);
        }
    }
    Err(incomplete("page limit reached"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn complete_catalog_combines_explicit_capabilities_by_full_id() {
        let mut catalog = Catalog::default();
        catalog.page(&json!({"data":[
            {"id":"one/model","context_length":90000,"max_input_tokens":81920,
                "top_provider":{"max_completion_tokens":8192},
                "architecture":{"input_modalities":["text","image"]},"supported_parameters":["tools"]},
            {"id":"two/model","capabilities":{"image_input":{"supported":false},"tool_use":{"supported":true}}},
            {"id":"one/model","reasoning_levels":["low","high"]},
            {"id":"model","tools":false,"vision":true},
            {"id":"unknown","max_output_tokens":null,"supported_parameters":[]}
        ]}),None).unwrap();
        let rows = catalog.models;
        assert_eq!(rows.len(), 4);
        assert_eq!(
            rows[0],
            ModelInfo {
                id: "one/model".into(),
                context_tokens: Some(90000),
                max_input_tokens: Some(81920),
                max_output_tokens: Some(8192),
                levels: vec!["low".into(), "high".into()],
                vision: Some(true),
                tools: Some(true)
            }
        );
        assert_eq!((rows[1].tools, rows[1].vision), (Some(true), Some(false)));
        assert_eq!((rows[2].tools, rows[2].vision), (Some(false), Some(true)));
        assert_eq!(
            rows[3],
            ModelInfo {
                id: "unknown".into(),
                ..Default::default()
            }
        );
        let cached = serde_json::to_vec(&rows).unwrap();
        assert_eq!(
            serde_json::from_slice::<Vec<ModelInfo>>(&cached).unwrap(),
            rows
        );
    }

    #[test]
    fn malformed_or_partial_catalog_cannot_masquerade_as_empty() {
        let mut empty = Catalog::default();
        assert_eq!(
            empty
                .page(&json!({"data":[],"has_more":false,"last_id":null}), None)
                .unwrap(),
            None
        );
        assert!(empty.models.is_empty());
        for body in [
            json!({}),
            json!({"data":{}}),
            json!({"data":[{"id":"valid"},{}]}),
            json!({"data":[{"id":" "}]}),
            json!({"data":[{"id":"a\nb"}]}),
            json!({"data":[],"error":{"message":"sensitive"}}),
            json!({"data":[],"has_more":true}),
            json!({"data":[],"has_more":0}),
            json!({"data":[{"id":"one"}],"has_more":true,"last_id":"wrong"}),
            json!({"data":[],"total":1}),
            json!({"data":[],"next_page":"abc"}),
            json!({"data":[],"links":{"next":"https://example.com/other"}}),
            json!({"data":[{"id":"fake-sample-secret"}]}),
            json!({"data":[{"id":"a","context_length":"many"}]}),
            json!({"data":[{"id":"a"}],"pagination":{"total_pages":2}}),
            json!({"data":[{"id":"a"}],"has_more":false,"last_id":"b"}),
        ] {
            let error = Catalog::default()
                .page(&body, Some("sample-secret"))
                .unwrap_err();
            assert!(matches!(error, LlmError::Format(_)));
            assert!(!error.to_string().contains("sample-secret"));
        }
        let page = json!({"data":[{"id":"one"}],"has_more":true,"last_id":"one"});
        for last in [
            page.clone(),
            json!({"data":[],"has_more":false}),
            json!({"data":[{"id":"two"}]}),
        ] {
            let mut catalog = Catalog::default();
            assert_eq!(catalog.page(&page, None).unwrap().as_deref(), Some("one"));
            assert!(catalog.page(&last, None).is_err());
        }
    }

    /// An actual provider request catches wrong paths, cursor names and
    /// credentials missing on page two; no external services are contacted.
    async fn served(
        kind: ProviderKind,
        pages: Vec<(u16, Value)>,
    ) -> (Result<Vec<ModelInfo>, LlmError>, Vec<String>) {
        use crate::llm::{build_provider, ProviderSettings};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for (status, page) in pages {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut req = String::new();
                let mut reader = BufReader::new(&mut sock);
                while reader.read_line(&mut req).await.unwrap() != 0 && !req.ends_with("\r\n\r\n") {
                }
                requests.push(req);
                let body = page.to_string();
                let raw=format!("HTTP/1.1 {status} status\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len());
                sock.write_all(raw.as_bytes()).await.unwrap();
            }
            requests
        });
        let provider = build_provider(&ProviderSettings {
            kind,
            model: "current".into(),
            base_url: Some(url),
            api_key: Some("sample-secret".into()),
            tuning: Default::default(),
        })
        .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(8), async move {
            (provider.model_info().await, server.await.unwrap())
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn model_info_fetches_all_pages_on_the_same_endpoint() {
        for (kind, path, cursor, auth) in [
            (
                ProviderKind::OpenAiCompat,
                "/models",
                "after",
                "authorization: bearer sample-secret",
            ),
            (
                ProviderKind::Anthropic,
                "/v1/models",
                "after_id",
                "x-api-key: sample-secret",
            ),
        ] {
            let (result,requests)=served(kind,vec![
                (200,json!({"data":[{"id":"group/A+1","context_window":10000}],"has_more":true,"last_id":"group/A+1"})),
                (200,json!({"data":[{"id":"group/A+1","vision":true},{"id":"group/B","tools":false}],"has_more":false,"last_id":"group/B"})),
            ]).await;
            let rows = result.unwrap();
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0].context_tokens, Some(10000));
            assert_eq!(rows[0].vision, Some(true));
            assert_eq!(rows[1].tools, Some(false));
            assert!(requests[0].starts_with(&format!("GET {path} HTTP")));
            assert!(requests[1].starts_with(&format!("GET {path}?{cursor}=group%2FA%2B1 HTTP")));
            assert!(requests.iter().all(|req| req.to_lowercase().contains(auth)));
        }
    }

    #[tokio::test]
    async fn later_page_errors_never_return_a_partial_catalog_or_echo_credentials() {
        for status in [401, 403, 429, 500] {
            let (result, _) = served(
                ProviderKind::Anthropic,
                vec![
                    (
                        200,
                        json!({"data":[{"id":"a"}],"has_more":true,"last_id":"a"}),
                    ),
                    (
                        status,
                        json!({"error":{"message":"x-api-key: sample-secret"}}),
                    ),
                ],
            )
            .await;
            let err = result.unwrap_err();
            assert!(!format!("{err:?}").contains("sample-secret"));
            if status == 401 || status == 403 {
                assert!(matches!(err, LlmError::Auth(_)));
            }
        }
    }

    #[test]
    fn exact_levels_preserve_order_and_do_not_infer_from_boolean_support() {
        let rows = ModelInfo::parse_list(&json!({"data":[
            {"id":"a/b","reasoning_levels":["none","low","high","max"],
             "supported_reasoning_levels":[{"effort":"low"},{"effort":"max"}],"max_output_tokens":98304},
            {"id":"b","reasoning":true},
            {"id":"c","supported_reasoning_levels":[{"effort":"peak"}, {"effort":"tiny"}, {"effort":"absent","supported":false}, {"effort":"bad\nvalue"}]},
            {"id":"d","capabilities":{"effort":{"supported":true,"low":{"supported":true},"high":{"supported":true},"max":{"supported":false}}}}
        ]}));
        assert_eq!(rows[0].levels, ["none", "low", "high", "max"]);
        assert_eq!(rows[0].max_output_tokens, Some(98304));
        assert!(rows[1].levels.is_empty());
        assert_eq!(rows[2].levels, ["peak", "tiny"]);
        assert_eq!(rows[3].levels, ["low", "high"]);
    }
}
