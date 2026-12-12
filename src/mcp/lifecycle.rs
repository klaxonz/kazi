//! MCP capability lifecycle: health, bounded independent discovery, catalog
//! refresh on `list_changed`, and per-server reconnect.
//!
//! Every configured server is tracked as one [`ServerState`]: transport,
//! health, last error, the catalog it last advertised, and the live session.
//! Discovery, refresh and reconnect all run through one bounded stream
//! ([`MCP_DISCOVERY_CONCURRENCY`]), so a hanging server costs one slot instead
//! of the whole startup, and one failing server never blocks the others.
//!
//! A transient failure keeps the previous catalog **and** the previous
//! session: tools already handed to the agent keep working (the engine's round
//! snapshot holds its own `Arc`s), and `mcp_resources` / `mcp_prompts` keep
//! addressing the live session because they read [`LiveCatalog`], not a copy.
//!
//! `notifications/{tools,resources,prompts}/list_changed` arrive through the
//! transport ([`super::ChangeHook`]), are tagged with the server nickname and
//! queued in [`McpLifecycle::take_changes`]; the UI coalesces them into one
//! refresh per server. HTTP has no GET push stream (deliberate scope cut in
//! `http.rs`), so it notices changes riding inside a POST response stream.

use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use futures::stream::StreamExt;
use serde_json::Value;
use tokio::io::AsyncRead;
use tokio::process::{Child, Command};

use super::bridge::McpTool;
use super::resources::{McpPrompts, McpResources};
use super::{
    CapabilityChange, CapabilityKind, CapabilityReceiver, CapabilitySender, ChangeHook,
    HttpMcpSession, McpCatalog, McpError, McpSession, PromptInfo, ResourceInfo,
};
use crate::config::{McpCfg, McpServerEntry};
use crate::tools::Tool;

/// How many servers may be discovered, refreshed or reconnected at once.
/// A dozen configured servers must not open a dozen subprocesses in one burst.
pub const MCP_DISCOVERY_CONCURRENCY: usize = 4;

/// Per-server connection state as the UI and the tools see it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Health {
    /// An attempt is in flight; the previous catalog (if any) is still served.
    Connecting,
    /// Handshake and `tools/list` both succeeded.
    Ready,
    /// A refresh or reconnect failed, but a session and a catalog remain.
    Degraded,
    /// No session was ever established, or the catalog never landed.
    Failed,
}

impl Health {
    pub fn label(self) -> &'static str {
        match self {
            Self::Connecting => "connecting",
            Self::Ready => "ready",
            Self::Degraded => "degraded",
            Self::Failed => "failed",
        }
    }

    /// Whether the server can still answer calls right now.
    pub fn is_usable(self) -> bool {
        matches!(self, Self::Ready | Self::Degraded)
    }
}

/// One advertised tool, kept as data so a catalog can be re-bridged into
/// [`McpTool`]s without asking the server again.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolEntry {
    pub raw_name: String,
    pub description: String,
    pub schema: Value,
}

impl ToolEntry {
    fn from_listed((raw_name, description, schema): (String, String, Value)) -> Self {
        Self {
            raw_name,
            description,
            schema,
        }
    }
}

/// A server catalog: the items, whether a successful list ever landed (an
/// empty list is a fact, not "unknown"), and the last refresh error.
#[derive(Debug, Clone)]
pub struct Catalog<T> {
    pub items: Vec<T>,
    pub loaded: bool,
    /// Last refresh failure; cleared by the next success. A failed refresh
    /// keeps `items`, which is what makes a transient outage harmless.
    pub error: Option<String>,
}

impl<T> Catalog<T> {
    fn new() -> Self {
        Self {
            items: Vec::new(),
            loaded: false,
            error: None,
        }
    }
}

/// What the UI needs to render one server, copied out under the state lock.
#[derive(Debug, Clone)]
pub struct ServerSnapshot {
    pub nick: String,
    /// Transport and executable or HTTP origin, excluding arguments and credentials.
    pub transport: String,
    pub health: Health,
    pub tool_names: Vec<String>,
    pub resources: usize,
    pub prompts: usize,
    pub last_error: Option<String>,
    /// Monotonic catalog revision; changes whenever this server's state does.
    pub revision: u64,
}

/// Mutable per-server state, guarded by the lifecycle's lock.
pub struct ServerState {
    pub nick: String,
    entry: McpServerEntry,
    update: Arc<tokio::sync::Mutex<()>>,
    pub transport: String,
    pub health: Health,
    pub last_error: Option<String>,
    pub tools: Catalog<ToolEntry>,
    pub resources: Catalog<ResourceInfo>,
    pub prompts: Catalog<PromptInfo>,
    session: Option<Arc<dyn McpSession>>,
    /// stdio child, kept alive for as long as this state (or a tool built from
    /// it) exists — `kill_on_drop` reaps it exactly once, at the end.
    child: Option<Arc<Child>>,
}

impl ServerState {
    fn new(nick: &str, entry: &McpServerEntry) -> Self {
        Self {
            nick: nick.to_string(),
            transport: describe_transport(entry),
            entry: entry.clone(),
            update: Default::default(),
            health: Health::Connecting,
            last_error: None,
            tools: Catalog::new(),
            resources: Catalog::new(),
            prompts: Catalog::new(),
            session: None,
            child: None,
        }
    }

    pub fn snapshot(&self, revision: u64) -> ServerSnapshot {
        ServerSnapshot {
            nick: self.nick.clone(),
            transport: self.transport.clone(),
            health: self.health,
            tool_names: self
                .tools
                .items
                .iter()
                .map(|t| t.raw_name.clone())
                .collect(),
            resources: self.resources.items.len(),
            prompts: self.prompts.items.len(),
            last_error: self.last_error.clone(),
            revision,
        }
    }
}

/// How a configured entry reaches its server; also what `/mcp` prints.
pub fn describe_transport(entry: &McpServerEntry) -> String {
    match (&entry.url, &entry.command) {
        (Some(url), _) => reqwest::Url::parse(url).map_or_else(
            |_| "http".into(),
            |u| format!("http {}", u.origin().ascii_serialization()),
        ),
        (None, Some(cmd)) if !cmd.trim().is_empty() => format!("stdio {cmd}"),
        _ => "misconfigured (no url, no command)".to_string(),
    }
}

/// One established server connection, transport-agnostic.
pub struct Connection {
    pub session: Arc<dyn McpSession>,
    /// The stdio subprocess (`None` for HTTP: there is nothing to reap).
    pub child: Option<Arc<Child>>,
}

/// How the lifecycle reaches a server. The default is [`ConfiguredTransport`];
/// tests substitute a scripted one, so the lifecycle's behaviour is provable
/// without spawning anything.
#[async_trait]
pub trait McpTransport: Send + Sync {
    async fn connect(
        &self,
        nick: &str,
        entry: &McpServerEntry,
        call_timeout: Duration,
        on_change: Option<ChangeHook>,
    ) -> Result<Connection, McpError>;
}

/// The real transports: a local subprocess over stdio, or streamable HTTP.
pub struct ConfiguredTransport;

#[async_trait]
impl McpTransport for ConfiguredTransport {
    async fn connect(
        &self,
        _nick: &str,
        entry: &McpServerEntry,
        call_timeout: Duration,
        on_change: Option<ChangeHook>,
    ) -> Result<Connection, McpError> {
        // Transport selection: `url` → streamable HTTP; otherwise a local
        // subprocess is spawned over stdio. Both produce the same `McpSession`.
        let (session, child): (Arc<dyn McpSession>, Option<Arc<Child>>) =
            if let Some(url) = &entry.url {
                let key =
                    match &entry.api_key_env {
                        Some(env) => Some(std::env::var(env).map_err(|_| {
                            McpError::Spawn(format!("auth env var {env} is not set"))
                        })?),
                        None => None,
                    };
                let mut http = HttpMcpSession::new(url, key, call_timeout);
                if let Some(hook) = on_change {
                    http = http.with_change_hook(hook);
                }
                (Arc::new(http), None)
            } else {
                let (client, child) = spawn_stdio(entry, call_timeout, on_change).await?;
                (client, Some(child))
            };
        session.initialize().await?;
        Ok(Connection { session, child })
    }
}

/// Live view of the sessions, so `mcp_resources` / `mcp_prompts` follow a
/// reconnect instead of pinning the session they were built with.
struct LiveCatalog {
    servers: Arc<RwLock<BTreeMap<String, ServerState>>>,
}

impl McpCatalog for LiveCatalog {
    fn names(&self) -> Vec<String> {
        self.servers.read().unwrap().keys().cloned().collect()
    }

    fn session(&self, server: &str) -> Option<Arc<dyn McpSession>> {
        self.servers
            .read()
            .unwrap()
            .get(server)
            .and_then(|state| state.session.clone())
    }
}

/// Health, catalogs and sessions for every `[mcp.servers.*]` entry.
pub struct McpLifecycle {
    transport: Arc<dyn McpTransport>,
    call_timeout: Duration,
    servers: Arc<RwLock<BTreeMap<String, ServerState>>>,
    change_tx: CapabilitySender,
    /// Taken once by the UI event loop; the CLI leaves it in place.
    changes: std::sync::Mutex<Option<CapabilityReceiver>>,
    revision: AtomicU64,
    capacity: tokio::sync::Semaphore,
}

impl McpLifecycle {
    pub fn new(cfg: McpCfg, call_timeout: Duration) -> Arc<Self> {
        Self::with_transport(cfg, call_timeout, Arc::new(ConfiguredTransport))
    }

    pub fn with_transport(
        cfg: McpCfg,
        call_timeout: Duration,
        transport: Arc<dyn McpTransport>,
    ) -> Arc<Self> {
        let (change_tx, changes) = tokio::sync::mpsc::unbounded_channel();
        let servers = cfg
            .servers
            .iter()
            .map(|(nick, entry)| (nick.clone(), ServerState::new(nick, entry)))
            .collect();
        Arc::new(Self {
            transport,
            call_timeout,
            servers: Arc::new(RwLock::new(servers)),
            change_tx,
            changes: std::sync::Mutex::new(Some(changes)),
            revision: AtomicU64::new(0),
            capacity: tokio::sync::Semaphore::new(MCP_DISCOVERY_CONCURRENCY),
        })
    }

    /// Hand the capability queue to the event loop. Only the first caller gets
    /// it; a second `None` means the UI already owns the stream.
    pub fn take_changes(&self) -> Option<CapabilityReceiver> {
        self.changes.lock().unwrap().take()
    }

    fn revision(&self) -> u64 {
        self.revision.load(Ordering::Relaxed)
    }

    fn bump(&self) -> u64 {
        self.revision.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub fn nicks(&self) -> Vec<String> {
        self.servers.read().unwrap().keys().cloned().collect()
    }

    /// Current per-server state, in configuration (nickname) order.
    pub fn states(&self) -> Vec<ServerSnapshot> {
        let revision = self.revision();
        self.servers
            .read()
            .unwrap()
            .values()
            .map(|state| state.snapshot(revision))
            .collect()
    }

    /// The tools the agent should see right now: one per advertised tool of
    /// every connected server, plus the resource/prompt readers when at least
    /// one session is live. Rebuilding this is what a refresh installs.
    pub fn tools(&self) -> Vec<Arc<dyn Tool>> {
        let mut out: Vec<Arc<dyn Tool>> = Vec::new();
        {
            let servers = self.servers.read().unwrap();
            for state in servers.values() {
                let Some(session) = state.session.clone() else {
                    continue;
                };
                for entry in &state.tools.items {
                    out.push(Arc::new(McpTool {
                        name: McpTool::exposed_name(&state.nick, &entry.raw_name),
                        raw_name: entry.raw_name.clone(),
                        description: entry.description.clone(),
                        schema: entry.schema.clone(),
                        client: session.clone(),
                        child: state.child.clone(),
                    }));
                }
            }
        }
        let live = LiveCatalog {
            servers: self.servers.clone(),
        };
        if !live.names().is_empty() {
            let catalog: Arc<dyn McpCatalog> = Arc::new(live);
            out.push(Arc::new(McpResources {
                catalog: catalog.clone(),
            }));
            out.push(Arc::new(McpPrompts { catalog }));
        }
        out
    }

    /// Discover every configured server, reporting each one as it finishes.
    /// Returns the full tool set afterwards.
    pub async fn connect_all_with_progress(
        &self,
        mut progress: impl FnMut(&ServerSnapshot),
    ) -> Vec<Arc<dyn Tool>> {
        self.update_servers(self.nicks(), true, |state| progress(&state))
            .await;
        self.tools()
    }

    pub async fn connect_all(&self) -> Vec<Arc<dyn Tool>> {
        self.connect_all_with_progress(|_| {}).await
    }

    /// Re-establish one server (or all of them). The previous session and
    /// catalog stay in place until the replacement connects, so a failed
    /// reconnect degrades the server instead of taking its tools away.
    pub async fn reconnect(&self, server: Option<&str>) -> Vec<ServerSnapshot> {
        let mut states = Vec::new();
        self.update_servers(self.select(server), true, |state| states.push(state))
            .await;
        states
    }

    /// Re-list tools/resources/prompts on the live sessions. A server that is
    /// not connected yet is connected instead.
    pub async fn refresh(&self, server: Option<&str>) -> Vec<ServerSnapshot> {
        self.refresh_servers(self.select(server)).await
    }

    /// Same as [`Self::refresh`], for a coalesced set of nicknames.
    pub async fn refresh_servers(&self, nicks: Vec<String>) -> Vec<ServerSnapshot> {
        let mut states = Vec::new();
        self.update_servers(nicks, false, |state| states.push(state))
            .await;
        states
    }

    pub(crate) async fn update_servers(
        &self,
        nicks: Vec<String>,
        reconnect: bool,
        mut done: impl FnMut(ServerSnapshot),
    ) {
        let mut pending = futures::stream::iter(nicks.into_iter().map(|nick| async move {
            let update = self
                .servers
                .read()
                .unwrap()
                .get(&nick)
                .map(|s| s.update.clone());
            let Some(update) = update else {
                return unknown(&nick, self.revision());
            };
            // Never queue two catalog writes to one session in parallel. Share
            // the connection cap across manual requests and notifications.
            let _guard = update.lock().await;
            let _permit = self.capacity.acquire().await.expect("lifecycle stays open");
            if reconnect {
                self.connect_one(&nick).await
            } else {
                self.refresh_one(&nick).await
            }
        }))
        .buffer_unordered(MCP_DISCOVERY_CONCURRENCY);
        while let Some(state) = pending.next().await {
            done(state);
        }
    }

    fn select(&self, server: Option<&str>) -> Vec<String> {
        let servers = self.servers.read().unwrap();
        match server {
            Some(nick) => {
                if servers.contains_key(nick) {
                    vec![nick.to_string()]
                } else {
                    Vec::new()
                }
            }
            None => servers.keys().cloned().collect(),
        }
    }

    /// One capability announcement, tagged with the server it came from.
    fn change_hook(&self, nick: &str) -> ChangeHook {
        let tx = self.change_tx.clone();
        let nick = nick.to_string();
        Arc::new(move |kind: CapabilityKind| {
            let _ = tx.send(CapabilityChange {
                server: nick.clone(),
                kind,
            });
        })
    }

    async fn connect_one(&self, nick: &str) -> ServerSnapshot {
        let (entry, had_session) = {
            let servers = self.servers.read().unwrap();
            match servers.get(nick) {
                Some(state) => (state.entry.clone(), state.session.is_some()),
                None => return unknown(nick, self.revision()),
            }
        };
        {
            let mut servers = self.servers.write().unwrap();
            if let Some(state) = servers.get_mut(nick) {
                state.health = Health::Connecting;
            }
        }
        match self
            .transport
            .connect(
                nick,
                &entry,
                self.call_timeout,
                Some(self.change_hook(nick)),
            )
            .await
        {
            Ok(connection) => self.list_and_apply(nick, connection).await,
            Err(error) => {
                let mut servers = self.servers.write().unwrap();
                let Some(state) = servers.get_mut(nick) else {
                    return unknown(nick, self.revision());
                };
                state.last_error = Some(error.to_string());
                // a failed reconnect leaves a usable-but-stale server behind
                state.health = if had_session {
                    Health::Degraded
                } else {
                    Health::Failed
                };
                let revision = self.bump();
                state.snapshot(revision)
            }
        }
    }

    async fn refresh_one(&self, nick: &str) -> ServerSnapshot {
        let session = {
            let servers = self.servers.read().unwrap();
            match servers.get(nick) {
                Some(state) => state.session.clone().map(|session| Connection {
                    session,
                    child: state.child.clone(),
                }),
                None => return unknown(nick, self.revision()),
            }
        };
        match session {
            Some(session) => self.list_and_apply(nick, session).await,
            // nothing connected yet: a refresh is a connect (which lists too)
            None => self.connect_one(nick).await,
        }
    }

    /// List every catalog on `session` and apply it to `nick`'s state.
    /// Split from [`Self::refresh_one`] so the connect path and the refresh
    /// path share it without async recursion.
    async fn list_and_apply(&self, nick: &str, connection: Connection) -> ServerSnapshot {
        let session = &connection.session;
        let (tools, resources, prompts) = tokio::join!(
            session.list_tools(),
            session.list_resources(),
            session.list_prompts()
        );

        let mut servers = self.servers.write().unwrap();
        let Some(state) = servers.get_mut(nick) else {
            return unknown(nick, self.revision());
        };
        // Publish the replacement connection and its tools together. A failed
        // tools/list leaves all three catalogs on their original transport.
        let mut failures = Vec::new();
        match tools {
            Ok(listed) => {
                state.session = Some(connection.session);
                state.child = connection.child;
                state.tools.items = listed.into_iter().map(ToolEntry::from_listed).collect();
                state.tools.loaded = true;
                state.tools.error = None;
            }
            Err(error) => {
                // keep the stale catalog: an outage must not empty the toolset
                state.tools.error = Some(error.to_string());
                state.last_error = Some(format!("tools/list: {error}"));
                state.health = if state.tools.loaded {
                    Health::Degraded
                } else {
                    Health::Failed
                };
                return state.snapshot(self.bump());
            }
        }
        apply_optional(
            &mut state.resources,
            resources,
            "resources/list",
            &mut failures,
        );
        apply_optional(&mut state.prompts, prompts, "prompts/list", &mut failures);

        state.last_error = (!failures.is_empty()).then(|| failures.join("; "));
        state.health = if state.last_error.is_none() {
            Health::Ready
        } else if state.tools.loaded {
            Health::Degraded
        } else {
            Health::Failed
        };
        let revision = self.bump();
        state.snapshot(revision)
    }
}

/// Apply one optional catalog (resources, prompts). "This server has none" is
/// a fact, not a failure; a transport error keeps the stale items.
fn apply_optional<T>(
    catalog: &mut Catalog<T>,
    result: Result<Vec<T>, McpError>,
    method: &str,
    failures: &mut Vec<String>,
) {
    match result {
        Ok(items) => {
            catalog.items = items;
            catalog.loaded = true;
            catalog.error = None;
        }
        Err(error) if unsupported(&error) => {
            catalog.items.clear();
            catalog.loaded = false;
            catalog.error = None;
        }
        Err(error) => {
            catalog.error = Some(error.to_string());
            failures.push(format!("{method}: {error}"));
        }
    }
}

/// Does this error mean "the server does not implement the method"?
fn unsupported(error: &McpError) -> bool {
    match error {
        McpError::Server { code: -32601, .. } => true,
        McpError::Protocol(message) => {
            let lower = message.to_ascii_lowercase();
            lower.contains("no resources")
                || lower.contains("no prompts")
                || lower.contains("method not found")
        }
        _ => false,
    }
}

fn unknown(nick: &str, revision: u64) -> ServerSnapshot {
    ServerSnapshot {
        nick: nick.to_string(),
        transport: String::new(),
        health: Health::Failed,
        tool_names: Vec::new(),
        resources: 0,
        prompts: 0,
        last_error: Some("not a configured MCP server".to_string()),
        revision,
    }
}

/// Spawn a local MCP server process and connect it over stdio.
/// The returned child stays alive exactly as long as the caller keeps it.
async fn spawn_stdio(
    entry: &McpServerEntry,
    call_timeout: Duration,
    on_change: Option<ChangeHook>,
) -> Result<(Arc<super::McpClient>, Arc<Child>), McpError> {
    let command = entry
        .command
        .as_deref()
        .filter(|c| !c.trim().is_empty())
        .ok_or_else(|| McpError::Spawn("no `command` and no `url` configured".into()))?;
    let mut cmd = Command::new(command);
    cmd.args(&entry.args)
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in &entry.env {
        cmd.env(k, v);
    }
    no_console_window(&mut cmd);

    let mut child = cmd
        .spawn()
        .map_err(|e| McpError::Spawn(format!("`{command}`: {e}")))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| McpError::Spawn("no stdout pipe".into()))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| McpError::Spawn("no stdin pipe".into()))?;
    // server stderr is log noise; drain it so a chatty server cannot block
    if let Some(stderr) = child.stderr.take() {
        tokio::spawn(drain(stderr));
    }
    let child = Arc::new(child);
    let client =
        super::McpClient::over_process(stdout, stdin, call_timeout, on_change, Some(child.clone()));
    Ok((client, child))
}

async fn drain<R: AsyncRead + Unpin + Send>(mut r: R) {
    let _ = tokio::io::copy(&mut r, &mut tokio::io::sink()).await;
}

/// CREATE_NO_WINDOW avoids console flashes for spawned servers.
#[cfg(windows)]
fn no_console_window(c: &mut Command) {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // tokio Command exposes creation_flags natively on Windows
    let _ = c.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn no_console_window(_c: &mut Command) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{AutoApprover, Tool, ToolCtx};
    use serde_json::json;
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    /// In-process MCP server the scripted transport hands out. Every knob the
    /// lifecycle tests need (failure, catalog contents, list_changed) lives
    /// here; nothing is spawned.
    #[derive(Default)]
    struct FakeServer {
        tools: std::sync::Mutex<Vec<(String, String)>>,
        fail_connect: AtomicBool,
        fail_list: AtomicBool,
        connects: AtomicUsize,
        hook: std::sync::Mutex<Option<ChangeHook>>,
    }

    impl FakeServer {
        fn add_tool(&self, name: &str) {
            self.tools
                .lock()
                .unwrap()
                .push((name.to_string(), format!("{name} tool")));
        }

        fn announce(&self, kind: CapabilityKind) {
            let hook = self.hook.lock().unwrap().clone();
            if let Some(hook) = hook {
                hook(kind);
            }
        }
    }

    #[async_trait]
    impl McpSession for FakeServer {
        async fn initialize(&self) -> Result<(), McpError> {
            Ok(())
        }

        async fn list_tools(&self) -> Result<Vec<(String, String, Value)>, McpError> {
            if self.fail_list.load(Ordering::SeqCst) {
                return Err(McpError::Protocol("catalog unavailable".into()));
            }
            Ok(self
                .tools
                .lock()
                .unwrap()
                .iter()
                .map(|(name, description)| {
                    (
                        name.clone(),
                        description.clone(),
                        json!({"type": "object", "properties": {}}),
                    )
                })
                .collect())
        }

        async fn call_tool(
            &self,
            name: &str,
            _args: Value,
        ) -> Result<super::super::ToolCallOut, McpError> {
            Ok(super::super::ToolCallOut {
                text: format!("echo:{name}"),
                is_error: false,
            })
        }
    }

    /// Replaces the real transports: hands out one `FakeServer` per nickname
    /// and records how many connects run at the same time.
    #[derive(Default)]
    struct ScriptedTransport {
        servers: std::sync::Mutex<BTreeMap<String, Arc<FakeServer>>>,
        delay: Duration,
        live: AtomicUsize,
        peak: AtomicUsize,
    }

    #[async_trait]
    impl McpTransport for ScriptedTransport {
        async fn connect(
            &self,
            nick: &str,
            _entry: &McpServerEntry,
            _call_timeout: Duration,
            on_change: Option<ChangeHook>,
        ) -> Result<Connection, McpError> {
            let server = self
                .servers
                .lock()
                .unwrap()
                .get(nick)
                .cloned()
                .expect("scripted server");
            let live = self.live.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(live, Ordering::SeqCst);
            if !self.delay.is_zero() {
                tokio::time::sleep(self.delay).await;
            }
            self.live.fetch_sub(1, Ordering::SeqCst);
            if server.fail_connect.load(Ordering::SeqCst) {
                return Err(McpError::Spawn("scripted failure".into()));
            }
            server.connects.fetch_add(1, Ordering::SeqCst);
            *server.hook.lock().unwrap() = on_change;
            Ok(Connection {
                session: server,
                child: None,
            })
        }
    }

    fn entry() -> McpServerEntry {
        McpServerEntry {
            command: Some("fake-server".into()),
            args: vec![],
            env: BTreeMap::new(),
            url: None,
            api_key_env: None,
        }
    }

    struct Harness {
        lifecycle: Arc<McpLifecycle>,
        servers: BTreeMap<String, Arc<FakeServer>>,
    }

    impl Harness {
        fn server(&self, nick: &str) -> &Arc<FakeServer> {
            self.servers.get(nick).expect("scripted server")
        }

        fn state(&self, nick: &str) -> ServerSnapshot {
            self.lifecycle
                .states()
                .into_iter()
                .find(|state| state.nick == nick)
                .expect("configured server")
        }
    }

    fn harness(nicks: &[&str]) -> Harness {
        let mut servers = BTreeMap::new();
        let mut cfg = McpCfg::default();
        for nick in nicks {
            servers.insert(nick.to_string(), Arc::new(FakeServer::default()));
            cfg.servers.insert(nick.to_string(), entry());
        }
        let transport = Arc::new(ScriptedTransport {
            servers: std::sync::Mutex::new(servers.clone()),
            ..ScriptedTransport::default()
        });
        let lifecycle = McpLifecycle::with_transport(cfg, Duration::from_millis(500), transport);
        Harness { lifecycle, servers }
    }

    fn tool_names(tools: &[Arc<dyn Tool>]) -> Vec<String> {
        tools.iter().map(|tool| tool.name().to_string()).collect()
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
    async fn one_failed_server_does_not_block_the_rest() {
        let harness = harness(&["alpha", "beta", "gamma"]);
        harness.server("alpha").add_tool("echo");
        harness.server("gamma").add_tool("search");
        harness
            .server("beta")
            .fail_connect
            .store(true, Ordering::SeqCst);

        let tools = harness.lifecycle.connect_all().await;
        let names = tool_names(&tools);
        assert!(names.contains(&"mcp_alpha_echo".to_string()), "{names:?}");
        assert!(names.contains(&"mcp_gamma_search".to_string()), "{names:?}");
        assert_eq!(
            names.iter().filter(|n| *n == "mcp_resources").count(),
            1,
            "one resource reader for all servers: {names:?}"
        );

        let alpha = harness.state("alpha");
        assert_eq!(alpha.health, Health::Ready);
        assert_eq!(alpha.tool_names, vec!["echo".to_string()]);
        let beta = harness.state("beta");
        assert_eq!(beta.health, Health::Failed);
        assert!(beta.tool_names.is_empty());
        assert!(
            beta.last_error
                .as_deref()
                .unwrap_or("")
                .contains("scripted failure"),
            "{:?}",
            beta.last_error
        );
        assert_eq!(harness.server("beta").connects.load(Ordering::SeqCst), 0);
        assert_eq!(harness.state("gamma").health, Health::Ready);
        // nickname order is configuration order, not completion order
        let order: Vec<String> = harness
            .lifecycle
            .states()
            .into_iter()
            .map(|state| state.nick)
            .collect();
        assert_eq!(order, vec!["alpha", "beta", "gamma"]);
    }

    #[tokio::test]
    async fn discovery_is_concurrent_but_bounded() {
        let harness = harness(&["a", "b", "c", "d", "e", "f"]);
        let transport = Arc::new(ScriptedTransport {
            servers: std::sync::Mutex::new(harness.servers.clone()),
            delay: Duration::from_millis(40),
            ..ScriptedTransport::default()
        });
        let mut cfg = McpCfg::default();
        for nick in ["a", "b", "c", "d", "e", "f"] {
            cfg.servers.insert(nick.to_string(), entry());
        }
        let lifecycle =
            McpLifecycle::with_transport(cfg, Duration::from_millis(500), transport.clone());
        lifecycle.connect_all().await;
        assert_eq!(
            transport.peak.load(Ordering::SeqCst),
            MCP_DISCOVERY_CONCURRENCY,
            "six slow servers must run in batches of {MCP_DISCOVERY_CONCURRENCY}"
        );
        assert!(lifecycle
            .states()
            .iter()
            .all(|state| state.health == Health::Ready));
    }

    #[tokio::test]
    async fn transient_refresh_failure_keeps_the_stale_catalog() {
        let harness = harness(&["alpha"]);
        harness.server("alpha").add_tool("echo");
        harness.lifecycle.connect_all().await;

        harness.server("alpha").add_tool("late");
        harness
            .server("alpha")
            .fail_list
            .store(true, Ordering::SeqCst);
        let before = harness.state("alpha").revision;
        harness.lifecycle.refresh(Some("alpha")).await;

        let state = harness.state("alpha");
        assert!(
            state.revision > before,
            "a refresh attempt bumps the revision"
        );
        assert_eq!(state.health, Health::Degraded);
        assert_eq!(state.tool_names, vec!["echo".to_string()]);
        assert!(
            state
                .last_error
                .as_deref()
                .unwrap_or("")
                .contains("catalog unavailable"),
            "{:?}",
            state.last_error
        );
        // the stale tool is still offered to the agent
        assert!(tool_names(&harness.lifecycle.tools()).contains(&"mcp_alpha_echo".to_string()));

        // recovery clears the error and picks up the new tool
        harness
            .server("alpha")
            .fail_list
            .store(false, Ordering::SeqCst);
        harness.lifecycle.refresh(None).await;
        let state = harness.state("alpha");
        assert_eq!(state.health, Health::Ready);
        assert_eq!(
            state.tool_names,
            vec!["echo".to_string(), "late".to_string()]
        );
        assert!(state.last_error.is_none());
    }

    #[tokio::test]
    async fn reconnect_keeps_the_old_session_until_the_new_one_lands() {
        let harness = harness(&["alpha"]);
        harness.server("alpha").add_tool("echo");
        let tools = harness.lifecycle.connect_all().await;
        let old = tools
            .into_iter()
            .find(|tool| tool.name() == "mcp_alpha_echo")
            .expect("bridged tool");

        // a failed reconnect degrades the server; nothing is taken away
        harness
            .server("alpha")
            .fail_connect
            .store(true, Ordering::SeqCst);
        harness.lifecycle.reconnect(Some("alpha")).await;
        let state = harness.state("alpha");
        assert_eq!(state.health, Health::Degraded);
        assert_eq!(state.tool_names, vec!["echo".to_string()]);
        assert_eq!(harness.server("alpha").connects.load(Ordering::SeqCst), 1);
        // the tool handed out before the attempt still answers
        let out = old
            .run(&json!({}), &tool_ctx())
            .await
            .expect("old session alive");
        assert_eq!(out, "echo:echo");

        // the next attempt succeeds and adopts the server's new catalog
        harness
            .server("alpha")
            .fail_connect
            .store(false, Ordering::SeqCst);
        harness.server("alpha").add_tool("search");
        harness.lifecycle.reconnect(Some("alpha")).await;
        let state = harness.state("alpha");
        assert_eq!(state.health, Health::Ready);
        assert_eq!(
            state.tool_names,
            vec!["echo".to_string(), "search".to_string()]
        );
        assert_eq!(harness.server("alpha").connects.load(Ordering::SeqCst), 2);
        assert!(state.last_error.is_none());
    }

    #[tokio::test]
    async fn list_changed_notification_queues_a_refresh_for_that_server() {
        let harness = harness(&["alpha", "beta"]);
        let mut changes = harness.lifecycle.take_changes().expect("fresh lifecycle");
        harness.lifecycle.connect_all().await;

        harness.server("alpha").add_tool("late");
        harness.server("alpha").announce(CapabilityKind::Tools);
        let change = tokio::time::timeout(Duration::from_secs(2), changes.recv())
            .await
            .expect("announcement queued")
            .expect("queue open");
        assert_eq!(change.server, "alpha");
        assert_eq!(change.kind, CapabilityKind::Tools);
        // the announcement alone changes nothing; the refresh is explicit
        assert!(harness.state("alpha").tool_names.is_empty());

        harness
            .lifecycle
            .refresh_servers(vec![change.server.clone()])
            .await;
        assert_eq!(harness.state("alpha").tool_names, vec!["late".to_string()]);
        assert!(harness.state("beta").tool_names.is_empty());
    }

    #[tokio::test]
    async fn unknown_server_names_are_reported_not_panicked() {
        let harness = harness(&["alpha"]);
        harness.lifecycle.connect_all().await;
        assert!(harness.lifecycle.reconnect(Some("nope")).await.is_empty());
        assert!(harness.lifecycle.refresh(Some("nope")).await.is_empty());
        assert_eq!(harness.lifecycle.nicks(), vec!["alpha".to_string()]);
    }

    #[tokio::test]
    async fn resource_and_prompt_tools_follow_a_reconnect() {
        let harness = harness(&["alpha"]);
        harness.server("alpha").add_tool("echo");
        harness.lifecycle.connect_all().await;
        let tools = harness.lifecycle.tools();
        let prompts = tools
            .into_iter()
            .find(|tool| tool.name() == "mcp_prompts")
            .expect("prompt reader");
        // the fake server keeps the trait's default `prompts/list`: "this
        // server exposes no prompts" is a fact, not a failure
        assert_eq!(harness.state("alpha").prompts, 0);
        assert_eq!(harness.state("alpha").health, Health::Ready);
        let err = prompts
            .run(&json!({"server": "alpha"}), &tool_ctx())
            .await
            .expect_err("no prompt support");
        assert!(err.0.contains("prompts"), "{}", err.0);

        // after a reconnect the same tool still resolves the live session
        harness.lifecycle.reconnect(Some("alpha")).await;
        let err = prompts
            .run(&json!({"server": "alpha"}), &tool_ctx())
            .await
            .expect_err("no prompt support");
        assert!(err.0.contains("prompts"), "{}", err.0);
        let unknown = prompts
            .run(&json!({"server": "nope"}), &tool_ctx())
            .await
            .expect_err("unknown server");
        assert!(unknown.0.contains("configured: alpha"), "{}", unknown.0);
    }

    #[tokio::test]
    async fn disconnected_server_says_so_instead_of_unknown() {
        let harness = harness(&["alpha", "beta"]);
        harness.server("alpha").add_tool("echo");
        harness
            .server("beta")
            .fail_connect
            .store(true, Ordering::SeqCst);
        let tools = harness.lifecycle.connect_all().await;
        let resources = tools
            .into_iter()
            .find(|tool| tool.name() == "mcp_resources")
            .expect("resource reader");

        let err = resources
            .run(&json!({"server": "beta"}), &tool_ctx())
            .await
            .expect_err("beta never connected");
        assert!(err.0.contains("not connected"), "{}", err.0);
        let err = resources
            .run(&json!({"server": "nope"}), &tool_ctx())
            .await
            .expect_err("not configured");
        assert!(err.0.contains("configured: alpha, beta"), "{}", err.0);
    }

    /// End-to-end over the real HTTP transport: a local server whose tool list
    /// grows and that announces `tools/list_changed` inside an SSE response.
    #[tokio::test]
    async fn http_server_refresh_follows_a_streamed_notification() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::{TcpListener, TcpStream};

        struct Mock {
            tools: std::sync::Mutex<Vec<String>>,
            notify: AtomicBool,
            started: tokio::sync::Notify,
            finish: tokio::sync::Notify,
            refuse_list: AtomicBool,
        }

        async fn serve(mock: Arc<Mock>, mut sock: TcpStream) {
            let mut buf = Vec::new();
            let mut byte = [0u8; 1];
            while !buf.ends_with(b"\r\n\r\n") {
                match sock.read(&mut byte).await {
                    Ok(0) | Err(_) => return,
                    Ok(_) => buf.push(byte[0]),
                }
            }
            let head = String::from_utf8_lossy(&buf).to_string();
            let mut length = 0usize;
            for line in head.lines() {
                if let Some((key, value)) = line.split_once(':') {
                    if key.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse().unwrap_or(0);
                    }
                }
            }
            let mut body = vec![0u8; length];
            if sock.read_exact(&mut body).await.is_err() {
                return;
            }
            let Ok(request) = serde_json::from_slice::<Value>(&body) else {
                return;
            };
            let id = request.get("id").cloned();
            let method = request["method"].as_str().unwrap_or("");
            let reply = match method {
                "initialize" => json!({"jsonrpc": "2.0", "id": id, "result": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {"tools": {"listChanged": true}},
                    "serverInfo": {"name": "mock", "version": "0"}
                }}),
                "tools/call" => {
                    mock.started.notify_one();
                    mock.finish.notified().await;
                    json!({"jsonrpc":"2.0", "id":id, "result":{"content":[{"type":"text", "text":"original result"}]}})
                }
                "tools/list" if mock.refuse_list.load(Ordering::SeqCst) => {
                    json!({"jsonrpc":"2.0", "id":id, "error":{"code":-32000,"message":"catalog unavailable"}})
                }
                "tools/list" => json!({"jsonrpc": "2.0", "id": id, "result": {
                    "tools": mock.tools.lock().unwrap().iter().map(|name| {
                        json!({"name": name, "description": name, "inputSchema": {"type": "object"}})
                    }).collect::<Vec<_>>()
                }}),
                // a tools-only server: the optional catalogs answer
                // "method not found", which the lifecycle reads as "no support"
                "resources/list" | "prompts/list" => json!({
                    "jsonrpc": "2.0", "id": id,
                    "error": {"code": -32601, "message": "Method not found"}
                }),
                _ => {
                    // notifications/initialized and friends: accepted, no body
                    let _ = sock
                        .write_all(b"HTTP/1.1 202 Accepted\r\nConnection: close\r\n\r\n")
                        .await;
                    return;
                }
            };
            let notify = method == "tools/list" && mock.notify.load(Ordering::SeqCst);
            let mut out = String::new();
            if notify {
                out.push_str("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n");
                out.push_str("data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/tools/list_changed\"}\n\n");
                out.push_str(&format!("data: {reply}\n\n"));
            } else {
                out.push_str("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n");
                out.push_str(&reply.to_string());
            }
            let _ = sock.write_all(out.as_bytes()).await;
            let _ = sock.flush().await;
        }

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let mock = Arc::new(Mock {
            tools: std::sync::Mutex::new(vec!["echo".to_string()]),
            notify: AtomicBool::new(false),
            started: Default::default(),
            finish: Default::default(),
            refuse_list: AtomicBool::new(false),
        });
        {
            let mock = mock.clone();
            tokio::spawn(async move {
                while let Ok((sock, _)) = listener.accept().await {
                    let mock = mock.clone();
                    tokio::spawn(async move { serve(mock, sock).await });
                }
            });
        }

        let mut cfg = McpCfg::default();
        cfg.servers.insert(
            "remote".to_string(),
            McpServerEntry {
                command: None,
                args: vec![],
                env: BTreeMap::new(),
                url: Some(url),
                api_key_env: None,
            },
        );
        let lifecycle = McpLifecycle::new(cfg, Duration::from_secs(5));
        let mut changes = lifecycle.take_changes().expect("fresh lifecycle");
        lifecycle.connect_all().await;
        assert_eq!(
            lifecycle.states()[0].tool_names,
            vec!["echo".to_string()],
            "{:?}",
            lifecycle.states()[0].last_error
        );

        let old = lifecycle
            .tools()
            .into_iter()
            .find(|t| t.name() == "mcp_remote_echo")
            .unwrap();
        let call = tokio::spawn(async move { old.run(&json!({}), &tool_ctx()).await });
        tokio::time::timeout(Duration::from_secs(5), mock.started.notified())
            .await
            .unwrap();
        mock.refuse_list.store(true, Ordering::SeqCst);
        let previous = lifecycle.servers.read().unwrap()["remote"]
            .session
            .clone()
            .unwrap();
        assert_eq!(
            lifecycle.reconnect(Some("remote")).await[0].health,
            Health::Degraded
        );
        assert!(Arc::ptr_eq(
            &previous,
            lifecycle.servers.read().unwrap()["remote"]
                .session
                .as_ref()
                .unwrap()
        ));
        mock.refuse_list.store(false, Ordering::SeqCst);
        assert_eq!(
            lifecycle.reconnect(Some("remote")).await[0].health,
            Health::Ready
        );
        assert!(!Arc::ptr_eq(
            &previous,
            lifecycle.servers.read().unwrap()["remote"]
                .session
                .as_ref()
                .unwrap()
        ));
        drop(previous);
        mock.finish.notify_one();
        assert_eq!(call.await.unwrap().unwrap(), "original result");

        // the server grows a tool and announces it inside the next response
        mock.tools.lock().unwrap().push("search".to_string());
        mock.notify.store(true, Ordering::SeqCst);
        lifecycle.refresh(Some("remote")).await;
        let change = tokio::time::timeout(Duration::from_secs(5), changes.recv())
            .await
            .expect("notification queued")
            .expect("queue open");
        assert_eq!(change.server, "remote");
        assert_eq!(change.kind, CapabilityKind::Tools);
        lifecycle.refresh_servers(vec![change.server]).await;
        let states = lifecycle.states();
        let state = &states[0];
        assert_eq!(state.health, Health::Ready);
        assert_eq!(
            state.tool_names,
            vec!["echo".to_string(), "search".to_string()]
        );
    }
}
