//! Connection for a single MCP server.
//!
//! Built on the official `rmcp` SDK. Local servers are spawned as a child
//! process and spoken to over stdio; remote servers are reached over
//! Streamable HTTP. Both use rmcp's `Auto` lifecycle: probe with the MCP
//! 2026-07-28 `server/discover`, and fall back to the 2025-era
//! `initialize` handshake when the server is legacy.
//!
//! Startup (connect + `tools/list`) is time-bounded per transport
//! ([`STDIO_INIT_TIMEOUT`], [`HTTP_INIT_TIMEOUT`]); see
//! [`MCPConnection::connect_and_list`]. A stdio server's whole process group
//! is killed when the connection is shut down, fails to start, or is dropped.
//!
//! Known limitations:
//! - **Backgrounding launchers.** A stdio startup attempt watches the spawned
//!   process; if it exits mid-handshake the attempt fails after a 2s grace
//!   and is retried once with `initialize`. A launcher that forks the real
//!   server into the background and exits immediately therefore only works
//!   if the server finishes the handshake within that grace (or answers the
//!   retry). Launchers that `exec` or stay alive (`npx`, `uvx`, `sh -c`) are
//!   unaffected.
//! - **Exit detection outside Linux.** "Process exited" and process-group
//!   membership are read from `/proc` on Linux (zombies count as exited). On
//!   other Unix systems (macOS) they fall back to `kill(pid, 0)`, which also
//!   succeeds for an unreaped zombie, so a server that exits mid-handshake is
//!   only noticed via EOF or the startup timeout, and the stale-group check
//!   before a kill is weaker (leader exists and leads its own group).
pub mod model;

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use rmcp::model::{
    CallToolRequestParams, CallToolResult, ClientCapabilities, ClientConfig, Implementation,
    ProtocolVersion, Tool,
};
use rmcp::service::{ClientInitializeError, ClientLifecycleMode, ClientServiceExt, RunningService};
use rmcp::transport::auth::{AuthClient, AuthError, AuthorizationManager, OAuthClientConfig};
use rmcp::transport::streamable_http_client::{StreamableHttpClient, StreamableHttpClientTransportConfig};
use rmcp::transport::{StreamableHttpClientTransport, TokioChildProcess};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::mcp_oauth::store::FileTokenStore;
use rmcp::{ClientHandler, Peer, RoleClient};
use tokio::io::AsyncBufReadExt;
use tracing::{debug, info, warn};

use crate::error::{AgenticLoopError, Result};
use crate::mcp_config::model::{MCPServerConfig, McpTransport};
use crate::mcp_config::redact::{redact_secrets, redact_url};

/// Upper bound for a single remote (Streamable HTTP) tool call. rmcp imposes
/// no request timeout of its own, so this is the transport-level ceiling; it
/// is deliberately generous because the agent loop enforces the user-facing
/// `server.tool_call_timeout_secs` (default 240s) around each tool call. Must
/// stay >= that default (asserted in the root crate's config tests). Startup
/// is bounded separately by [`HTTP_INIT_TIMEOUT`] and [`HTTP_LIST_TOOLS_TIMEOUT`].
pub const HTTP_REQUEST_TIMEOUT: Duration = Duration::from_secs(300);
/// Explicit bound for `tools/list` on remote servers.
pub const HTTP_LIST_TOOLS_TIMEOUT: Duration = Duration::from_secs(15);
/// Upper bound for connecting to a remote (Streamable HTTP) server and
/// listing its tools, so an unreachable endpoint cannot stall startup.
pub const HTTP_INIT_TIMEOUT: Duration = Duration::from_secs(20);
/// Upper bound for starting a stdio server: spawn, protocol negotiation
/// (including rmcp's 10s Auto probe and at most one respawn) and `tools/list`.
/// Same order as the 60s per-request default of the pre-rmcp transport, so a
/// wedged server cannot block registry init or restart forever; it also has
/// to cover a first `npx` / `uvx` download.
pub const STDIO_INIT_TIMEOUT: Duration = Duration::from_secs(60);
/// Explicit bound for `tools/list` on stdio servers (rmcp has no default
/// request timeout).
pub const STDIO_LIST_TOOLS_TIMEOUT: Duration = Duration::from_secs(60);
/// Graceful-close budget for [`MCPConnection::disconnect`]. Kept below the
/// callers' 2s bound so the process-group kill below always runs.
const CLOSE_TIMEOUT: Duration = Duration::from_millis(1500);
/// Graceful-close budget that lets rmcp's full stdio shutdown sequence run
/// (close stdin, wait 3s, SIGTERM, wait 3s, kill); for app shutdown.
pub const GRACEFUL_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(7);
/// After a failed startup attempt, wait at most this long for the killed
/// process group to be gone before spawning the replacement.
const RESPAWN_GROUP_EXIT_WAIT: Duration = Duration::from_secs(3);
/// When a stdio server's own process exits mid-handshake, give the handshake
/// this long to finish anyway (a launcher may hand its pipes to the real
/// server) before treating the attempt as failed.
const LEADER_EXIT_GRACE: Duration = Duration::from_secs(2);
/// Bound for a reconnect attempt with the remembered lifecycle before falling
/// back to full Auto negotiation (e.g. a `Discover` hint against a server
/// that no longer answers `server/discover` must not eat the whole startup
/// budget).
const HINT_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(15);

/// Running rmcp client session for one MCP server.
pub type McpClient = RunningService<RoleClient, LunaClientHandler>;

/// Client-side MCP handler: identifies Luna to servers and otherwise uses
/// rmcp's defaults (no sampling / roots / elicitation capabilities).
#[derive(Debug, Clone, Default)]
pub struct LunaClientHandler;

impl ClientHandler for LunaClientHandler {
    fn get_info(&self) -> ClientConfig {
        let mut config = ClientConfig::new(
            ClientCapabilities::default(),
            Implementation::new("luna-ai", env!("CARGO_PKG_VERSION")).with_title("Luna AI"),
        );
        // Only used by an explicit `Initialize` lifecycle (Auto passes its own
        // `legacy_version`, Discover its `preferred_versions`): offer the
        // newest version that still has an `initialize` handshake.
        config.protocol_version = ProtocolVersion::LATEST_WITH_INITIALIZE;
        config
    }
}

/// Probe with 2026-07-28 `server/discover`; fall back to the legacy
/// `initialize` handshake (offering the newest version that still has one)
/// for 2025-era servers.
fn lifecycle_mode() -> ClientLifecycleMode {
    ClientLifecycleMode::Auto {
        preferred_versions: vec![ProtocolVersion::V_2026_07_28],
        legacy_version: Some(ProtocolVersion::LATEST_WITH_INITIALIZE),
    }
}

fn discover_mode() -> ClientLifecycleMode {
    ClientLifecycleMode::Discover {
        preferred_versions: vec![ProtocolVersion::V_2026_07_28],
    }
}

/// The explicit lifecycle equivalent to what a successful session negotiated,
/// so a restart can skip the Auto probe (e.g. a legacy server that ignores
/// `server/discover` costs the full 10s probe every time otherwise).
fn negotiated_mode(client: &McpClient) -> Option<ClientLifecycleMode> {
    let info = client.peer_info()?;
    Some(if info.protocol_version.has_initialize() {
        ClientLifecycleMode::Initialize
    } else {
        discover_mode()
    })
}

/// Render an error with its whole `source()` chain (rmcp nests the useful
/// detail, e.g. "connection refused", a few levels deep). Not yet redacted.
fn error_chain(e: &(dyn std::error::Error + 'static)) -> String {
    let mut out = e.to_string();
    let mut source = e.source();
    while let Some(s) = source {
        let msg = s.to_string();
        if !out.contains(&msg) {
            out.push_str(": ");
            out.push_str(&msg);
        }
        source = s.source();
    }
    out
}

fn init_error_message(e: &ClientInitializeError) -> String {
    match e {
        ClientInitializeError::LegacyFallbackFailed { discover, fallback } => format!(
            "server/discover failed ({}) and legacy initialize failed ({})",
            init_error_message(discover),
            init_error_message(fallback)
        ),
        other => error_chain(other),
    }
}

/// Why one stdio startup attempt failed.
enum StdioAttemptError {
    /// The command could not be spawned; retrying cannot help.
    Spawn(AgenticLoopError),
    /// rmcp's startup handshake failed.
    Init(Box<ClientInitializeError>),
    /// The server process exited mid-handshake while something it started
    /// still holds the stdio pipes (so rmcp never sees EOF).
    LeaderExited,
}

impl StdioAttemptError {
    fn message(&self) -> String {
        match self {
            Self::Spawn(e) => e.to_string(),
            Self::Init(e) => init_error_message(e),
            Self::LeaderExited => "server process exited during startup".into(),
        }
    }
}

/// Explicit lifecycle for a second attempt at starting a stdio server after
/// [`lifecycle_mode`] (Auto) failed, or `None` if retrying cannot help.
///
/// - Some legacy (2025-era) servers don't answer an unknown pre-initialize
///   request with an error as the 2026-07-28 compatibility guidance expects;
///   they exit or close stdio instead (e.g. older rmcp and Python SDK
///   servers). Auto then sees the connection close (or the process exit) →
///   retry with the legacy `initialize` handshake.
/// - A 2026-07-28-only server that starts slower than rmcp's fixed 10s Auto
///   probe window (e.g. first `uvx`/`npx` download) gets the legacy fallback
///   `initialize` and rejects it with `UNSUPPORTED_PROTOCOL_VERSION` → retry
///   with `server/discover` only (no probe timeout).
///
/// A server that answered normally but then failed the legacy handshake
/// (`LegacyFallbackFailed`) is not retried.
fn stdio_fallback_mode(e: &StdioAttemptError) -> Option<ClientLifecycleMode> {
    match e {
        StdioAttemptError::LeaderExited => Some(ClientLifecycleMode::Initialize),
        StdioAttemptError::Init(e) => match e.as_ref() {
            ClientInitializeError::ConnectionClosed(_)
            | ClientInitializeError::TransportError { .. } => Some(ClientLifecycleMode::Initialize),
            ClientInitializeError::JsonRpcError(data)
                if data.code == rmcp::model::ErrorCode::UNSUPPORTED_PROTOCOL_VERSION =>
            {
                Some(discover_mode())
            }
            _ => None,
        },
        StdioAttemptError::Spawn(_) => None,
    }
}

/// Process / process-group helpers for stdio servers. rmcp spawns each server
/// as the leader of a new process group, so its pid is also the group id.
#[cfg(unix)]
mod process_group {
    /// SIGKILL every process in group `pgid` (synchronous; safe without a
    /// tokio runtime, e.g. from `Drop` during runtime teardown). Never
    /// signals pgid 0/1 (own group / init).
    pub fn kill(pgid: i32) {
        if pgid > 1 {
            // SAFETY: plain syscall; a negative pid addresses the group.
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
        }
    }

    /// Whether group `pgid` is still provably the one we spawned, i.e. safe
    /// to signal: either its leader still exists as *our* child (running or
    /// an unreaped zombie, so the id cannot have been reused), or the leader
    /// is gone (reaped) but members of the group remain (Linux never hands
    /// out a pid that is still in use as a process-group id). An empty group
    /// whose leader was reaped is stale: nothing to kill, and its id may now
    /// belong to someone else.
    pub fn is_ours(pgid: i32) -> bool {
        if pgid <= 1 {
            return false;
        }
        #[cfg(target_os = "linux")]
        {
            match stat_full(std::path::Path::new(&format!("/proc/{pgid}/stat"))) {
                // SAFETY: getpid has no preconditions.
                Some((_, ppid, pgrp)) => pgrp == pgid && ppid == unsafe { libc::getpid() },
                None => group_running(pgid),
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            // SAFETY: existence check / group lookup only.
            unsafe { libc::kill(pgid, 0) == 0 && libc::getpgid(pgid) == pgid }
        }
    }

    /// Warn (once per process) that `/proc` can't be read: group membership
    /// then can't be verified, so process-group cleanup never signals.
    #[cfg(target_os = "linux")]
    fn warn_proc_unreadable() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!(
                "/proc is unreadable: MCP server process-group cleanup is disabled \
                 (stdio server grandchildren may outlive their connection) and startup \
                 exit detection is degraded (a stdio server that exits early may only be \
                 noticed at the startup timeout)"
            );
        });
    }

    /// `(state, ppid, pgrp)` of a process from `/proc/<pid>/stat`.
    #[cfg(target_os = "linux")]
    fn stat_full(path: &std::path::Path) -> Option<(char, i32, i32)> {
        let stat = std::fs::read_to_string(path).ok()?;
        let rest = stat.get(stat.rfind(')')? + 2..)?;
        let mut it = rest.split_whitespace();
        let state = it.next()?.chars().next()?;
        let ppid = it.next()?.parse().ok()?;
        Some((state, ppid, it.next()?.parse().ok()?))
    }

    /// `(state, pgrp)` of a process from `/proc/<pid>/stat`.
    #[cfg(target_os = "linux")]
    fn stat(path: &std::path::Path) -> Option<(char, i32)> {
        stat_full(path).map(|(state, _, pgrp)| (state, pgrp))
    }

    /// Whether `pid` is still running (zombies count as exited).
    pub fn running(pid: i32) -> bool {
        #[cfg(target_os = "linux")]
        {
            matches!(stat(std::path::Path::new(&format!("/proc/{pid}/stat"))), Some((s, _)) if s != 'Z')
        }
        #[cfg(not(target_os = "linux"))]
        {
            // SAFETY: signal 0 only checks existence (zombies count as alive).
            unsafe { libc::kill(pid, 0) == 0 }
        }
    }

    /// Whether any (non-zombie) process is still in group `pgid`.
    pub fn group_running(pgid: i32) -> bool {
        #[cfg(target_os = "linux")]
        {
            let Ok(dir) = std::fs::read_dir("/proc") else {
                warn_proc_unreadable();
                return false;
            };
            dir.flatten().any(|e| {
                e.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit())
                    && matches!(stat(&e.path().join("stat")), Some((s, g)) if g == pgid && s != 'Z')
            })
        }
        #[cfg(not(target_os = "linux"))]
        {
            // SAFETY: signal 0 only checks existence.
            unsafe { libc::kill(-pgid, 0) == 0 }
        }
    }
}

#[cfg(not(unix))]
mod process_group {
    // rmcp puts the child in a job object on Windows and kills it on drop.
    pub fn kill(_pgid: i32) {}
    pub fn is_ours(_pgid: i32) -> bool {
        false
    }
    pub fn running(_pid: i32) -> bool {
        true
    }
    pub fn group_running(_pgid: i32) -> bool {
        false
    }
}

/// Resolves once process `pid` has exited (never, if unknown).
async fn wait_process_exit(pid: Option<i32>) {
    let Some(pid) = pid else {
        return std::future::pending().await;
    };
    while process_group::running(pid) {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Wait (bounded) until process group `pgid` is empty.
async fn wait_group_exit(pgid: i32, within: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        if !process_group::group_running(pgid) {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Maximum redirects followed per request (same as rmcp's default client).
const MAX_REDIRECTS: usize = 10;

/// The reqwest client for remote MCP servers: a copy of rmcp's private
/// default (`StreamableHttpClientTransport::default_http_client`, rmcp
/// `transport/common/reqwest/streamable_http_client.rs`): no request timeout
/// (calls are bounded by the caller), no idle connection pooling (avoids
/// Delayed-ACK stalls), and only same-origin 307/308 redirects (a 301/302/303
/// would drop the JSON-RPC body; a cross-origin hop would replay the session
/// id, custom headers and the bearer token to another host). Needed because
/// wrapping the client in rmcp's `AuthClient` means building it ourselves.
pub(crate) fn mcp_http_client() -> reqwest::Client {
    let policy = reqwest::redirect::Policy::custom(|attempt| {
        let preserves_body = matches!(
            attempt.status(),
            reqwest::StatusCode::TEMPORARY_REDIRECT | reqwest::StatusCode::PERMANENT_REDIRECT
        );
        let same_origin = attempt
            .previous()
            .first()
            .is_some_and(|original| original.origin() == attempt.url().origin());
        if !preserves_body || !same_origin {
            attempt.stop()
        } else if attempt.previous().len() > MAX_REDIRECTS {
            attempt.error(format!("exceeded {MAX_REDIRECTS} redirects"))
        } else {
            // Paths only: a query string may carry credentials.
            debug!(
                status = %attempt.status(),
                from = attempt.previous().last().map(|url| url.path()).unwrap_or_default(),
                to = attempt.url().path(),
                "following same-origin redirect"
            );
            attempt.follow()
        }
    });
    reqwest::Client::builder()
        .pool_max_idle_per_host(0)
        .redirect(policy)
        .build()
        .unwrap_or_else(|e| {
            warn!("failed to build MCP HTTP client ({e}); using reqwest defaults");
            reqwest::Client::new()
        })
}

/// Streamable HTTP transport for a remote server over `client` (plain
/// [`mcp_http_client`], or rmcp's `AuthClient` around it for OAuth servers).
fn build_http_transport<C: StreamableHttpClient>(
    client: C,
    config: StreamableHttpClientTransportConfig,
) -> StreamableHttpClientTransport<C> {
    StreamableHttpClientTransport::with_client(client, config)
}

/// Map an rmcp auth error from building the OAuth client: errors that need a
/// new sign-in become [`AgenticLoopError::MCPAuthRequired`]; transient ones
/// (network, store) stay connection errors (and are retried).
fn oauth_setup_error(e: AuthError) -> AgenticLoopError {
    match e {
        AuthError::AuthorizationRequired
        | AuthError::TokenRefreshRejected(_)
        | AuthError::AuthorizationServerMismatch { .. }
        | AuthError::TokenExpired => AgenticLoopError::MCPAuthRequired(e.to_string()),
        other => AgenticLoopError::MCPConnectionError(format!("OAuth setup failed: {other}")),
    }
}

/// Forward the MCP server's stderr lines to the `mcp_stderr` tracing target
/// (same routing and level as before the rmcp migration), with the server's
/// configured secrets (env values, secret args, …) redacted. Ends when the
/// child closes stderr (exit / kill).
async fn forward_stderr(
    server_name: String,
    config: Arc<MCPServerConfig>,
    stderr: tokio::process::ChildStderr,
) {
    let mut lines = tokio::io::BufReader::new(stderr).lines();
    loop {
        match lines.next_line().await {
            Ok(Some(line)) => {
                warn!(target: "mcp_stderr", server = %server_name, "{}", redact_secrets(&line, &config))
            }
            Ok(None) => break,
            Err(e) => {
                tracing::error!(server = %server_name, "Error reading MCP server stderr: {e}");
                break;
            }
        }
    }
}

/// Lock-free (for async purposes) snapshot of a server's tools, readable
/// without the connection lock; replaced wholesale whenever the tool list
/// changes (connect, `update_tools`, restart).
pub type ToolsSnapshot = Arc<std::sync::RwLock<Arc<Vec<Tool>>>>;

/// State shared between a connection and the handles cloned out of it.
struct Shared {
    tools: ToolsSnapshot,
    /// Present when the server is configured with `serialize_calls`: tool
    /// calls to it then run one at a time.
    call_lock: Option<Arc<tokio::sync::Mutex<()>>>,
    /// Set when the server rejected our OAuth session mid-session (refresh
    /// rejected / token revoked): calls then fail fast with
    /// [`AgenticLoopError::MCPAuthRequired`] while the cached tool list stays
    /// published. Cleared by a successful (re)connect.
    auth_expired: Arc<AtomicBool>,
    /// Registry status-change channel (set when the connection is registered)
    /// with this server's name, so a mid-session expiry is announced.
    change_notifier: ChangeNotifier,
}

/// `(server name, registry change channel)`, set once on registration.
type ChangeNotifier = Arc<std::sync::OnceLock<(String, tokio::sync::broadcast::Sender<String>)>>;

/// Announce a status change through `notifier`, if registered.
fn notify_change(notifier: &ChangeNotifier) {
    if let Some((name, tx)) = notifier.get() {
        let _ = tx.send(name.clone());
    }
}

/// Shared "OAuth session expired" flag of a connection (see
/// [`MCPConnection::auth_expired_handle`]).
pub type AuthExpiredFlag = Arc<AtomicBool>;

/// Everything needed to run one tool call, cloned out of an
/// [`MCPConnection`] under a brief read lock, so the call itself holds no
/// connection (or registry) lock: concurrent calls don't block each other,
/// and a restart doesn't wait for in-flight calls (they fail fast with
/// "transport closed" when the old session goes away).
pub struct CallHandle {
    peer: Peer<RoleClient>,
    is_http: bool,
    config: Arc<MCPServerConfig>,
    generation: u64,
    call_lock: Option<Arc<tokio::sync::Mutex<()>>>,
    auth_expired: Arc<AtomicBool>,
    change_notifier: ChangeNotifier,
}

/// Permission to dispatch one tool call (see [`CallHandle::acquire`]). Holds
/// the server's serial lock when it is configured with `serialize_calls`;
/// dropping it lets the next queued call go.
pub struct CallPermit {
    _serial: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl CallHandle {
    /// Generation of the session this handle calls into
    /// (see [`MCPConnection::generation`]).
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Call a tool: [`acquire`](Self::acquire) then
    /// [`call_tool_permitted`](Self::call_tool_permitted). With
    /// `serialize_calls`, the wait for the server's previous call is part of
    /// this future (callers timing it should use the two steps instead).
    pub async fn call_tool(
        &self,
        name: String,
        arguments: serde_json::Map<String, serde_json::Value>,
    ) -> Result<CallToolResult> {
        let permit = self.acquire().await;
        self.call_tool_permitted(&permit, name, arguments).await
    }

    /// Wait until a call may be dispatched to this server: with
    /// `serialize_calls`, until the server's previous call (and anything the
    /// caller does while still holding that call's permit, e.g. a restart
    /// decision after a timeout) is done; otherwise immediately. The permit
    /// is shared across restarts of the connection.
    pub async fn acquire(&self) -> CallPermit {
        CallPermit {
            _serial: match &self.call_lock {
                Some(lock) => Some(lock.clone().lock_owned().await),
                None => None,
            },
        }
    }

    /// Call a tool under a permit from [`acquire`](Self::acquire) on a
    /// handle of the same connection. Remote calls are capped at
    /// [`HTTP_REQUEST_TIMEOUT`]; stdio calls are bounded by the caller (agent
    /// loop `tool_call_timeout_secs`). Dropping the future (timeout) makes
    /// rmcp send `notifications/cancelled` for the request.
    pub async fn call_tool_permitted(
        &self,
        _permit: &CallPermit,
        name: String,
        arguments: serde_json::Map<String, serde_json::Value>,
    ) -> Result<CallToolResult> {
        if self.auth_expired.load(Ordering::Relaxed) {
            return Err(AgenticLoopError::MCPAuthRequired(
                "the server's OAuth session expired; reconnect (sign in again) to use its tools".into(),
            ));
        }
        let params = CallToolRequestParams::new(name).with_arguments(arguments);
        let result = if self.is_http {
            match tokio::time::timeout(HTTP_REQUEST_TIMEOUT, self.peer.call_tool(params)).await {
                Ok(r) => r,
                Err(_) => {
                    return Err(AgenticLoopError::MCPConnectionError(format!(
                        "Timed out after {}s calling tool",
                        HTTP_REQUEST_TIMEOUT.as_secs()
                    )));
                }
            }
        } else {
            self.peer.call_tool(params).await
        };
        result.map_err(|e| {
            if e.is_authorization_required() {
                if !self.auth_expired.swap(true, Ordering::Relaxed) {
                    notify_change(&self.change_notifier);
                }
                return AgenticLoopError::MCPAuthRequired(
                    "the server rejected the OAuth session; sign in again".into(),
                );
            }
            AgenticLoopError::MCPConnectionError(redact_secrets(
                &format!("Failed to call tool: {}", error_chain(&e)),
                &self.config,
            ))
        })
    }
}

/// MCP Connection manages a connection to a single MCP server
pub struct MCPConnection {
    server_name: String,
    // Shared (pointer-sized): `MCPConnection` is moved through enums in the
    // registry (clippy::large_enum_variant) and cloned into call handles.
    config: Arc<MCPServerConfig>,
    client: Option<McpClient>,
    tools: Vec<Tool>,
    shared: Arc<Shared>,
    /// Session generation: bumped on every successful connect and on every
    /// restart attempt. Lets concurrent timeouts on the same session agree
    /// on a single restart ([`restart_if_generation`](Self::restart_if_generation)).
    generation: u64,
    /// Process group of the current stdio child, while it may be alive.
    child_pgid: Option<i32>,
    /// Lifecycle that worked last time (in memory only), tried first on
    /// reconnect to skip the Auto probe.
    lifecycle_hint: Option<Box<ClientLifecycleMode>>,
    /// OAuth token store; when it holds tokens for this server (or the
    /// config has `auth`), HTTP requests go through rmcp's `AuthClient`.
    token_store: Option<FileTokenStore>,
    /// Raw `WWW-Authenticate` challenge of the last 401/403 (not secret:
    /// `resource_metadata` URL, `scope`, `error`), for the OAuth flow.
    auth_challenge: Option<String>,
    /// Whether the last connect attempt used stored OAuth tokens.
    used_oauth: bool,
}

impl Drop for MCPConnection {
    /// Last-resort cleanup: SIGKILL the stdio server's whole process group.
    /// Synchronous on purpose: rmcp's own kill-on-drop is a spawned task that
    /// never runs if the runtime is shutting down (orphaning grandchildren).
    fn drop(&mut self) {
        self.kill_child_group();
    }
}

impl MCPConnection {
    /// Create a new MCP connection for the given server configuration
    pub fn new(server_name: String, config: MCPServerConfig) -> Self {
        Self {
            server_name,
            shared: Arc::new(Shared {
                tools: Arc::new(std::sync::RwLock::new(Arc::new(Vec::new()))),
                call_lock: config
                    .serialize_calls
                    .then(|| Arc::new(tokio::sync::Mutex::new(()))),
                auth_expired: Arc::new(AtomicBool::new(false)),
                change_notifier: Arc::new(std::sync::OnceLock::new()),
            }),
            config: Arc::new(config),
            client: None,
            tools: Vec::new(),
            generation: 0,
            child_pgid: None,
            lifecycle_hint: None,
            token_store: None,
            auth_challenge: None,
            used_oauth: false,
        }
    }

    /// Use `store` for OAuth tokens (remote servers).
    pub fn with_token_store(mut self, store: Option<FileTokenStore>) -> Self {
        self.token_store = store;
        self
    }

    /// `WWW-Authenticate` challenge of the last authorization failure.
    pub fn auth_challenge(&self) -> Option<&str> {
        self.auth_challenge.as_deref()
    }

    /// Whether the last connect attempt authenticated with stored OAuth
    /// tokens (an auth failure then means the session expired, rather than
    /// that the server needs a first sign-in).
    pub fn used_oauth(&self) -> bool {
        self.used_oauth
    }

    /// Announce mid-session status changes (OAuth session expired) on the
    /// registry's change channel. Set once; later calls are ignored.
    pub fn set_change_notifier(&self, tx: tokio::sync::broadcast::Sender<String>) {
        let _ = self.shared.change_notifier.set((self.server_name.clone(), tx));
    }

    /// Shared flag set when the OAuth session is rejected mid-session.
    pub fn auth_expired_handle(&self) -> AuthExpiredFlag {
        self.shared.auth_expired.clone()
    }

    /// Connect to the MCP server.
    ///
    /// Stdio servers are spawned as a child process; remote servers are reached
    /// over Streamable HTTP (with optional static `headers`). Not time-bounded
    /// by itself; prefer [`connect_and_list`](Self::connect_and_list).
    pub async fn connect(&mut self) -> Result<&mut Self> {
        let result = match self.config.transport()? {
            McpTransport::Stdio => self.connect_stdio().await,
            McpTransport::StreamableHttp => self.connect_http().await,
        };
        result.map_err(|e| self.redact_error(e))?;
        self.shared.auth_expired.store(false, Ordering::Relaxed);
        self.generation += 1;
        info!(server = %self.server_name, "Successfully connected to MCP server");
        Ok(self)
    }

    /// Current session generation (0 = never connected). Changes on every
    /// successful connect and every restart attempt.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Handle to this server's tools snapshot (shared, updated in place).
    pub fn tools_handle(&self) -> ToolsSnapshot {
        self.shared.tools.clone()
    }

    /// Replace the tool list (and publish it to the snapshot).
    fn set_tools(&mut self, tools: Vec<Tool>) {
        let snapshot = Arc::new(tools.clone());
        self.tools = tools;
        match self.shared.tools.write() {
            Ok(mut guard) => *guard = snapshot,
            Err(poisoned) => *poisoned.into_inner() = snapshot,
        }
    }

    /// A [`CallHandle`] for the current session (see there for why calls
    /// should go through it rather than hold the connection lock).
    pub fn call_handle(&self) -> Result<CallHandle> {
        let client = self.connected_client()?;
        Ok(CallHandle {
            peer: client.peer().clone(),
            is_http: self.is_http(),
            config: self.config.clone(),
            generation: self.generation,
            call_lock: self.shared.call_lock.clone(),
            auth_expired: self.shared.auth_expired.clone(),
            change_notifier: self.shared.change_notifier.clone(),
        })
    }

    /// Restart unless the session already changed since `expected` (another
    /// caller restarted it, or is doing so): returns whether this call
    /// restarted. Concurrent timeouts on one session thus cause exactly one
    /// restart.
    pub async fn restart_if_generation(&mut self, expected: u64) -> Result<bool> {
        if self.generation != expected {
            debug!(server = %self.server_name, expected, current = self.generation, "MCP server already restarted");
            return Ok(false);
        }
        self.restart().await.map(|_| true)
    }

    /// Startup bound for this connection's transport.
    pub fn init_timeout(&self) -> Duration {
        if self.is_http() { HTTP_INIT_TIMEOUT } else { STDIO_INIT_TIMEOUT }
    }

    /// Connect and list tools within [`init_timeout`](Self::init_timeout).
    /// On timeout the half-started client (and a stdio server's process
    /// group) is torn down before the error is returned.
    pub async fn connect_and_list(&mut self) -> Result<()> {
        let bound = self.init_timeout();
        let result = tokio::time::timeout(bound, async {
            self.connect().await?;
            self.update_tools().await?;
            Ok::<(), AgenticLoopError>(())
        })
        .await;
        match result {
            Ok(r) => r,
            Err(_) => {
                self.client = None;
                self.kill_child_group();
                if !self.is_http() {
                    warn!(
                        server = %self.server_name,
                        timeout_secs = bound.as_secs(),
                        "MCP server did not start in time; a first-run package download (npx/uvx) \
                         may exceed the {}s startup limit. Failed servers are retried in the background.",
                        bound.as_secs()
                    );
                }
                Err(AgenticLoopError::MCPConnectionError(if self.is_http() {
                    format!("Timed out after {}s connecting to remote MCP server", bound.as_secs())
                } else {
                    format!("Timed out after {}s starting MCP server", bound.as_secs())
                }))
            }
        }
    }

    /// Resolved transport of this connection's config.
    pub fn transport(&self) -> Result<McpTransport> {
        self.config.transport()
    }

    /// Scrub URL secrets, header values, the client secret, env values and
    /// secret args from an error message before it is logged, stored or
    /// returned.
    pub fn redact_message(&self, message: &str) -> String {
        redact_secrets(message, &self.config)
    }

    fn redact_error(&self, e: AgenticLoopError) -> AgenticLoopError {
        match e {
            AgenticLoopError::MCPConnectionError(msg) => {
                AgenticLoopError::MCPConnectionError(self.redact_message(&msg))
            }
            AgenticLoopError::MCPAuthRequired(msg) => {
                AgenticLoopError::MCPAuthRequired(self.redact_message(&msg))
            }
            other => other,
        }
    }

    fn is_http(&self) -> bool {
        matches!(self.config.transport(), Ok(McpTransport::StreamableHttp))
    }

    /// SIGKILL the current stdio child's process group, if any and if it is
    /// still provably ours (see `process_group::is_ours`): a group whose
    /// leader already exited and was reaped (e.g. the server quit by itself
    /// and rmcp closed the transport) is never signalled. Clears the stored
    /// id either way. Returns whether a signal was sent.
    fn kill_child_group(&mut self) -> bool {
        match self.child_pgid.take() {
            Some(pgid) if process_group::is_ours(pgid) => {
                process_group::kill(pgid);
                true
            }
            _ => false,
        }
    }

    /// Spawn the configured command as a child process with piped stdio.
    fn spawn_stdio(&mut self) -> Result<TokioChildProcess> {
        // Never leave a previous child behind.
        self.kill_child_group();
        let command = self.config.command.clone().unwrap_or_default();
        debug!(
            server = %self.server_name,
            command = %command,
            "Starting MCP server process"
        );

        // `env` entries are layered over the inherited environment (no
        // env_clear), as before the rmcp migration.
        let mut cmd = tokio::process::Command::new(&command);
        cmd.args(&self.config.args)
            .envs(&self.config.env)
            // Belt and braces: rmcp also kills the child (and its process
            // group) when the transport is dropped.
            .kill_on_drop(true);

        let (transport, stderr) = TokioChildProcess::builder(cmd)
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                AgenticLoopError::MCPConnectionError(format!(
                    "Failed to create stdio transport: {}",
                    e
                ))
            })?;
        self.child_pgid = transport.id().and_then(|id| i32::try_from(id).ok());
        if let Some(stderr) = stderr {
            tokio::spawn(forward_stderr(
                self.server_name.clone(),
                self.config.clone(),
                stderr,
            ));
        }
        Ok(transport)
    }

    /// One stdio startup attempt with the given lifecycle. On failure the
    /// attempt's process group is killed and (bounded) waited for, so a
    /// retry never overlaps with the previous child.
    async fn stdio_attempt(
        &mut self,
        mode: ClientLifecycleMode,
    ) -> std::result::Result<McpClient, StdioAttemptError> {
        let transport = self.spawn_stdio().map_err(StdioAttemptError::Spawn)?;
        let pid = self.child_pgid;
        let serve = LunaClientHandler.serve_with_lifecycle(transport, mode);
        tokio::pin!(serve);
        let result = tokio::select! {
            r = &mut serve => r.map_err(|e| StdioAttemptError::Init(Box::new(e))),
            _ = wait_process_exit(pid) => {
                match tokio::time::timeout(LEADER_EXIT_GRACE, &mut serve).await {
                    Ok(r) => r.map_err(|e| StdioAttemptError::Init(Box::new(e))),
                    Err(_) => Err(StdioAttemptError::LeaderExited),
                }
            }
        };
        if result.is_err() {
            self.kill_attempt_group().await;
        }
        result
    }

    /// Kill the current attempt's process group (if still ours) and wait
    /// (bounded) until it is gone, so a retry never overlaps with it.
    async fn kill_attempt_group(&mut self) {
        let pgid = self.child_pgid;
        if self.kill_child_group()
            && let Some(pgid) = pgid
            && !wait_group_exit(pgid, RESPAWN_GROUP_EXIT_WAIT).await
        {
            warn!(server = %self.server_name, pgid, "MCP server process group still alive after kill");
        }
    }

    async fn connect_stdio(&mut self) -> Result<()> {
        if let Some(mode) = self.lifecycle_hint.take() {
            match tokio::time::timeout(HINT_ATTEMPT_TIMEOUT, self.stdio_attempt((*mode).clone())).await {
                Ok(Ok(client)) => {
                    self.lifecycle_hint = Some(mode);
                    self.client = Some(client);
                    return Ok(());
                }
                Ok(Err(StdioAttemptError::Spawn(e))) => return Err(e),
                Ok(Err(e)) => warn!(
                    server = %self.server_name,
                    error = %self.redact_message(&e.message()),
                    "Reconnecting with the previously negotiated MCP lifecycle failed; renegotiating"
                ),
                Err(_) => {
                    // Cancelled mid-attempt: its child is still running.
                    self.kill_attempt_group().await;
                    warn!(
                        server = %self.server_name,
                        timeout_secs = HINT_ATTEMPT_TIMEOUT.as_secs(),
                        "Reconnecting with the previously negotiated MCP lifecycle timed out; renegotiating"
                    );
                }
            }
        }

        let client = match self.stdio_attempt(lifecycle_mode()).await {
            Ok(client) => client,
            Err(StdioAttemptError::Spawn(e)) => return Err(e),
            Err(auto_err) => {
                let auto_msg = auto_err.message();
                let Some(mode) = stdio_fallback_mode(&auto_err) else {
                    return Err(AgenticLoopError::MCPConnectionError(format!(
                        "Failed to start MCP client: {}",
                        auto_msg
                    )));
                };
                // The first child is gone (killed above); start a fresh one
                // with an explicit lifecycle.
                warn!(
                    server = %self.server_name,
                    error = %self.redact_message(&auto_msg),
                    fallback = ?mode,
                    "MCP protocol auto-negotiation failed; retrying with an explicit lifecycle"
                );
                match self.stdio_attempt(mode).await {
                    Ok(client) => client,
                    Err(StdioAttemptError::Spawn(e)) => return Err(e),
                    Err(e) => {
                        return Err(AgenticLoopError::MCPConnectionError(format!(
                            "Failed to start MCP client: {} (after auto-negotiation failed: {})",
                            e.message(),
                            auto_msg
                        )));
                    }
                }
            }
        };

        self.lifecycle_hint = negotiated_mode(&client).map(Box::new);
        self.client = Some(client);
        Ok(())
    }

    /// Transport config (URL + static headers) for a remote server.
    fn http_transport_config(&self) -> Result<StreamableHttpClientTransportConfig> {
        let url = self.config.url.clone().unwrap_or_default();
        let mut headers = HashMap::with_capacity(self.config.headers.len());
        for (name, value) in &self.config.headers {
            // Never include header values in errors.
            let header_name = http::HeaderName::from_bytes(name.as_bytes()).map_err(|_| {
                AgenticLoopError::MCPConnectionError(format!("Invalid header name '{}'", name))
            })?;
            let header_value = http::HeaderValue::from_str(value).map_err(|_| {
                AgenticLoopError::MCPConnectionError(format!(
                    "Invalid value for header '{}'",
                    name
                ))
            })?;
            headers.insert(header_name, header_value);
        }
        Ok(StreamableHttpClientTransportConfig::with_uri(url).custom_headers(headers))
    }

    async fn connect_http(&mut self) -> Result<()> {
        let url = self.config.url.clone().unwrap_or_default();
        // Never log header values (names only) or URL secrets.
        let header_names: Vec<&str> = self.config.headers.keys().map(String::as_str).collect();
        debug!(
            server = %self.server_name,
            url = %redact_url(&url),
            headers = ?header_names,
            "Connecting to remote MCP server (Streamable HTTP)"
        );
        self.auth_challenge = None;
        self.used_oauth = false;

        let account = match &self.token_store {
            Some(store) => store
                .account(&self.server_name, None)
                .await
                .map_err(|e| AgenticLoopError::MCPConnectionError(format!("OAuth token store: {e}")))?
                .filter(|rec| rec.has_tokens()),
            None => None,
        };
        let transport_config = self.http_transport_config()?;
        match account {
            Some(account) => {
                self.used_oauth = true;
                let client = self.oauth_client(account).await?;
                self.serve_http(client, transport_config).await
            }
            None if self.config.auth.is_some() => Err(AgenticLoopError::MCPAuthRequired(
                "sign-in required: no OAuth token stored for this server".into(),
            )),
            None => self.serve_http(mcp_http_client(), transport_config).await,
        }
    }

    /// rmcp `AuthClient` for a server with stored tokens: discovery (PRM /
    /// AS metadata, so the RFC 8707 `resource` matches the sign-in), then the
    /// client registration the tokens were issued to (with its secret, if
    /// any). Bearer tokens are then attached per request, refreshed when
    /// (nearly) expired, and a 401 is retried once after a refresh (rmcp
    /// `transport/common/auth/streamable_http_client.rs`).
    async fn oauth_client(
        &self,
        account: crate::mcp_oauth::store::AccountRecord,
    ) -> Result<AuthClient<reqwest::Client>> {
        let Some(store) = self.token_store.clone() else {
            return Err(AgenticLoopError::MCPConnectionError("no OAuth token store".into()));
        };
        let url = self.config.url.clone().unwrap_or_default();
        let Some(creds) = account.credentials.clone() else {
            return Err(AgenticLoopError::MCPAuthRequired("no OAuth token stored".into()));
        };
        let mut manager = AuthorizationManager::new(url.as_str()).await.map_err(oauth_setup_error)?;
        manager.set_credential_store(store.credential_store(&self.server_name, creds.issuer.clone()));
        let resolution = manager.resolve_metadata().await.map_err(oauth_setup_error)?;
        let server_id = resolution
            .metadata
            .issuer
            .clone()
            .unwrap_or_else(|| resolution.metadata.token_endpoint.clone());
        if creds.issuer.as_deref() != Some(server_id.as_str()) {
            // Tokens were minted by another authorization server.
            return Err(AgenticLoopError::MCPAuthRequired(
                "the server now uses a different authorization server; sign in again".into(),
            ));
        }
        let registration = account.registration_for_client(&creds.client_id);
        let mut metadata = resolution.metadata;
        // Refresh with the token-endpoint auth method agreed at registration.
        crate::mcp_oauth::flow::pin_token_endpoint_auth_method(
            &mut metadata,
            registration.and_then(|r| r.token_endpoint_auth_method.as_deref()),
        );
        manager.set_metadata(metadata);
        let secret = match registration {
            Some(r) => crate::mcp_oauth::flow::client_secret_for(r, &self.config),
            None => self
                .config
                .auth
                .as_ref()
                .filter(|a| a.client_id.as_deref() == Some(creds.client_id.as_str()))
                .and_then(|a| a.client_secret.clone()),
        };
        let redirect = registration
            .and_then(|r| r.redirect_uris.first().cloned())
            .unwrap_or_else(|| url.clone());
        let mut client_config = OAuthClientConfig::new(creds.client_id.clone(), redirect);
        if let Some(secret) = secret {
            client_config = client_config.with_client_secret(secret);
        }
        manager.configure_client(client_config).map_err(oauth_setup_error)?;
        Ok(AuthClient::new(mcp_http_client(), manager))
    }

    /// Run the MCP handshake over `client` (remembered lifecycle first,
    /// then Auto negotiation).
    async fn serve_http<C: StreamableHttpClient + Sync>(
        &mut self,
        client: C,
        transport_config: StreamableHttpClientTransportConfig,
    ) -> Result<()> {
        if let Some(mode) = self.lifecycle_hint.take() {
            let transport = build_http_transport(client.clone(), transport_config.clone());
            let attempt = LunaClientHandler.serve_with_lifecycle(transport, (*mode).clone());
            match tokio::time::timeout(HINT_ATTEMPT_TIMEOUT, attempt).await {
                Ok(Ok(client)) => {
                    self.lifecycle_hint = Some(mode);
                    self.client = Some(client);
                    return Ok(());
                }
                Ok(Err(e)) if e.is_authorization_required() => {
                    self.auth_challenge = e.auth_challenge().map(str::to_string);
                    return Err(AgenticLoopError::MCPAuthRequired(init_error_message(&e)));
                }
                Ok(Err(e)) => warn!(
                    server = %self.server_name,
                    error = %self.redact_message(&init_error_message(&e)),
                    "Reconnecting with the previously negotiated MCP lifecycle failed; renegotiating"
                ),
                Err(_) => warn!(
                    server = %self.server_name,
                    timeout_secs = HINT_ATTEMPT_TIMEOUT.as_secs(),
                    "Reconnecting with the previously negotiated MCP lifecycle timed out; renegotiating"
                ),
            }
        }

        let transport = build_http_transport(client, transport_config);
        let client = match LunaClientHandler
            .serve_with_lifecycle(transport, lifecycle_mode())
            .await
        {
            Ok(client) => client,
            Err(e) if e.is_authorization_required() => {
                // Keep "authorization required" typed (drives NeedsAuth /
                // AuthExpired) and remember the challenge for the OAuth flow.
                self.auth_challenge = e.auth_challenge().map(str::to_string);
                return Err(AgenticLoopError::MCPAuthRequired(match e.auth_challenge() {
                    Some(challenge) => format!("WWW-Authenticate: {}", challenge),
                    None => init_error_message(&e),
                }));
            }
            Err(e) => {
                return Err(AgenticLoopError::MCPConnectionError(format!(
                    "Failed to connect to remote MCP server: {}",
                    init_error_message(&e)
                )));
            }
        };

        self.lifecycle_hint = negotiated_mode(&client).map(Box::new);
        self.client = Some(client);
        Ok(())
    }

    /// Disconnect from the MCP server: graceful close for at most 1.5s, then
    /// SIGKILL whatever is left of a stdio server's process group.
    pub async fn disconnect(&mut self) -> Result<()> {
        self.shutdown_within(CLOSE_TIMEOUT).await
    }

    /// Like [`disconnect`](Self::disconnect) with an explicit graceful-close
    /// budget (use [`GRACEFUL_SHUTDOWN_TIMEOUT`] to let rmcp's full stdio
    /// shutdown sequence run).
    pub async fn shutdown_within(&mut self, graceful: Duration) -> Result<()> {
        let mut result = Ok(());
        let mut closed = false;
        if let Some(mut client) = self.client.take() {
            debug!(server = %self.server_name, "Disconnecting from MCP server");
            match client.close_with_timeout(graceful).await {
                Ok(Some(_)) => closed = true,
                Ok(None) => {
                    warn!(server = %self.server_name, "MCP client close timed out; killing server");
                }
                Err(e) => {
                    result = Err(AgenticLoopError::MCPConnectionError(format!(
                        "Failed to shut down MCP client: {}",
                        e
                    )));
                }
            }
        }
        if closed {
            // rmcp's graceful shutdown already waited for (or killed) the
            // child and its group; the group id may be reused now.
            self.child_pgid = None;
        } else {
            self.kill_child_group();
        }
        result
    }

    /// Restart the MCP server: best-effort shutdown of the existing child,
    /// then reconnect and rediscover tools.
    ///
    /// Bounded as a whole: the shutdown phase by a short timeout (a wedged
    /// child, e.g. one that timed out mid tool-call, is killed), the
    /// reconnect by [`init_timeout`](Self::init_timeout).
    pub async fn restart(&mut self) -> Result<&mut Self> {
        info!(server = %self.server_name, "Restarting MCP server");

        // Best-effort disconnect; ignore errors and timeouts so a hung server
        // cannot block the reconnect.
        if self.client.is_some() || self.child_pgid.is_some() {
            match tokio::time::timeout(Duration::from_secs(2), self.disconnect()).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    warn!(server = %self.server_name, error = %e, "disconnect during restart failed; continuing");
                }
                Err(_) => {
                    warn!(server = %self.server_name, "disconnect during restart timed out; dropping client");
                }
            }
        }
        // Make sure state is clean even if disconnect timed out / failed.
        self.client = None;
        self.kill_child_group();
        // The last-known tool list stays published while restarting, so
        // calls routed meanwhile wait for this connection (bounded by the
        // caller) and then go to the new session, instead of failing with
        // "tool not found". `connect_and_list` replaces it on success.
        // A restart attempt always starts a new generation, even if it fails,
        // so other callers waiting to restart the same session skip it.
        self.generation += 1;

        if let Err(e) = self.connect_and_list().await {
            // Not connected any more: stop advertising its tools (the
            // registry also unregisters it, see `restart_shared`).
            self.set_tools(Vec::new());
            return Err(e);
        }
        info!(server = %self.server_name, "MCP server restarted");
        Ok(self)
    }

    /// Get a reference to the MCP client (if connected)
    pub fn client(&self) -> Option<&McpClient> {
        self.client.as_ref()
    }

    /// Get the server name
    pub fn server_name(&self) -> &str {
        &self.server_name
    }

    fn connected_client(&self) -> Result<&McpClient> {
        self.client.as_ref().ok_or_else(|| {
            AgenticLoopError::MCPConnectionError(format!(
                "MCP server '{}' is not connected",
                self.server_name
            ))
        })
    }

    /// Fetch the tools list (all pages) from the MCP server, bounded by
    /// [`HTTP_LIST_TOOLS_TIMEOUT`] / [`STDIO_LIST_TOOLS_TIMEOUT`] (rmcp has no
    /// default request timeout).
    pub async fn update_tools(&mut self) -> Result<&mut Self> {
        let client = self.connected_client()?;
        let bound = if self.is_http() { HTTP_LIST_TOOLS_TIMEOUT } else { STDIO_LIST_TOOLS_TIMEOUT };
        let listed = match tokio::time::timeout(bound, client.list_all_tools()).await {
            Ok(r) => r,
            Err(_) => {
                return Err(AgenticLoopError::MCPConnectionError(format!(
                    "Timed out after {}s listing tools",
                    bound.as_secs()
                )));
            }
        };
        match listed {
            Ok(tools) => {
                self.set_tools(tools);
                Ok(self)
            }
            Err(e) if e.is_authorization_required() => {
                self.auth_challenge = e.auth_challenge().map(str::to_string);
                if self.used_oauth && !self.shared.auth_expired.swap(true, Ordering::Relaxed) {
                    notify_change(&self.shared.change_notifier);
                }
                Err(AgenticLoopError::MCPAuthRequired("tools/list: authorization required".into()))
            }
            Err(e) => {
                let msg = redact_secrets(
                    &format!("Failed to get tools list: {}", error_chain(&e)),
                    &self.config,
                );
                tracing::error!("Failed to get tools list for server '{}': {}", self.server_name, msg);
                Err(AgenticLoopError::MCPConnectionError(msg))
            }
        }
    }

    /// Tools discovered by the last [`update_tools`](Self::update_tools).
    pub fn tools(&self) -> &Vec<Tool> {
        &self.tools
    }

    /// Call a tool on the current session (see [`CallHandle::call_tool`]).
    /// Holds `&self` for the whole call; callers sharing the connection
    /// should prefer [`call_handle`](Self::call_handle) and drop their lock.
    pub async fn call_tool(
        &self,
        name: String,
        arguments: serde_json::Map<String, serde_json::Value>,
    ) -> Result<CallToolResult> {
        self.call_handle()?.call_tool(name, arguments).await
    }
}


#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    //WARNING: This test will run "npx -y @modelcontextprotocol/server-everything@latest" -
    //It will fail if npx is not installed or not in the path!
    //NOTE: connects with rmcp's Auto lifecycle (2026-07-28 server/discover, falling back
    //to the legacy initialize handshake), so both protocol eras are supported.
    #[tokio::test]
    #[ignore = "integration test: spawns a real `npx @modelcontextprotocol/server-everything` \
                (requires npx on PATH + network to fetch the package). \
                Run manually with `cargo test -p agentic-loop -- --ignored`."]
    async fn test_mcp_tool_flow() {
        //Step 1: Connect to the MCP server
        let mut mcp_connection = MCPConnection::new("test_mcp_server".into(), MCPServerConfig {
            command: Some("npx".into()),
            args: vec!["-y".into(), "@modelcontextprotocol/server-everything@latest".into()],
            env: HashMap::new(),
            ..Default::default()
        });
        mcp_connection.connect().await.unwrap();

        //Step 2: Get the tools list
        mcp_connection.update_tools().await.unwrap();
        let tools = mcp_connection.tools();
        assert!(!tools.is_empty(), "Tools list should not be empty for server-everything");
        assert!(tools.iter().any(|tool| tool.name == "get-sum"), "get-sum tool should be available");

        //Step 3: Call the tool — 100 + 28 = 128
        let tool_result = mcp_connection.call_tool(
            "get-sum".into(),
            serde_json::json!({"a": 100, "b": 28}).as_object().unwrap().clone()).await.unwrap();
        assert_ne!(tool_result.is_error, Some(true), "Tool call should not return an error");
        let text = tool_result.content.first().unwrap().as_text().unwrap().text.clone();
        assert!(text.contains("128"), "get-sum(100, 28) should return 128, got: {text}");

        //Step 4: Invalid arguments (missing "b") should surface as an error —
        //either a JSON-RPC error or a tool result flagged with is_error.
        let bad_result = mcp_connection.call_tool(
            "get-sum".into(),
            serde_json::json!({"a": 100}).as_object().unwrap().clone()).await;
        // A JSON-RPC error response (Err) is equally acceptable here.
        if let Ok(r) = bad_result {
            assert_eq!(r.is_error, Some(true), "Tool call with missing args should return an error");
        }
    }

    #[tokio::test]
    #[ignore = "integration test: connects to the public DeepWiki MCP server over the \
                network (https://mcp.deepwiki.com/mcp). Run manually with \
                `cargo test -p agentic-loop -- --ignored test_remote_deepwiki_list_tools`."]
    async fn test_remote_deepwiki_list_tools() {
        let mut conn = MCPConnection::new("deepwiki".into(), MCPServerConfig {
            url: Some("https://mcp.deepwiki.com/mcp".into()),
            transport: Some("http".into()),
            ..Default::default()
        });
        conn.connect().await.expect("connect to DeepWiki");
        conn.update_tools().await.expect("list DeepWiki tools");
        let names: Vec<_> = conn.tools().iter().map(|t| t.name.clone()).collect();
        assert!(!names.is_empty(), "DeepWiki should expose tools");
        assert!(names.iter().any(|n| n.contains("wiki")), "unexpected tools: {names:?}");
        conn.disconnect().await.ok();
    }

    #[tokio::test]
    async fn test_http_with_auth_and_no_token_needs_sign_in() {
        // OAuth configured but nothing stored: no network, typed auth error.
        let mut conn = MCPConnection::new("oauth".into(), MCPServerConfig {
            url: Some("https://example.invalid/mcp".into()),
            auth: Some(crate::mcp_config::model::McpAuthSettings::default()),
            ..Default::default()
        });
        let err = conn.connect().await.err().expect("must fail");
        assert!(matches!(err, AgenticLoopError::MCPAuthRequired(_)), "{err}");
        assert!(err.to_string().contains("sign-in required"), "{err}");
    }

    // ---- Tester-added (PR1 verification) ----

    #[tokio::test]
    #[ignore = "integration test: live tool call against public DeepWiki MCP over Streamable HTTP. \
                Run with `cargo test -p agentic-loop -- --ignored test_remote_deepwiki_tool_call`."]
    async fn test_remote_deepwiki_tool_call() {
        let mut conn = MCPConnection::new("deepwiki".into(), MCPServerConfig {
            url: Some("https://mcp.deepwiki.com/mcp".into()),
            transport: Some("streamable_http".into()),
            ..Default::default()
        });
        conn.connect().await.expect("connect to DeepWiki");
        conn.update_tools().await.expect("list tools");
        let names: Vec<_> = conn.tools().iter().map(|t| t.name.clone()).collect();
        assert!(names.iter().any(|n| n == "read_wiki_structure"), "{names:?}");
        let r = conn
            .call_tool(
                "read_wiki_structure".into(),
                serde_json::json!({"repoName": "modelcontextprotocol/rust-sdk"})
                    .as_object().unwrap().clone(),
            )
            .await
            .expect("tool call");
        assert_ne!(r.is_error, Some(true), "tool error: {r:?}");
        let text = r.content.first().unwrap().as_text().unwrap().text.clone();
        assert!(!text.trim().is_empty());
        conn.disconnect().await.ok();
    }

    #[tokio::test]
    #[ignore = "integration test: live tool call against public Context7 MCP (no key, anonymous \
                tier). Run with `cargo test -p agentic-loop -- --ignored test_remote_context7_tool_call`."]
    async fn test_remote_context7_tool_call() {
        let mut conn = MCPConnection::new("context7".into(), MCPServerConfig {
            url: Some("https://mcp.context7.com/mcp".into()),
            // Static header path: harmless custom header must not break the session.
            headers: HashMap::from([("X-Luna-Test".to_string(), "1".to_string())]),
            ..Default::default()
        });
        conn.connect().await.expect("connect to Context7");
        conn.update_tools().await.expect("list tools");
        let names: Vec<_> = conn.tools().iter().map(|t| t.name.clone()).collect();
        assert!(names.iter().any(|n| n == "resolve-library-id"), "{names:?}");
        let r = conn
            .call_tool(
                "resolve-library-id".into(),
                serde_json::json!({"libraryName": "tokio", "query": "tokio async runtime"})
                    .as_object().unwrap().clone(),
            )
            .await
            .expect("tool call");
        assert_ne!(r.is_error, Some(true), "tool error: {r:?}");
        let text = r.content.first().unwrap().as_text().unwrap().text.clone();
        assert!(text.to_lowercase().contains("tokio"), "{text}");
        conn.disconnect().await.ok();
    }

    #[tokio::test]
    async fn test_http_unreachable_fails_cleanly() {
        let mut conn = MCPConnection::new("dead".into(), MCPServerConfig {
            url: Some("http://127.0.0.1:1/mcp".into()),
            headers: HashMap::from([("Authorization".to_string(), "Bearer LEAKME".to_string())]),
            ..Default::default()
        });
        // The failure may surface at connect (rmcp's startup handshake) or at
        // the first request; the registry calls `update_tools` right after
        // `connect`, mirroring `init_server`.
        let res = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            conn.connect().await?;
            conn.update_tools().await.map(|_| ())
        })
        .await
        .expect("connect+list_tools to closed port must not hang");
        let err = res.expect_err("must fail").to_string();
        assert!(!err.contains("LEAKME"), "{err}");
    }

    /// A legacy stdio server that exits on the Auto `server/discover` probe
    /// (instead of answering with an error, as older rmcp / Python SDK
    /// servers do) must still connect via the respawn + `initialize` fallback.
    #[cfg(unix)]
    #[tokio::test]
    async fn test_stdio_legacy_server_dying_on_discover_falls_back_to_initialize() {
        let script = r#"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"server/discover"'*) echo "expect initialized request" >&2; exit 1 ;;
    *'"initialize"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"legacy-sh","version":"0"}}}\n' "$id" ;;
    *'"tools/list"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"echo","inputSchema":{"type":"object"}}]}}\n' "$id" ;;
    *'"tools/call"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"legacy-ok"}]}}\n' "$id" ;;
  esac
done
"#;
        let mut conn = MCPConnection::new("legacy_sh".into(), MCPServerConfig {
            command: Some("sh".into()),
            args: vec!["-c".into(), script.into()],
            ..Default::default()
        });
        tokio::time::timeout(std::time::Duration::from_secs(20), async {
            conn.connect().await.expect("connect via legacy fallback");
            conn.update_tools().await.expect("list tools");
        })
        .await
        .expect("must not hang");
        assert_eq!(conn.tools().len(), 1);
        let r = conn.call_tool("echo".into(), serde_json::Map::new()).await.expect("call");
        assert_eq!(r.content.first().unwrap().as_text().unwrap().text, "legacy-ok");
        conn.disconnect().await.expect("disconnect");
        assert!(conn.client().is_none());
    }

    /// M1: once a stdio server has exited by itself (and rmcp has closed the
    /// transport and reaped it), its stale process-group id must never be
    /// signalled, by disconnect or by drop.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn no_group_kill_after_server_exited_by_itself() {
        let script = r#"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"server/discover"'*) printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32601,"message":"nf"}}\n' "$id" ;;
    *'"initialize"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"quitter","version":"0"}}}\n' "$id" ;;
    *'"tools/list"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"quit","inputSchema":{"type":"object"}}]}}\n' "$id" ;;
    *'"tools/call"'*) exit 0 ;;
  esac
done
"#;
        let cfg = MCPServerConfig {
            command: Some("sh".into()),
            args: vec!["-c".into(), script.into()],
            ..Default::default()
        };
        // Live server: the group is ours and would be signalled.
        let mut live = MCPConnection::new("live".into(), cfg.clone());
        live.connect_and_list().await.expect("connect");
        let pgid = live.child_pgid.expect("pgid recorded");
        assert!(process_group::is_ours(pgid));
        live.disconnect().await.unwrap();
        assert!(live.child_pgid.is_none(), "clean close must clear the pgid");

        // Server quits by itself; afterwards nothing may be signalled.
        let mut conn = MCPConnection::new("quitter".into(), cfg);
        conn.connect_and_list().await.expect("connect");
        let pgid = conn.child_pgid.expect("pgid recorded");
        let _ = conn.call_tool("quit".into(), serde_json::Map::new()).await;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while process_group::is_ours(pgid) && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(!process_group::is_ours(pgid), "exited + reaped server must not count as ours");
        let mut probe = MCPConnection::new("probe".into(), MCPServerConfig::default());
        probe.child_pgid = Some(pgid);
        assert!(!probe.kill_child_group(), "stale pgid must not be signalled");
        // Disconnect + drop of the real connection: no signal either.
        conn.disconnect().await.ok();
        assert!(conn.child_pgid.is_none() || !process_group::is_ours(pgid));
        assert!(!conn.kill_child_group());
        // pgid 0/1 are never ours.
        assert!(!process_group::is_ours(0) && !process_group::is_ours(1));
    }

    /// Captures formatted log output (stderr forwarding test).
    #[derive(Clone, Default)]
    struct LogBuf(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for LogBuf {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuf {
        type Writer = LogBuf;
        fn make_writer(&'a self) -> LogBuf {
            self.clone()
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stderr_lines_are_forwarded_with_secrets_redacted() {
        let buf = LogBuf::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(buf.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::WARN)
            .finish();
        // A second live dispatcher makes tracing-core compute callsite
        // interest across all dispatchers instead of from whichever thread
        // registers the `mcp_stderr` callsite first (other tests hit it with
        // no subscriber, which would cache it as "never").
        let _second_dispatch = tracing::Dispatch::new(tracing_subscriber::registry());
        let _guard = tracing::subscriber::set_default(subscriber);
        let cfg = MCPServerConfig {
            command: Some("sh".into()),
            args: vec!["--token".into(), "ARGSECRET456".into()],
            env: HashMap::from([("API_KEY".to_string(), "ENVSECRET123".to_string())]),
            ..Default::default()
        };
        let mut child = tokio::process::Command::new("sh")
            .args(["-c", "echo 'using ENVSECRET123 and ARGSECRET456 ok' >&2"])
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let stderr = child.stderr.take().unwrap();
        forward_stderr("redact".into(), Arc::new(cfg), stderr).await;
        child.wait().await.unwrap();
        let out = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
        assert!(out.contains("mcp_stderr") && out.contains("using") && out.contains("ok"), "{out}");
        assert!(!out.contains("ENVSECRET123") && !out.contains("ARGSECRET456"), "{out}");
        assert!(out.contains(crate::mcp_config::redact::MASK), "{out}");
    }

    #[tokio::test]
    async fn test_entry_without_url_or_command_fails_on_connect() {
        let mut conn = MCPConnection::new("empty".into(), MCPServerConfig::default());
        let err = conn.connect().await.err().expect("must fail").to_string();
        assert!(err.contains("url") && err.contains("command"), "{err}");
    }
}
