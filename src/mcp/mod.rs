//! MCP (Model Context Protocol) client: two transports, one session trait.
//!
//! - **stdio** (`client.rs`): subprocess pipes, hand-rolled JSON-RPC 2.0 over
//!   newline-delimited messages — the subset every MCP stdio server speaks.
//! - **streamable HTTP** (`http.rs`): remote servers; POST per message,
//!   plain-JSON or SSE responses, `Mcp-Session-Id` + Bearer auth.
//!
//! Each configured server is discovered independently and bounded
//! ([`MCP_DISCOVERY_CONCURRENCY`] at a time). `lifecycle.rs` owns the health
//! and catalog state: it reconnects one server without touching the others,
//! refreshes on `notifications/*/list_changed`, and keeps the last good
//! catalog when a refresh fails. The CLI reports startup failures and skips
//! tools from servers that failed to initialize.

pub mod bridge;
pub mod client;
pub mod http;
pub mod lifecycle;
pub mod resources;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;

use crate::tools::Tool;

pub use bridge::McpTool;
pub use client::{McpClient, McpError, ToolCallOut};
pub use http::HttpMcpSession;
pub use lifecycle::{Health, McpLifecycle, ServerSnapshot, MCP_DISCOVERY_CONCURRENCY};

/// Per-call ceiling for `tools/call` (server-side work can be slow).
pub const MCP_CALL_TIMEOUT_SECS: u64 = 60;

/// One resource a server advertises (a file, a database row, a document).
#[derive(Debug, Clone)]
pub struct ResourceInfo {
    pub uri: String,
    pub name: String,
    pub description: String,
    pub mime_type: Option<String>,
}

/// One prompt template a server advertises.
#[derive(Debug, Clone)]
pub struct PromptInfo {
    pub name: String,
    pub description: String,
    /// Declared argument names (the model fills them when calling).
    pub arguments: Vec<String>,
}

/// Which capability a server just announced as changed
/// (`notifications/{tools,resources,prompts}/list_changed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapabilityKind {
    Tools,
    Resources,
    Prompts,
}

impl CapabilityKind {
    /// The notification method this kind corresponds to, if any.
    pub fn from_method(method: &str) -> Option<Self> {
        match method {
            "notifications/tools/list_changed" => Some(Self::Tools),
            "notifications/resources/list_changed" => Some(Self::Resources),
            "notifications/prompts/list_changed" => Some(Self::Prompts),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Tools => "tools",
            Self::Resources => "resources",
            Self::Prompts => "prompts",
        }
    }
}

/// One queued capability announcement, tagged with the server it came from
/// (a session only sees the method, never its own nickname).
#[derive(Debug, Clone)]
pub struct CapabilityChange {
    pub server: String,
    pub kind: CapabilityKind,
}

pub type CapabilitySender = tokio::sync::mpsc::UnboundedSender<CapabilityChange>;
pub type CapabilityReceiver = tokio::sync::mpsc::UnboundedReceiver<CapabilityChange>;

/// Called by a transport when its server announces a capability change.
pub type ChangeHook = Arc<dyn Fn(CapabilityKind) + Send + Sync>;

/// Render a `prompts/get` result as readable text for the model.
pub(crate) fn render_prompt(result: &Value) -> String {
    let mut out = String::new();
    if let Some(d) = result["description"].as_str().filter(|d| !d.is_empty()) {
        out.push_str(d);
        out.push('\n');
    }
    if let Some(messages) = result["messages"].as_array() {
        for m in messages {
            let role = m["role"].as_str().unwrap_or("user");
            let content = &m["content"];
            let text = content["text"]
                .as_str()
                .or_else(|| content.as_str())
                .unwrap_or("");
            out.push_str(&format!("[{role}] {text}\n"));
        }
    }
    out.trim_end().to_string()
}

/// Read-only view of the sessions, used by `mcp_resources` / `mcp_prompts`.
/// [`McpLifecycle`] implements it over its live per-server state, so a
/// reconnect or a catalog refresh is visible to those tools without rebuilding
/// them.
pub trait McpCatalog: Send + Sync {
    fn names(&self) -> Vec<String>;
    fn session(&self, server: &str) -> Option<Arc<dyn McpSession>>;
}

/// A fixed set of sessions, so resources and prompts can be addressed by
/// nickname after the tools were bridged.
pub struct McpRegistry {
    pub servers: Vec<(String, Arc<dyn McpSession>)>,
}

impl McpRegistry {
    pub fn names(&self) -> Vec<&str> {
        self.servers.iter().map(|(n, _)| n.as_str()).collect()
    }

    pub fn session(&self, server: &str) -> Option<&Arc<dyn McpSession>> {
        self.servers
            .iter()
            .find(|(n, _)| n == server)
            .map(|(_, s)| s)
    }
}

impl McpCatalog for McpRegistry {
    fn names(&self) -> Vec<String> {
        self.servers.iter().map(|(nick, _)| nick.clone()).collect()
    }

    fn session(&self, server: &str) -> Option<Arc<dyn McpSession>> {
        McpRegistry::session(self, server).cloned()
    }
}

/// One established MCP session, regardless of transport. stdio (subprocess
/// pipes) and Streamable HTTP (remote servers) both implement this — the
/// tool bridge and the loader only see these five calls.
#[async_trait]
pub trait McpSession: Send + Sync {
    async fn initialize(&self) -> Result<(), McpError>;
    async fn list_tools(&self) -> Result<Vec<(String, String, Value)>, McpError>;
    async fn call_tool(&self, name: &str, arguments: Value) -> Result<ToolCallOut, McpError>;

    /// Resource support is optional per spec: a server that answers
    /// `resources/*` with "method not found" simply gets this default, and the
    /// tool says so instead of failing the whole session.
    async fn list_resources(&self) -> Result<Vec<ResourceInfo>, McpError> {
        Err(McpError::Protocol(
            "this MCP server exposes no resources".to_string(),
        ))
    }

    async fn read_resource(&self, _uri: &str) -> Result<String, McpError> {
        Err(McpError::Protocol(
            "this MCP server exposes no resources".to_string(),
        ))
    }

    /// Prompt templates, same optionality as resources.
    async fn list_prompts(&self) -> Result<Vec<PromptInfo>, McpError> {
        Err(McpError::Protocol(
            "this MCP server exposes no prompts".to_string(),
        ))
    }

    async fn get_prompt(&self, _name: &str, _arguments: Value) -> Result<String, McpError> {
        Err(McpError::Protocol(
            "this MCP server exposes no prompts".to_string(),
        ))
    }
}

#[async_trait]
impl McpSession for McpClient {
    async fn initialize(&self) -> Result<(), McpError> {
        McpClient::initialize(self).await
    }
    async fn list_tools(&self) -> Result<Vec<(String, String, Value)>, McpError> {
        McpClient::list_tools(self).await
    }
    async fn call_tool(&self, name: &str, arguments: Value) -> Result<ToolCallOut, McpError> {
        McpClient::call_tool(self, name, arguments).await
    }
    async fn list_resources(&self) -> Result<Vec<ResourceInfo>, McpError> {
        McpClient::list_resources(self).await
    }
    async fn read_resource(&self, uri: &str) -> Result<String, McpError> {
        McpClient::read_resource(self, uri).await
    }
    async fn list_prompts(&self) -> Result<Vec<PromptInfo>, McpError> {
        McpClient::list_prompts(self).await
    }
    async fn get_prompt(&self, name: &str, arguments: Value) -> Result<String, McpError> {
        McpClient::get_prompt(self, name, arguments).await
    }
}

/// Discover configured MCP servers and report failures to stderr. The
/// lifecycle keeps the sessions (and their subprocesses) alive for as long as
/// the returned tools live.
pub async fn load_mcp_tools(
    cfg: &crate::config::McpCfg,
    call_timeout: Duration,
) -> Vec<Arc<dyn Tool>> {
    let lifecycle = McpLifecycle::new(cfg.clone(), call_timeout);
    lifecycle
        .connect_all_with_progress(|state| {
            if let Some(error) = &state.last_error {
                eprintln!(
                    "[mcp] server {:?} {}: {error}",
                    state.nick,
                    state.health.label()
                );
            }
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{AutoApprover, Tool, ToolCtx};
    use serde_json::json;
    use std::sync::Arc;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    /// Minimal MCP echo server over a duplex stream (in-process, no exec).
    /// Plus a `slow`/`fast` pair that proves concurrent requests are routed
    /// by id, not by reply order: `slow` defers, `fast` replies immediately,
    /// and only then does the deferred one go out.
    async fn echo_server(stream: tokio::io::DuplexStream) {
        let (read, mut write) = tokio::io::split(stream);
        let mut lines = BufReader::new(read).lines();
        let mut deferred: Option<serde_json::Value> = None;
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            let mut replies: Vec<serde_json::Value> = Vec::new();
            let reply = match v["method"].as_str() {
                Some("initialize") => json!({
                    "jsonrpc": "2.0", "id": v["id"].clone(),
                    "result": {
                        "protocolVersion": "2025-06-18",
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": "echo", "version": "0.0.1"}
                    }
                }),
                Some("tools/list") => json!({
                    "jsonrpc": "2.0", "id": v["id"].clone(),
                    "result": {"tools": [
                        {"name": "echo", "description": "Echo a message", "inputSchema": {"type": "object", "properties": {}}},
                        {"name": "fail", "description": "Always errors", "inputSchema": {"type": "object", "properties": {}}},
                        {"name": "hang", "description": "Never replies", "inputSchema": {"type": "object", "properties": {}}}
                    ]}
                }),
                Some("resources/list") => json!({
                    "jsonrpc": "2.0", "id": v["id"].clone(),
                    "result": {"resources": [{
                        "uri": "file:///README.md",
                        "name": "readme",
                        "description": "the project readme",
                        "mimeType": "text/markdown"
                    }]}
                }),
                Some("resources/read") => json!({
                    "jsonrpc": "2.0", "id": v["id"].clone(),
                    "result": {"contents": [{
                        "uri": v["params"]["uri"].clone(),
                        "mimeType": "text/markdown",
                        "text": "# readme body"
                    }]}
                }),
                Some("prompts/list") => json!({
                    "jsonrpc": "2.0", "id": v["id"].clone(),
                    "result": {"prompts": [{
                        "name": "summarize",
                        "description": "Summarize a file",
                        "arguments": [{"name": "path", "required": true}]
                    }]}
                }),
                Some("prompts/get") => json!({
                    "jsonrpc": "2.0", "id": v["id"].clone(),
                    "result": {
                        "description": "Summarize a file",
                        "messages": [{
                            "role": "user",
                            "content": {"type": "text", "text": format!(
                                "summarize {}",
                                v["params"]["arguments"]["path"].as_str().unwrap_or("?")
                            )}
                        }]
                    }
                }),
                Some("tools/call") => match v["params"]["name"].as_str() {
                    Some("echo") => json!({
                        "jsonrpc": "2.0", "id": v["id"].clone(),
                        "result": {"content": [{"type": "text", "text": format!("echo:{}", v["params"]["arguments"]["msg"].as_str().unwrap_or("?"))}]}
                    }),
                    Some("fail") => json!({
                        "jsonrpc": "2.0", "id": v["id"].clone(),
                        "result": {"content": [{"type": "text", "text": "boom"}], "isError": true}
                    }),
                    // deferred: answered after the NEXT call arrives
                    Some("slow") => {
                        deferred = Some(json!({
                            "jsonrpc": "2.0", "id": v["id"].clone(),
                            "result": {"content": [{"type": "text", "text": "echo:deferred"}]}
                        }));
                        continue;
                    }
                    Some("fast") => {
                        if let Some(d) = deferred.take() {
                            replies.push(d);
                        }
                        json!({
                            "jsonrpc": "2.0", "id": v["id"].clone(),
                            "result": {"content": [{"type": "text", "text": "echo:immediate"}]}
                        })
                    }
                    _ => continue, // "hang": no reply ever
                },
                Some("ping") => json!({"jsonrpc": "2.0", "id": v["id"].clone(), "result": {}}),
                _ => continue,
            };
            replies.push(reply);
            for r in replies {
                write.write_all(r.to_string().as_bytes()).await.unwrap();
                write.write_all(b"\n").await.unwrap();
                write.flush().await.unwrap();
            }
        }
    }

    fn connect() -> Arc<McpClient> {
        let (client_side, server_side) = tokio::io::duplex(8192);
        let (cr, cw) = tokio::io::split(client_side);
        let client = McpClient::over(cr, cw, Duration::from_millis(500));
        tokio::spawn(echo_server(server_side));
        client
    }

    fn tool_ctx() -> ToolCtx {
        // the production constructor: a new ToolCtx field never breaks these
        crate::tools::tool_ctx(
            &crate::config::ToolsCfg::default(),
            &std::env::temp_dir(),
            Arc::new(AutoApprover),
            crate::tools::PermissionMode::ReadOnly,
        )
    }

    #[tokio::test]
    async fn resources_and_prompts_round_trip() {
        let client = connect();
        client.initialize().await.unwrap();
        let resources = client.list_resources().await.expect("resources/list");
        assert_eq!(resources[0].uri, "file:///README.md");
        assert_eq!(resources[0].mime_type.as_deref(), Some("text/markdown"));
        let body = client
            .read_resource("file:///README.md")
            .await
            .expect("resources/read");
        assert_eq!(body, "# readme body");

        let prompts = client.list_prompts().await.expect("prompts/list");
        assert_eq!(prompts[0].name, "summarize");
        assert_eq!(prompts[0].arguments, vec!["path".to_string()]);
        let rendered = client
            .get_prompt("summarize", json!({"path": "src/main.rs"}))
            .await
            .expect("prompts/get");
        assert!(rendered.contains("summarize src/main.rs"), "{rendered}");
        assert!(rendered.contains("[user]"), "{rendered}");
    }

    #[tokio::test]
    async fn servers_without_support_say_so() {
        // the default trait methods: a server that never implements resources
        // must not look like an empty list
        struct ToolsOnly;
        #[async_trait]
        impl McpSession for ToolsOnly {
            async fn initialize(&self) -> Result<(), McpError> {
                Ok(())
            }
            async fn list_tools(&self) -> Result<Vec<(String, String, Value)>, McpError> {
                Ok(vec![])
            }
            async fn call_tool(&self, _n: &str, _a: Value) -> Result<ToolCallOut, McpError> {
                Err(McpError::Protocol("none".into()))
            }
        }
        let session: Arc<dyn McpSession> = Arc::new(ToolsOnly);
        let err = session.list_resources().await.unwrap_err();
        assert!(err.to_string().contains("no resources"), "{err}");
        let err = session.list_prompts().await.unwrap_err();
        assert!(err.to_string().contains("no prompts"), "{err}");
    }

    #[tokio::test]
    async fn resource_and_prompt_tools_address_servers_by_nick() {
        let client = connect();
        client.initialize().await.unwrap();
        let registry = Arc::new(McpRegistry {
            servers: vec![("echo".to_string(), client)],
        });
        let ctx = tool_ctx();

        let resources = resources::McpResources {
            catalog: registry.clone(),
        };
        let listing = resources
            .run(&json!({"server": "echo"}), &ctx)
            .await
            .unwrap();
        assert!(listing.contains("file:///README.md"), "{listing}");
        assert!(listing.contains("the project readme"), "{listing}");
        let body = resources
            .run(&json!({"server": "echo", "uri": "file:///README.md"}), &ctx)
            .await
            .unwrap();
        assert_eq!(body, "# readme body");

        let prompts = resources::McpPrompts {
            catalog: registry.clone(),
        };
        let listing = prompts.run(&json!({"server": "echo"}), &ctx).await.unwrap();
        assert!(listing.contains("summarize (path)"), "{listing}");
        let rendered = prompts
            .run(
                &json!({"server": "echo", "name": "summarize", "arguments": {"path": "a.rs"}}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(rendered.contains("summarize a.rs"), "{rendered}");

        // an unknown nickname lists what is configured instead of guessing
        let err = prompts
            .run(&json!({"server": "nope"}), &ctx)
            .await
            .unwrap_err();
        assert!(err.0.contains("configured: echo"), "{}", err.0);
    }

    #[tokio::test]
    async fn stdio_notification_fires_the_change_hook() {
        // a server that announces `tools/list_changed` right after the
        // handshake must reach the lifecycle through the transport hook
        let (client_side, server_side) = tokio::io::duplex(8192);
        let (cr, cw) = tokio::io::split(client_side);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let hook: ChangeHook = Arc::new(move |kind| {
            let _ = tx.send(kind);
        });
        let client = McpClient::over_watched(cr, cw, Duration::from_millis(500), Some(hook));
        tokio::spawn(async move {
            let (read, mut write) = tokio::io::split(server_side);
            let mut lines = BufReader::new(read).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
                    continue;
                };
                if v["method"] == "initialize" {
                    let reply = json!({
                        "jsonrpc": "2.0", "id": v["id"].clone(),
                        "result": {
                            "protocolVersion": "2025-06-18",
                            "capabilities": {"tools": {"listChanged": true}},
                            "serverInfo": {"name": "notifier", "version": "0"}
                        }
                    });
                    write.write_all(reply.to_string().as_bytes()).await.unwrap();
                    write.write_all(b"\n").await.unwrap();
                    let note = json!({
                        "jsonrpc": "2.0",
                        "method": "notifications/tools/list_changed"
                    });
                    write.write_all(note.to_string().as_bytes()).await.unwrap();
                    write.write_all(b"\n").await.unwrap();
                    write.flush().await.unwrap();
                }
            }
        });
        client.initialize().await.expect("handshake");
        let kind = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("notification observed")
            .expect("hook channel open");
        assert_eq!(kind, CapabilityKind::Tools);
    }

    #[tokio::test]
    async fn full_chain_over_duplex() {
        let client = connect();
        client.initialize().await.expect("handshake");
        let tools = client.list_tools().await.expect("tools/list");
        assert_eq!(tools[0].0, "echo");
        assert_eq!(tools[0].1, "Echo a message");

        let out = client
            .call_tool("echo", json!({"msg": "hi"}))
            .await
            .expect("call");
        assert_eq!(out.text, "echo:hi");
        assert!(!out.is_error);
    }

    #[tokio::test]
    async fn concurrent_calls_match_by_id() {
        let client = connect();
        client.initialize().await.expect("handshake");
        // two requests in flight; the server answers `fast` BEFORE `slow`
        let (slow, fast) = tokio::join!(
            client.call_tool("slow", json!({})),
            client.call_tool("fast", json!({})),
        );
        let slow = slow.expect("deferred call resolves by id");
        let fast = fast.expect("immediate call resolves by id");
        assert_eq!(slow.text, "echo:deferred");
        assert_eq!(fast.text, "echo:immediate");
        // neither response leaked across
        assert!(!slow.is_error && !fast.is_error);
    }

    #[tokio::test]
    async fn is_error_maps_to_tool_failure() {
        let client = connect();
        client.initialize().await.unwrap();
        let tool = McpTool {
            name: "mcp_echo_fail".into(),
            raw_name: "fail".into(),
            description: "Always errors".into(),
            schema: json!({"type": "object"}),
            client,
            child: None,
        };
        let err = tool
            .run(&json!({}), &tool_ctx())
            .await
            .expect_err("isError must surface as failure");
        assert!(err.0.contains("reported error"), "got: {err}");
        assert!(err.0.contains("boom"));
    }

    #[tokio::test]
    async fn silent_server_times_out() {
        let client = connect();
        client.initialize().await.unwrap();
        let err = client
            .call_tool("hang", json!({}))
            .await
            .expect_err("hang must time out");
        assert!(matches!(err, McpError::Timeout(_)), "got: {err}");
    }

    #[tokio::test]
    async fn tool_names_and_spec_shapes() {
        let client = connect();
        client.initialize().await.unwrap();
        let tools = client.list_tools().await.unwrap();
        let (raw, description, schema) = &tools[0];
        let tool = McpTool {
            name: McpTool::exposed_name("echo", raw),
            raw_name: raw.clone(),
            description: description.clone(),
            schema: schema.clone(),
            client,
            child: None,
        };
        assert_eq!(tool.name(), "mcp_echo_echo");
        let spec = tool.into_spec();
        assert_eq!(spec.name, "mcp_echo_echo");
        assert_eq!(spec.description, "Echo a message");
        assert_eq!(spec.parameters["type"], "object");
        let out = tool.run(&json!({"msg": "yo"}), &tool_ctx()).await.unwrap();
        assert_eq!(out, "echo:yo");
    }
}
