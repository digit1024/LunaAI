//! Registry of configured MCP servers and their connections.
//!
//! Concurrency: tool calls do not hold the registry or connection lock while
//! they run (see [`crate::mcp_connection::CallHandle`]), so calls may run
//! concurrently across conversations — including several calls to the same
//! stdio server. For stateful servers that can't handle overlapping requests,
//! set `"serialize_calls": true` on the server entry: its calls then run one
//! at a time (per connection). On timeouts with `serialize_calls`: time spent
//! queued doesn't count toward a call's timeout (the agent loop bounds the
//! wait separately and never restarts a server for a call that was still
//! queued); a dispatched call that times out holds the queue until its
//! restart decision is made. A failed restart moves the server to
//! `failed_servers` (see [`MCPServerRegistry::restart_shared`]).

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
};

use crate::mcp::{CallToolResult, Tool};
use crate::mcp_connection::{AuthExpiredFlag, ToolsSnapshot};
use crate::mcp_oauth::store::FileTokenStore;
use tokio::sync::RwLock;
use tracing::{error, warn};

use crate::{
    error::{AgenticLoopError, Result},
    mcp_config::model::MCPServerConfig,
    mcp_connection::MCPConnection,
    mcp_servers_registry::model::{AuthState, ServerStatus, ServerWithStatus},
};
pub mod model;

enum ServerInitResult {
    Connected {
        name: String,
        // Boxed: a connection is much larger than the other variants.
        connection: Box<MCPConnection>,
    },
    Failed {
        name: String,
        error: String,
    },
    /// The server requires an OAuth sign-in (or its tokens were rejected).
    NeedsAuth {
        name: String,
        state: AuthState,
    },
}

/// Outcome of probing (trying to connect) one MCP server, captured *without*
/// mutating registry state. Lets a background retry run the (potentially slow
/// or hanging) connect/handshake outside the registry lock, then commit the
/// result in a short critical section.
pub enum ServerProbe {
    Connected {
        name: String,
        // Boxed: a connection is much larger than the other variants.
        connection: Box<MCPConnection>,
    },
    Failed {
        name: String,
        error: String,
    },
    /// Turned out to need an OAuth sign-in.
    NeedsAuth {
        name: String,
        state: AuthState,
    },
}

/// Startup bounds (connect + `tools/list`) applied by [`init_server`] via
/// [`MCPConnection::connect_and_list`].
pub use crate::mcp_connection::{HTTP_INIT_TIMEOUT, STDIO_INIT_TIMEOUT};
/// Upper bound for the best-effort shutdown of a half-initialised connection.
const DISCONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// Best-effort, time-bounded disconnect (errors and timeouts are logged only).
async fn disconnect_bounded(conn: &mut MCPConnection) {
    match tokio::time::timeout(DISCONNECT_TIMEOUT, conn.disconnect()).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => warn!(server = %conn.server_name(), error = %e, "MCP disconnect failed"),
        Err(_) => warn!(server = %conn.server_name(), "MCP disconnect timed out"),
    }
}

/// Disconnect a shared connection removed from the registry map. Both
/// acquiring its write lock (a tool call may hold a read lock) and the
/// shutdown are bounded, so a busy connection cannot stall the caller while
/// it holds the registry lock.
async fn disconnect_shared_bounded(conn: Arc<RwLock<MCPConnection>>) {
    let bounded = tokio::time::timeout(DISCONNECT_TIMEOUT, async {
        let mut guard = conn.write().await;
        let name = guard.server_name().to_string();
        (name, guard.disconnect().await)
    })
    .await;
    match bounded {
        Ok((_, Ok(()))) => {}
        Ok((name, Err(e))) => warn!(server = %name, error = %e, "MCP disconnect failed"),
        Err(_) => warn!("MCP disconnect (or waiting for in-flight calls) timed out; dropping connection"),
    }
}

/// Disconnect several removed connections concurrently (total bounded by
/// one `DISCONNECT_TIMEOUT`).
async fn disconnect_all_bounded(conns: Vec<Arc<RwLock<MCPConnection>>>) {
    futures::future::join_all(conns.into_iter().map(disconnect_shared_bounded)).await;
}

async fn init_server(name: String, config: MCPServerConfig, store: Option<FileTokenStore>) -> ServerInitResult {
    let mut conn = MCPConnection::new(name.clone(), config).with_token_store(store);
    // Bounded per transport (HTTP_INIT_TIMEOUT / STDIO_INIT_TIMEOUT); a
    // timed-out stdio server's process group is killed.
    let result = conn.connect_and_list().await;

    match result {
        Ok(()) => ServerInitResult::Connected {
            name,
            connection: Box::new(conn),
        },
        Err(AgenticLoopError::MCPAuthRequired(msg)) => {
            let challenge = conn.auth_challenge().map(str::to_string);
            let state = if conn.used_oauth() {
                AuthState::AuthExpired { challenge }
            } else {
                AuthState::NeedsAuth { challenge }
            };
            tracing::info!(server = %name, reason = %conn.redact_message(&msg), ?state, "MCP server requires OAuth sign-in");
            disconnect_bounded(&mut conn).await;
            ServerInitResult::NeedsAuth { name, state }
        }
        Err(e) => {
            // Belt and braces: errors are already redacted at the source.
            let error = conn.redact_message(&e.to_string());
            error!("Failed to initialise MCP server '{}': {}", name, error);
            // Release a half-open client (e.g. tools/list failed after start)
            // instead of leaking it.
            disconnect_bounded(&mut conn).await;
            ServerInitResult::Failed { name, error }
        }
    }
}
/// Registry of MCP servers with connections to the servers.
///
/// Locking contract for callers sharing it as `RwLock<MCPServerRegistry>`:
/// hold the registry guard only for map lookups / short commits. Clone the
/// connection `Arc` (or a [`CallHandle`](crate::mcp_connection::CallHandle))
/// out, drop the guard, then await the tool call or restart. Tool lists are
/// read from per-server snapshots, never by awaiting a connection lock.
pub struct MCPServerRegistry {
    /// Connected servers, ordered by name (tool routing picks the first
    /// server, by name, that provides a tool). Insert through
    /// [`insert_connection`](Self::insert_connection) so the tool snapshot
    /// is registered too.
    pub servers: BTreeMap<String, Arc<RwLock<crate::mcp_connection::MCPConnection>>>,
    /// Per-server tool list snapshot (shared with the connection, which
    /// republishes it on connect / `update_tools` / restart).
    tool_snapshots: BTreeMap<String, ToolsSnapshot>,
    /// Duplicate tool registrations already warned about
    /// (`tool\0winner\0shadowed`).
    warned_duplicates: std::sync::Mutex<HashSet<String>>,
    pub tools_white_list: Vec<String>, // tool_name -> enabled
    pub failed_servers: HashMap<String, String>, // server_name -> error_message
    /// Servers present in config with `disabled: true` (never connected).
    pub disabled_servers: HashSet<String>,
    /// Config snapshot per server name (from the last `initialize_from_config`),
    /// used by status views (transport, url, display name). Never expose
    /// header values or secrets from it.
    pub server_configs: HashMap<String, MCPServerConfig>,
    /// OAuth state of servers that need a sign-in, have an expired session,
    /// or are mid sign-in. A server here is not "failed" and is not retried
    /// in the background. `Authorizing` may coexist with a (session-expired)
    /// connection in `servers`.
    pub auth_states: HashMap<String, AuthState>,
    /// Servers known to use OAuth (configured `auth`, stored tokens, or a
    /// 401 challenge seen), for status views.
    pub oauth_servers: HashSet<String>,
    /// "Session expired" flags of connected servers (set mid-session when
    /// the server rejects the OAuth session).
    auth_flags: BTreeMap<String, AuthExpiredFlag>,
    /// OAuth token store passed to new connections (set by the host app).
    token_store: Option<FileTokenStore>,
    /// Status-change notifications (server name). Sent on every status
    /// mutation (may repeat; receivers re-read the status). See
    /// [`subscribe_changes`](Self::subscribe_changes).
    changes: tokio::sync::broadcast::Sender<String>,
}

/// Buffered status-change notifications per subscriber; a subscriber that
/// falls further behind gets `Lagged` and should resync everything.
const CHANGE_CHANNEL_CAP: usize = 256;

impl Default for MCPServerRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl MCPServerRegistry {
    pub fn new() -> Self {
        Self {
            servers: BTreeMap::new(),
            tool_snapshots: BTreeMap::new(),
            warned_duplicates: std::sync::Mutex::new(HashSet::new()),
            tools_white_list: Vec::new(),
            failed_servers: HashMap::new(),
            disabled_servers: HashSet::new(),
            server_configs: HashMap::new(),
            auth_states: HashMap::new(),
            oauth_servers: HashSet::new(),
            auth_flags: BTreeMap::new(),
            token_store: None,
            changes: tokio::sync::broadcast::channel(CHANGE_CHANNEL_CAP).0,
        }
    }

    /// Subscribe to status changes: each message is a server name whose
    /// status (connected / failed / needs_auth / authorizing / auth_expired
    /// / disabled / removed) or tool list may have changed. Read the current
    /// state from the registry on receipt. A `Lagged` error means messages
    /// were dropped: resync all servers.
    pub fn subscribe_changes(&self) -> tokio::sync::broadcast::Receiver<String> {
        self.changes.subscribe()
    }

    /// Announce that `server_name`'s status may have changed.
    pub fn notify_changed(&self, server_name: &str) {
        // No subscribers is fine.
        let _ = self.changes.send(server_name.to_string());
    }

    /// Clear the OAuth state of `server_name` (e.g. a connected server whose
    /// sign-in was cancelled).
    pub fn clear_auth_state(&mut self, server_name: &str) {
        if self.auth_states.remove(server_name).is_some() {
            self.notify_changed(server_name);
        }
    }

    /// Record `server_name` as failed (only if it has no connection).
    pub fn set_failed(&mut self, server_name: &str, error: String) {
        self.auth_states.remove(server_name);
        if !self.servers.contains_key(server_name) {
            self.failed_servers.insert(server_name.to_string(), error);
        }
        self.notify_changed(server_name);
    }

    /// Use `store` for OAuth tokens of remote servers (connections created
    /// from now on).
    pub fn set_token_store(&mut self, store: FileTokenStore) {
        self.token_store = Some(store);
    }

    /// The OAuth token store, if configured.
    pub fn token_store(&self) -> Option<FileTokenStore> {
        self.token_store.clone()
    }

    /// OAuth state of `server_name`, if it needs or is doing a sign-in (a
    /// connected server whose session was rejected mid-session reports
    /// `AuthExpired`).
    pub fn auth_state(&self, server_name: &str) -> Option<AuthState> {
        if let Some(state) = self.auth_states.get(server_name) {
            return Some(state.clone());
        }
        self.auth_flags
            .get(server_name)
            .filter(|f| f.load(std::sync::atomic::Ordering::Relaxed))
            .map(|_| AuthState::AuthExpired { challenge: None })
    }

    /// Set the OAuth state of a configured server (e.g. `Authorizing` when a
    /// sign-in starts, `NeedsAuth` when it is cancelled). Also drops it from
    /// `failed_servers`.
    pub fn set_auth_state(&mut self, server_name: &str, state: AuthState) {
        self.failed_servers.remove(server_name);
        self.oauth_servers.insert(server_name.to_string());
        self.auth_states.insert(server_name.to_string(), state);
        self.notify_changed(server_name);
    }

    /// Whether `server_name` uses (or turned out to need) OAuth.
    pub fn uses_oauth(&self, server_name: &str) -> bool {
        self.oauth_servers.contains(server_name)
            || self
                .server_configs
                .get(server_name)
                .is_some_and(|c| c.auth.is_some())
    }

    /// Register a freshly (re)authorized connection: replaces any previous
    /// connection and clears failed / auth state. Returns the replaced
    /// connection (shut it down outside the registry lock).
    pub fn commit_authorized(&mut self, name: &str, connection: MCPConnection) -> Option<Arc<RwLock<MCPConnection>>> {
        let old = self.remove_connection(name);
        self.failed_servers.remove(name);
        self.auth_states.remove(name);
        self.oauth_servers.insert(name.to_string());
        self.insert_connection(name.to_string(), connection);
        self.warn_duplicate_tools();
        old
    }

    /// Sign the server out: drop its connection (returned; shut it down
    /// outside the registry lock) and mark it `NeedsAuth`.
    pub fn mark_needs_auth(&mut self, name: &str) -> Option<Arc<RwLock<MCPConnection>>> {
        let old = self.remove_connection(name);
        self.set_auth_state(name, AuthState::NeedsAuth { challenge: None });
        old
    }

    /// Initialize the MCP server registry from a configuration.
    ///
    /// Safe to call again with a new config:
    /// - servers no longer in `config` are dropped (connections shut down);
    /// - failed / disabled state is re-derived for every listed server;
    /// - newly disabled servers are disconnected;
    /// - connected, still-enabled servers whose config changed are reconnected;
    /// - connected servers with an unchanged config keep their connection.
    ///
    /// Shutdowns are bounded (`DISCONNECT_TIMEOUT`) and run concurrently.
    pub async fn initialize_from_config(&mut self, config: &crate::mcp_config::MCPConfig) -> Result<&mut Self> {
        let mut to_disconnect = Vec::new();

        // Drop state for servers that are no longer configured.
        let known: HashSet<String> = self
            .servers
            .keys()
            .chain(self.failed_servers.keys())
            .chain(self.disabled_servers.iter())
            .chain(self.server_configs.keys())
            .cloned()
            .collect();
        let mut touched: Vec<String> = Vec::new();
        for stale in known.iter().filter(|n| !config.servers.contains_key(*n)) {
            touched.push(stale.clone());
            if let Some(conn) = self.remove_connection(stale) {
                to_disconnect.push(conn);
            }
            self.failed_servers.remove(stale);
            self.disabled_servers.remove(stale);
            self.server_configs.remove(stale);
            self.auth_states.remove(stale);
            self.oauth_servers.remove(stale);
        }

        for (server_name, server_config) in config.servers.iter() {
            server_config.validate(server_name);
            let changed = self.server_configs.get(server_name) != Some(server_config);
            self.server_configs
                .insert(server_name.clone(), server_config.clone());
            self.failed_servers.remove(server_name);
            self.disabled_servers.remove(server_name);
            if server_config.auth.is_some() {
                self.oauth_servers.insert(server_name.clone());
            }
            if server_config.disabled || changed || !self.servers.contains_key(server_name) {
                // Re-derived below (connect / NeedsAuth); a running sign-in
                // keeps its Authorizing state.
                if self.auth_states.get(server_name) != Some(&AuthState::Authorizing) || server_config.disabled {
                    self.auth_states.remove(server_name);
                }
            }
            if (server_config.disabled || changed)
                && let Some(conn) = self.remove_connection(server_name)
            {
                to_disconnect.push(conn);
            }
            if server_config.disabled {
                self.disabled_servers.insert(server_name.clone());
            }
        }
        disconnect_all_bounded(to_disconnect).await;

        let init_futures = config
            .servers
            .iter()
            .filter(|(_, server_config)| !server_config.disabled)
            .filter(|(server_name, _)| !self.servers.contains_key(*server_name))
            .filter(|(server_name, _)| self.auth_states.get(*server_name) != Some(&AuthState::Authorizing))
            .map(|(server_name, server_config)| {
                init_server(server_name.clone(), server_config.clone(), self.token_store.clone())
            });
        let results = futures::future::join_all(init_futures).await;

        for result in results {
            match result {
                ServerInitResult::Connected { name, connection } => {
                    self.insert_connection(name, *connection);
                }
                ServerInitResult::Failed { name, error } => {
                    self.failed_servers.insert(name, error);
                }
                ServerInitResult::NeedsAuth { name, state } => {
                    self.set_auth_state(&name, state);
                }
            }
        }
        self.warn_duplicate_tools();
        touched.extend(config.servers.keys().cloned());
        for name in &touched {
            self.notify_changed(name);
        }
        Ok(self)
    }

    /// Add or update one server in a shared registry (same semantics as
    /// [`initialize_from_config`](Self::initialize_from_config) for that one
    /// entry, other servers untouched):
    /// - disabled → disconnected, status `disabled`;
    /// - config changed (or not connected yet) → (re)connect: `connected`,
    ///   `needs_auth` / `auth_expired`, or `failed`;
    /// - unchanged and connected → kept as is (a change of `display_name`
    ///   or `tools_policies` alone doesn't reconnect).
    ///
    /// The registry lock is held only for map updates; the connect and any
    /// shutdown run outside it. If the entry changed again or was removed
    /// while connecting, the stale result is discarded.
    pub async fn upsert_server_shared(registry: &RwLock<Self>, name: &str, config: MCPServerConfig) {
        config.validate(name);
        // Fields that don't affect the connection (UI name, policy grants).
        let conn_view = |c: &MCPServerConfig| MCPServerConfig {
            display_name: None,
            tools_policies: Vec::new(),
            ..c.clone()
        };
        let (old, connect, store) = {
            let mut reg = registry.write().await;
            let changed = reg.server_configs.get(name).map(conn_view) != Some(conn_view(&config));
            reg.server_configs.insert(name.to_string(), config.clone());
            reg.failed_servers.remove(name);
            reg.disabled_servers.remove(name);
            if config.auth.is_some() {
                reg.oauth_servers.insert(name.to_string());
            }
            let authorizing = reg.auth_states.get(name) == Some(&AuthState::Authorizing);
            if (config.disabled || changed || !reg.servers.contains_key(name)) && (!authorizing || config.disabled) {
                reg.auth_states.remove(name);
            }
            let old = if config.disabled || changed { reg.remove_connection(name) } else { None };
            if config.disabled {
                reg.disabled_servers.insert(name.to_string());
            }
            let connect = !config.disabled
                && !reg.servers.contains_key(name)
                && reg.auth_states.get(name) != Some(&AuthState::Authorizing);
            reg.notify_changed(name);
            (old, connect, reg.token_store())
        };
        if let Some(old) = old {
            disconnect_shared_bounded(old).await;
        }
        if !connect {
            return;
        }
        let result = init_server(name.to_string(), config.clone(), store).await;
        let mut reg = registry.write().await;
        let current = reg.server_configs.get(name) == Some(&config) && !reg.servers.contains_key(name);
        match result {
            ServerInitResult::Connected { name, connection } if current => {
                reg.failed_servers.remove(&name);
                reg.insert_connection(name, *connection);
                reg.warn_duplicate_tools();
            }
            ServerInitResult::Connected { mut connection, .. } => {
                drop(reg);
                disconnect_bounded(&mut connection).await;
            }
            ServerInitResult::Failed { name, error } if current => {
                reg.failed_servers.insert(name.clone(), error);
                reg.notify_changed(&name);
            }
            ServerInitResult::NeedsAuth { name, state } if current => reg.set_auth_state(&name, state),
            _ => {}
        }
    }

    /// Remove one server from a shared registry: drop all its state and shut
    /// its connection down (bounded, outside the registry lock). Subscribers
    /// are notified (the server is gone, i.e. "removed"). Returns whether
    /// the server was known. OAuth tokens are not touched (see the token
    /// store).
    pub async fn remove_server_shared(registry: &RwLock<Self>, name: &str) -> bool {
        let (known, old) = {
            let mut reg = registry.write().await;
            let known = reg.server_configs.contains_key(name)
                || reg.servers.contains_key(name)
                || reg.failed_servers.contains_key(name)
                || reg.disabled_servers.contains(name)
                || reg.auth_states.contains_key(name);
            let old = reg.remove_connection(name);
            reg.failed_servers.remove(name);
            reg.disabled_servers.remove(name);
            reg.server_configs.remove(name);
            reg.auth_states.remove(name);
            reg.oauth_servers.remove(name);
            if known {
                reg.notify_changed(name);
            }
            (known, old)
        };
        if let Some(old) = old {
            disconnect_shared_bounded(old).await;
        }
        known
    }

    /// Register a connected server (and its tool snapshot), replacing any
    /// previous connection under that name. Returns the shared handle.
    pub fn insert_connection(&mut self, name: String, connection: MCPConnection) -> Arc<RwLock<MCPConnection>> {
        self.tool_snapshots.insert(name.clone(), connection.tools_handle());
        self.auth_flags.insert(name.clone(), connection.auth_expired_handle());
        if connection.used_oauth() {
            self.oauth_servers.insert(name.clone());
        }
        connection.set_change_notifier(self.changes.clone());
        let conn = Arc::new(RwLock::new(connection));
        self.servers.insert(name.clone(), conn.clone());
        self.notify_changed(&name);
        conn
    }

    /// Unregister a server; returns its connection (in-flight calls keep it
    /// alive until they finish, then `Drop` kills its process group).
    pub fn remove_connection(&mut self, name: &str) -> Option<Arc<RwLock<MCPConnection>>> {
        self.tool_snapshots.remove(name);
        self.auth_flags.remove(name);
        let removed = self.servers.remove(name);
        if removed.is_some() {
            self.notify_changed(name);
        }
        removed
    }

    /// Shared handle of a connected server (clone it, drop the registry
    /// guard, then lock the connection).
    pub fn connection(&self, server_name: &str) -> Option<Arc<RwLock<MCPConnection>>> {
        self.servers.get(server_name).cloned()
    }

    /// Current tool list of a server, read from its snapshot (no await).
    fn snapshot_tools(&self, server_name: &str) -> Arc<Vec<Tool>> {
        match self.tool_snapshots.get(server_name) {
            Some(s) => match s.read() {
                Ok(g) => g.clone(),
                Err(poisoned) => poisoned.into_inner().clone(),
            },
            None => Arc::new(Vec::new()),
        }
    }

    /// Tool lists of all connected servers, ordered by server name.
    pub fn tools_by_server(&self) -> Vec<(String, Arc<Vec<Tool>>)> {
        self.servers
            .keys()
            .map(|name| (name.clone(), self.snapshot_tools(name)))
            .collect()
    }

    /// Warn (once per tool / server pair) about tool names provided by more
    /// than one server: calls go to the first server by name.
    fn warn_duplicate_tools(&self) {
        let mut owner: HashMap<String, String> = HashMap::new();
        let mut warned = match self.warned_duplicates.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        for (server, tools) in self.tools_by_server() {
            for tool in tools.iter() {
                match owner.get(tool.name.as_ref()) {
                    None => {
                        owner.insert(tool.name.to_string(), server.clone());
                    }
                    Some(winner) => {
                        if warned.insert(format!("{}\0{winner}\0{server}", tool.name)) {
                            warn!(
                                tool = %tool.name, used = %winner, shadowed = %server,
                                "MCP tool name provided by more than one server; calls go to '{winner}' (first by name)"
                            );
                        }
                    }
                }
            }
        }
    }

    /// Servers recorded as failed during initialization that still have a
    /// matching entry in `config`, so they can be retried. Entries that can
    /// never succeed by retrying (disabled, invalid transport) are skipped;
    /// servers waiting for an OAuth sign-in (`auth_states`) are never in
    /// `failed_servers`. Returns `(server_name, server_config)` pairs.
    pub fn retryable_failed(
        &self,
        config: &crate::mcp_config::MCPConfig,
    ) -> Vec<(String, MCPServerConfig)> {
        self.failed_servers
            .keys()
            .filter_map(|name| config.servers.get(name).cloned().map(|cfg| (name.clone(), cfg)))
            .filter(|(name, cfg)| !cfg.disabled && cfg.transport().is_ok() && !self.auth_states.contains_key(name))
            .collect()
    }

    /// Attempt to connect the given servers concurrently **without** mutating
    /// registry state, so a slow or hanging server cannot block concurrent
    /// readers (tool calls, status endpoint) while holding the registry lock.
    /// Pair the result with [`commit_probe_results`] under a short write lock.
    pub async fn probe_servers(entries: Vec<(String, MCPServerConfig)>) -> Vec<ServerProbe> {
        Self::probe_servers_with_store(entries, None).await
    }

    /// [`probe_servers`](Self::probe_servers) with the OAuth token store
    /// (see [`token_store`](Self::token_store)), so servers with stored
    /// tokens connect authenticated.
    pub async fn probe_servers_with_store(
        entries: Vec<(String, MCPServerConfig)>,
        store: Option<FileTokenStore>,
    ) -> Vec<ServerProbe> {
        let results = futures::future::join_all(
            entries.into_iter().map(|(name, cfg)| init_server(name, cfg, store.clone())),
        )
        .await;
        results
            .into_iter()
            .map(|r| match r {
                ServerInitResult::Connected { name, connection } => {
                    ServerProbe::Connected { name, connection }
                }
                ServerInitResult::Failed { name, error } => ServerProbe::Failed { name, error },
                ServerInitResult::NeedsAuth { name, state } => ServerProbe::NeedsAuth { name, state },
            })
            .collect()
    }

    /// Commit probe results produced by [`probe_servers`]: recovered servers are
    /// moved from `failed_servers` into `servers`; still-failing servers keep
    /// their entry with a refreshed error message. Returns the recovered names.
    pub fn commit_probe_results(&mut self, probes: Vec<ServerProbe>) -> Vec<String> {
        let mut recovered = Vec::new();
        for probe in probes {
            match probe {
                ServerProbe::Connected { name, connection } => {
                    self.failed_servers.remove(&name);
                    self.insert_connection(name.clone(), *connection);
                    recovered.push(name);
                }
                ServerProbe::Failed { name, error } => {
                    // Only refresh the message if the server is still tracked
                    // as failed (it may have been enabled/removed meanwhile).
                    // Notify only when the message changed (the retry loop
                    // re-probes failed servers periodically).
                    if let Some(old) = self.failed_servers.get_mut(&name)
                        && *old != error
                    {
                        *old = error;
                        self.notify_changed(&name);
                    }
                }
                ServerProbe::NeedsAuth { name, state } => {
                    if self.failed_servers.contains_key(&name) {
                        self.set_auth_state(&name, state);
                    }
                }
            }
        }
        self.warn_duplicate_tools();
        recovered
    }

    /// Whitelisted tools of all connected servers (from the tool snapshots;
    /// never waits for a connection lock).
    pub async fn get_enabled_tools(&self) -> Result<Vec<Tool>> {
        Ok(self
            .tools_by_server()
            .iter()
            .flat_map(|(_, tools)| tools.iter())
            .filter(|tool| self.tools_white_list.iter().any(|name| *name == tool.name))
            .cloned()
            .collect())
    }

    /// All tools of all connected servers, ordered by server name (from the
    /// tool snapshots; never waits for a connection lock).
    pub async fn get_all_tools(&self) -> Result<Vec<Tool>> {
        Ok(self
            .tools_by_server()
            .iter()
            .flat_map(|(_, tools)| tools.iter().cloned())
            .collect())
    }
    pub async fn get_all_tools_by_server_name(&self, server_name: &str) -> Result<Vec<Tool>> {
        // Empty if the server isn't connected.
        Ok(self.snapshot_tools(server_name).to_vec())
    }
    pub async fn get_enabled_tools_by_server_name(&self, server_name: &str) -> Result<Vec<Tool>> {
        Ok(self
            .snapshot_tools(server_name)
            .iter()
            .filter(|tool| self.tools_white_list.iter().any(|name| *name == tool.name))
            .cloned()
            .collect())
    }
    
    /// Config entry for a server, if known.
    pub fn server_config(&self, server_name: &str) -> Option<&MCPServerConfig> {
        self.server_configs.get(server_name)
    }

    pub async fn get_all_server_names_and_statuses(&self) -> Result<Vec<ServerWithStatus>> {
        let status_of = |state: &AuthState| match state {
            AuthState::NeedsAuth { .. } => ServerStatus::NeedsAuth,
            AuthState::AuthExpired { .. } => ServerStatus::AuthExpired,
            AuthState::Authorizing => ServerStatus::Authorizing,
        };
        let mut all_servers_with_statuses = self
            .servers
            .keys()
            .map(|name| ServerWithStatus {
                server_name: name.clone(),
                server_status: self.auth_state(name).as_ref().map(status_of).unwrap_or(ServerStatus::Connected),
            })
            .collect::<Vec<ServerWithStatus>>();
        all_servers_with_statuses.extend(
            self.auth_states
                .iter()
                .filter(|(name, _)| !self.servers.contains_key(*name))
                .map(|(name, state)| ServerWithStatus { server_name: name.clone(), server_status: status_of(state) }),
        );
        let failed_server_names = self.failed_servers.keys().cloned().collect::<Vec<String>>().iter().map(|name| {
            let error_msg = self.failed_servers.get(name).cloned().unwrap_or_else(|| "Unknown error".to_string());
            ServerWithStatus { server_name: name.clone(), server_status: ServerStatus::Failed(error_msg) }
        }).collect::<Vec<ServerWithStatus>>();
        all_servers_with_statuses.extend(failed_server_names);
        all_servers_with_statuses.extend(self.disabled_servers.iter().map(|name| ServerWithStatus {
            server_name: name.clone(),
            server_status: ServerStatus::Disabled,
        }));
        Ok(all_servers_with_statuses)
    }

    //disables tool by name - removes it from the tools_white_list
    pub async fn  disable_tool(&mut self, tool_name: &str) {
        self.tools_white_list.retain(|tool| tool != tool_name);
    }
    //enables tool by name - adds it to the tools_white_list
    pub async fn  enable_tool(&mut self, tool_name: &str) {
        self.tools_white_list.push(tool_name.to_string());
    }
    //enables all tools
    pub async fn  enable_all_tools(&mut self) {
        let names: Vec<String> = self
            .tools_by_server()
            .iter()
            .flat_map(|(_, tools)| tools.iter().map(|tool| tool.name.to_string()))
            .collect();
        self.tools_white_list.extend(names);
    }
    //disables all tools
    pub async fn disable_all_tools(&mut self) {
        self.tools_white_list.clear();
    }
    //disable  tool by server name 
    pub async fn disable_tool_by_server_name(&mut self, server_name: &str) {
        if self.servers.contains_key(server_name) {
            let tool_names: Vec<String> =
                self.snapshot_tools(server_name).iter().map(|tool| tool.name.to_string()).collect();
            for tool_name in tool_names {
                self.disable_tool(&tool_name).await;
            }
        } else {
            tracing::warn!(server_name = %server_name, "Server not found in registry, skipping disable_tool_by_server_name");
        }
    }
    //enable tool by server name
    pub async fn enable_tools_by_server_name(&mut self, server_name: &str) {
        if self.servers.contains_key(server_name) {
            let tool_names: Vec<String> =
                self.snapshot_tools(server_name).iter().map(|tool| tool.name.to_string()).collect();
            for tool_name in tool_names {
                self.enable_tool(&tool_name).await;
            }
        } else {
            tracing::warn!(server_name = %server_name, "Server not found in registry, skipping enable_tools_by_server_name");
        }
    }
    pub async fn enable_tools_for_multiple_servers(&mut self, server_names: Vec<String>) {
        // If server_names is empty, enable all tools from all connected servers
        if server_names.is_empty() {
            self.enable_all_tools().await;
            return;
        }
        
        // Otherwise, enable tools only for the specified servers
        for server_name in server_names {
            self.enable_tools_by_server_name(&server_name).await;
        }
    }

    /// Call a tool on the server that provides it (see
    /// [`connection_for_tool`](Self::connection_for_tool)).
    ///
    /// Only a brief read lock on the owning connection is taken (to clone a
    /// [`CallHandle`](crate::mcp_connection::CallHandle)); the call itself
    /// holds no connection lock. Callers sharing the registry behind a lock
    /// should not hold that lock across this call either: route with
    /// `connection_for_tool` under a short guard instead.
    pub async fn call_tool(&self, tool_name: String, arguments: serde_json::Map<String, serde_json::Value>) -> Result<CallToolResult> {
        match self.connection_for_tool(&tool_name) {
            Some((_, conn)) => {
                let handle = conn.read().await.call_handle()?;
                handle.call_tool(tool_name, arguments).await
            }
            None => Err(AgenticLoopError::MCPConnectionError(format!(
                "Tool '{}' not found in any MCP server",
                tool_name
            ))),
        }
    }

    /// The connection (and server name) providing `tool_name`: the first
    /// connected server, by name, whose tool snapshot lists it. Pure map /
    /// snapshot lookup, no await. A server mid-restart keeps its last-known
    /// tool list, so its tools still route to it (the caller then waits on
    /// the connection lock and reaches the new session); a failed restart
    /// unregisters it (see [`restart_shared`](Self::restart_shared)).
    pub fn connection_for_tool(
        &self,
        tool_name: &str,
    ) -> Option<(String, Arc<RwLock<MCPConnection>>)> {
        self.servers
            .iter()
            .find(|(name, _)| self.snapshot_tools(name).iter().any(|tool| tool.name == tool_name))
            .map(|(name, conn)| (name.clone(), conn.clone()))
    }

    /// Find the name of the MCP server that owns a tool, if any.
    pub async fn find_server_for_tool(&self, tool_name: &str) -> Option<String> {
        self.connection_for_tool(tool_name).map(|(name, _)| name)
    }

    /// Detach every connection from the registry (and clear its tool
    /// snapshots). Pair with [`shutdown_connections`](Self::shutdown_connections)
    /// outside the registry lock.
    pub fn take_connections(&mut self) -> Vec<Arc<RwLock<MCPConnection>>> {
        self.tool_snapshots.clear();
        self.auth_flags.clear();
        let names: Vec<String> = self.servers.keys().cloned().collect();
        let conns = std::mem::take(&mut self.servers).into_values().collect();
        for name in &names {
            self.notify_changed(name);
        }
        conns
    }

    /// Shut connections down concurrently, giving each up to `graceful` for
    /// a clean close (waiting at most `graceful + 1s` for in-flight calls to
    /// release it). Whatever is left is SIGKILLed (whole process group) when
    /// the last handle drops.
    pub async fn shutdown_connections(conns: Vec<Arc<RwLock<MCPConnection>>>, graceful: std::time::Duration) {
        futures::future::join_all(conns.into_iter().map(|conn| async move {
            let bounded = tokio::time::timeout(graceful + std::time::Duration::from_secs(1), async {
                let mut guard = conn.write().await;
                if let Err(e) = guard.shutdown_within(graceful).await {
                    warn!(server = %guard.server_name(), error = %e, "MCP shutdown failed");
                }
            })
            .await;
            if bounded.is_err() {
                warn!("MCP shutdown timed out; dropping connection");
            }
            // Dropping the last handle SIGKILLs anything left in the group.
        }))
        .await;
    }

    /// Shut every connected server down (concurrently) and clear the
    /// registry (see [`shutdown_connections`](Self::shutdown_connections)).
    /// Call before process exit: relying on `Drop` alone skips the graceful
    /// close (it only SIGKILLs). Callers sharing the registry should prefer
    /// `take_connections` under a short write lock, then
    /// `shutdown_connections` without it.
    pub async fn shutdown(&mut self, graceful: std::time::Duration) {
        let conns = self.take_connections();
        Self::shutdown_connections(conns, graceful).await;
    }

    /// Restart a registered MCP server by name.
    ///
    /// Best-effort shuts down the existing child process, re-spawns it, and
    /// re-discovers tools. Returns an error if the server is not registered
    /// or if the reconnect/tool-discovery fails. Only the connection's write
    /// lock is held while restarting. A failed restart leaves the server
    /// registered with no tools; callers sharing the registry should use
    /// [`restart_shared`](Self::restart_shared), which marks it failed.
    pub async fn restart_server(&self, server_name: &str) -> Result<()> {
        let conn = self.require_connection(server_name)?;
        conn.write().await.restart().await?;
        Ok(())
    }

    /// Restart `server_name` only if its session is still `generation` (see
    /// [`MCPConnection::restart_if_generation`]); returns whether it
    /// restarted. Concurrent timeouts on one session thus restart it once.
    pub async fn restart_server_if_generation(&self, server_name: &str, generation: u64) -> Result<bool> {
        let conn = self.require_connection(server_name)?;
        let mut guard = conn.write().await;
        guard.restart_if_generation(generation).await
    }

    /// Restart a server in a shared registry without holding the registry
    /// lock across the restart: look the connection up under a brief read
    /// lock, restart it under its own write lock (only if its session is
    /// still `generation`, when given), and on failure move the server to
    /// `failed_servers` under a brief write lock (see
    /// [`mark_failed`](Self::mark_failed)) so status views show it as failed
    /// and the background retry loop picks it up. Returns whether a restart
    /// happened.
    pub async fn restart_shared(
        registry: &RwLock<Self>,
        server_name: &str,
        generation: Option<u64>,
    ) -> Result<bool> {
        let conn = registry.read().await.require_connection(server_name)?;
        let result = {
            let mut guard = conn.write().await;
            match generation {
                Some(g) => guard.restart_if_generation(g).await,
                None => guard.restart().await.map(|_| true),
            }
        };
        match &result {
            Err(AgenticLoopError::MCPAuthRequired(_)) => {
                // The OAuth session is gone: needs a new sign-in, not a retry.
                let mut guard = registry.write().await;
                if guard.servers.get(server_name).is_some_and(|c| Arc::ptr_eq(c, &conn)) {
                    guard.remove_connection(server_name);
                    guard.set_auth_state(server_name, AuthState::AuthExpired { challenge: None });
                }
            }
            Err(e) => {
                registry.write().await.mark_failed(server_name, &conn, e.to_string());
            }
            // Restarted in place: tools (and an expired-session flag) may
            // have changed.
            Ok(true) => registry.read().await.notify_changed(server_name),
            Ok(false) => {}
        }
        result
    }

    /// Move a connected server to `failed_servers` with `error` (its config
    /// is kept, so it can be retried), but only if `conn` is still the
    /// registered connection (a re-init may have replaced it meanwhile).
    /// Returns whether it was moved. The detached connection is dropped
    /// once in-flight calls release it (`Drop` kills its process group).
    pub fn mark_failed(&mut self, server_name: &str, conn: &Arc<RwLock<MCPConnection>>, error: String) -> bool {
        if !self.servers.get(server_name).is_some_and(|c| Arc::ptr_eq(c, conn)) {
            return false;
        }
        self.remove_connection(server_name);
        warn!(server = %server_name, error = %error, "MCP server restart failed; marked as failed");
        self.failed_servers.insert(server_name.to_string(), error);
        self.notify_changed(server_name);
        true
    }

    fn require_connection(&self, server_name: &str) -> Result<Arc<RwLock<MCPConnection>>> {
        self.connection(server_name).ok_or_else(|| {
            AgenticLoopError::MCPConnectionError(format!(
                "Server '{}' not found in registry",
                server_name
            ))
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp_config::MCPConfig;
    
    use std::path::PathBuf;

    fn test_data_path(filename: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("src")
            .join("mcp_config")
            .join("test_data")
            .join(filename)
    }

    #[tokio::test]
    async fn disabled_servers_are_recorded_and_not_retried() {
        let config: MCPConfig = serde_json::from_str(
            r#"{"mcpServers":{
                "off":{"command":"definitely-not-a-real-binary-luna","disabled":true},
                "broken":{"command":"definitely-not-a-real-binary-luna-2"}
            }}"#,
        )
        .unwrap();
        let mut registry = MCPServerRegistry::new();
        registry.initialize_from_config(&config).await.unwrap();
        assert!(registry.disabled_servers.contains("off"));
        assert!(!registry.failed_servers.contains_key("off"));
        assert!(registry.failed_servers.contains_key("broken"));
        let statuses = registry.get_all_server_names_and_statuses().await.unwrap();
        let off = statuses.iter().find(|s| s.server_name == "off").unwrap();
        assert_eq!(off.server_status, ServerStatus::Disabled);
        // Even if a disabled server somehow sits in failed_servers, it is not retried.
        registry.failed_servers.insert("off".into(), "x".into());
        let retry: Vec<_> = registry.retryable_failed(&config).into_iter().map(|(n, _)| n).collect();
        assert_eq!(retry, vec!["broken".to_string()]);
    }

    #[tokio::test]
    async fn retryable_failed_skips_deterministic_config_errors() {
        let config: MCPConfig = serde_json::from_str(
            r#"{"mcpServers":{
                "no_transport":{"args":[]},
                "sse":{"url":"https://h.invalid/sse","type":"sse"},
                "oauth":{"url":"https://h.invalid/mcp","auth":{"client_id":"c"}},
                "flaky_http":{"url":"http://127.0.0.1:1/mcp"},
                "flaky_stdio":{"command":"definitely-not-a-real-binary-luna-3"}
            }}"#,
        )
        .unwrap();
        let mut registry = MCPServerRegistry::new();
        registry.initialize_from_config(&config).await.unwrap();
        // OAuth without a stored token: needs a sign-in, not failed.
        assert_eq!(registry.failed_servers.len(), 4, "{:?}", registry.failed_servers);
        assert_eq!(registry.auth_states.get("oauth"), Some(&AuthState::NeedsAuth { challenge: None }));
        // Even if it lands in failed_servers, a server awaiting sign-in is not retried.
        registry.failed_servers.insert("oauth".into(), "x".into());
        let mut retry: Vec<_> =
            registry.retryable_failed(&config).into_iter().map(|(n, _)| n).collect();
        retry.sort();
        assert_eq!(retry, vec!["flaky_http".to_string(), "flaky_stdio".to_string()]);
    }

    #[tokio::test]
    async fn unreachable_http_server_fails_in_bounded_time_via_init() {
        let config: MCPConfig = serde_json::from_str(
            r#"{"mcpServers":{"dead":{"url":"http://127.0.0.1:1/mcp"}}}"#,
        )
        .unwrap();
        let started = std::time::Instant::now();
        let mut registry = MCPServerRegistry::new();
        registry.initialize_from_config(&config).await.unwrap();
        let elapsed = started.elapsed();
        assert!(
            elapsed < HTTP_INIT_TIMEOUT + std::time::Duration::from_secs(5),
            "init took {elapsed:?}"
        );
        assert!(registry.failed_servers.contains_key("dead"));
        assert!(registry.servers.is_empty());
    }

    #[tokio::test]
    #[ignore = "slow (~15-20s): non-routable address exercises the request/init timeout path. \
                Run with `cargo test -p agentic-loop -- --ignored test_remote_blackhole_times_out`."]
    async fn test_remote_blackhole_times_out() {
        let config: MCPConfig = serde_json::from_str(
            r#"{"mcpServers":{"blackhole":{"url":"http://10.255.255.1:81/mcp"}}}"#,
        )
        .unwrap();
        let started = std::time::Instant::now();
        let mut registry = MCPServerRegistry::new();
        registry.initialize_from_config(&config).await.unwrap();
        let elapsed = started.elapsed();
        assert!(
            elapsed < HTTP_INIT_TIMEOUT + std::time::Duration::from_secs(5),
            "init took {elapsed:?}"
        );
        assert!(registry.failed_servers.contains_key("blackhole"));
    }

    fn seed_connection(
        registry: &mut MCPServerRegistry,
        name: &str,
        cfg: &MCPServerConfig,
    ) -> Arc<RwLock<MCPConnection>> {
        let conn = registry.insert_connection(name.into(), MCPConnection::new(name.into(), cfg.clone()));
        registry.server_configs.insert(name.into(), cfg.clone());
        conn
    }

    #[tokio::test]
    async fn reinit_keeps_unchanged_and_reconnects_changed_servers() {
        let same: MCPConfig = serde_json::from_str(
            r#"{"mcpServers":{
                "same":{"command":"definitely-not-a-real-binary-luna-k1"},
                "edited":{"command":"definitely-not-a-real-binary-luna-k2"}
            }}"#,
        )
        .unwrap();
        let mut registry = MCPServerRegistry::new();
        let same_conn = seed_connection(&mut registry, "same", &same.servers["same"]);
        let edited_conn = seed_connection(&mut registry, "edited", &same.servers["edited"]);

        let mut next = same.clone();
        next.servers.get_mut("edited").unwrap().display_name = Some("Edited".into());
        registry.initialize_from_config(&next).await.unwrap();

        // Unchanged config: same connection object kept, not reconnected.
        assert!(Arc::ptr_eq(&registry.servers["same"], &same_conn));
        // Changed config: old connection dropped and a reconnect attempted
        // (the binary doesn't exist, so it is now failed).
        assert!(!registry.servers.get("edited").is_some_and(|c| Arc::ptr_eq(c, &edited_conn)));
        assert!(registry.failed_servers.contains_key("edited"));
        assert_eq!(
            registry.server_configs["edited"].display_name.as_deref(),
            Some("Edited")
        );
    }

    #[tokio::test]
    async fn reinit_does_not_block_on_busy_connection() {
        let cfg: MCPServerConfig =
            serde_json::from_str(r#"{"command":"definitely-not-a-real-binary-luna-k3"}"#).unwrap();
        let mut registry = MCPServerRegistry::new();
        let conn = seed_connection(&mut registry, "busy", &cfg);
        // Simulate an in-flight tool call holding the connection's read lock.
        let _in_flight = conn.read().await;
        let started = std::time::Instant::now();
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            registry.initialize_from_config(&MCPConfig::new()),
        )
        .await
        .expect("re-init must not wait unbounded for the connection lock")
        .unwrap();
        assert!(started.elapsed() < DISCONNECT_TIMEOUT + std::time::Duration::from_secs(2));
        assert!(registry.servers.is_empty());
    }

    #[tokio::test]
    async fn failure_error_string_redacts_url_secrets() {
        let config: MCPConfig = serde_json::from_str(
            r#"{"mcpServers":{"zap":{
                "url":"http://user:PWSECRET@127.0.0.1:1/s/AbCdEfGh1234567890XyZw/mcp?api_key=QSECRET",
                "headers":{"Authorization":"Bearer HDRSECRET99"}
            }}}"#,
        )
        .unwrap();
        let mut registry = MCPServerRegistry::new();
        registry.initialize_from_config(&config).await.unwrap();
        let err = registry.failed_servers.get("zap").expect("must fail");
        for s in ["PWSECRET", "QSECRET", "AbCdEfGh1234567890XyZw", "HDRSECRET99"] {
            assert!(!err.contains(s), "leaked {s}: {err}");
        }
    }

    #[tokio::test]
    async fn reinitialize_drops_stale_servers_and_rederives_state() {
        let first: MCPConfig = serde_json::from_str(
            r#"{"mcpServers":{
                "gone":{"command":"definitely-not-a-real-binary-luna-4"},
                "toggle":{"command":"definitely-not-a-real-binary-luna-5","disabled":true}
            }}"#,
        )
        .unwrap();
        let mut registry = MCPServerRegistry::new();
        registry.initialize_from_config(&first).await.unwrap();
        assert!(registry.failed_servers.contains_key("gone"));
        assert!(registry.disabled_servers.contains("toggle"));

        let second: MCPConfig = serde_json::from_str(
            r#"{"mcpServers":{
                "toggle":{"command":"definitely-not-a-real-binary-luna-5"}
            }}"#,
        )
        .unwrap();
        registry.initialize_from_config(&second).await.unwrap();
        assert!(!registry.failed_servers.contains_key("gone"));
        assert!(!registry.server_configs.contains_key("gone"));
        assert!(!registry.disabled_servers.contains("toggle"));
        assert!(registry.failed_servers.contains_key("toggle"));
        assert_eq!(registry.server_configs.len(), 1);
    }

    #[tokio::test]
    #[ignore = "integration test: spawns a real `npx @modelcontextprotocol/server-filesystem` \
                over the network and asserts a hard-coded upstream tool count that drifts with \
                the npm package version. Requires Node/npx + network; run manually with \
                `cargo test -p agentic-loop -- --ignored`."]
    async fn test_initialize_from_config() {
        let mut mcp_server_registry = MCPServerRegistry::new();
        let path = test_data_path("sample_config.json");
        let config = MCPConfig::load_from_json(path.as_path()).unwrap();
        mcp_server_registry.initialize_from_config(&config).await.unwrap();

        // 1 server shoudl be connected - one shoudl be failed
        assert_eq!(mcp_server_registry.servers.len(), 1); //FILESYSTEM MCP server should be connected
        assert_eq!(mcp_server_registry.failed_servers.len(), 1); //WEATHER_API MCP server should be failed
        assert!(mcp_server_registry.servers.contains_key("filesystem"));
        assert!(mcp_server_registry.failed_servers.contains_key("weather"));

        // Enable all tools
        mcp_server_registry.enable_all_tools().await;
        
        assert_eq!(mcp_server_registry.get_enabled_tools().await.unwrap().len(), 14, "Expected 14 tools");
        mcp_server_registry.disable_tool("move_file").await;
        assert_eq!(mcp_server_registry.get_enabled_tools().await.unwrap().len(), 13, "Expected 13 tools");
        mcp_server_registry.enable_tool("move_file").await;
        assert_eq!(mcp_server_registry.get_enabled_tools().await.unwrap().len(), 14, "Expected 14 tools");
        mcp_server_registry.disable_tool_by_server_name("filesystem").await;
        assert_eq!(mcp_server_registry.get_enabled_tools().await.unwrap().len(), 0, "Expected all tools disabled");
        mcp_server_registry.enable_all_tools().await;
        assert_eq!(mcp_server_registry.get_enabled_tools().await.unwrap().len(), 14, "Expected all tools enabled");
        mcp_server_registry.disable_all_tools().await;
        assert_eq!(mcp_server_registry.get_enabled_tools().await.unwrap().len(), 0, "Expected all tools disabled");
        assert_eq!(mcp_server_registry.get_all_tools().await.unwrap().len(), 14, "Expected all tools available");
        mcp_server_registry.enable_all_tools().await;
        mcp_server_registry.disable_tool("move_file").await;
        assert_eq!(mcp_server_registry.get_enabled_tools_by_server_name("filesystem").await.unwrap().len(), 13, "Expected 13 tools enabled");
        assert_eq!(mcp_server_registry.get_all_tools_by_server_name("filesystem").await.unwrap().len(), 14, "Expected all tools available");
        

        //call tool list_directory
        let result = mcp_server_registry.call_tool("list_directory".into(), serde_json::json!({"path":"/tmp"}).as_object().unwrap().clone()).await.unwrap();
        // shoudl be successfull 
        assert!(
            result.is_error == Some(false) || result.is_error.is_none(),
            "Expected tool call to be successful"
        );
        


    }

    // ---- Tester-added (PR1 re-verification) ----

    #[tokio::test]
    #[ignore = "slow (~20s): several blackhole HTTP servers + a failing stdio entry must all \
                resolve concurrently within the HTTP init bound. \
                Run with `cargo test -p agentic-loop -- --ignored test_remote_parallel_blackholes`."]
    async fn test_remote_parallel_blackholes_bound_startup() {
        let config: MCPConfig = serde_json::from_str(
            r#"{"mcpServers":{
                "bh1":{"url":"http://10.255.255.1:81/mcp"},
                "bh2":{"url":"http://10.255.255.2:81/mcp","headers":{"Authorization":"Bearer BHSECRET"}},
                "bh3":{"url":"http://192.0.2.1/mcp"},
                "dead":{"url":"http://127.0.0.1:1/mcp"},
                "bad_stdio":{"command":"definitely-not-a-real-binary-luna-t1"}
            }}"#,
        )
        .unwrap();
        let started = std::time::Instant::now();
        let mut registry = MCPServerRegistry::new();
        registry.initialize_from_config(&config).await.unwrap();
        let elapsed = started.elapsed();
        eprintln!("parallel init took {elapsed:?}; errors: {:?}", registry.failed_servers);
        // Concurrent, not serial: total must stay near one HTTP_INIT_TIMEOUT.
        assert!(
            elapsed < HTTP_INIT_TIMEOUT + std::time::Duration::from_secs(5),
            "init took {elapsed:?}"
        );
        assert_eq!(registry.failed_servers.len(), 5);
        assert!(registry.servers.is_empty());
        assert!(!format!("{:?}", registry.failed_servers).contains("BHSECRET"));
    }

    #[tokio::test]
    async fn retryable_failed_exclusions_and_unknown_names() {
        let config: MCPConfig = serde_json::from_str(
            r#"{"mcpServers":{
                "blank":{"command":"  ","url":""},
                "sse_upper":{"url":"https://h.invalid/sse","type":"SSE"},
                "oauth_empty":{"url":"https://h.invalid/mcp","auth":{}},
                "off_http":{"url":"http://127.0.0.1:1/mcp","disabled":true},
                "ok_http":{"url":"http://127.0.0.1:1/mcp"}
            }}"#,
        )
        .unwrap();
        let mut registry = MCPServerRegistry::new();
        registry.initialize_from_config(&config).await.unwrap();
        // Inject a stale failure for a name no longer in config and for the disabled one.
        registry.failed_servers.insert("not_in_config".into(), "x".into());
        registry.failed_servers.insert("off_http".into(), "x".into());
        let mut retry: Vec<_> =
            registry.retryable_failed(&config).into_iter().map(|(n, _)| n).collect();
        retry.sort();
        assert_eq!(retry, vec!["ok_http".to_string()]);
        // The deterministic-config failures are still visible as failed.
        for n in ["blank", "sse_upper"] {
            assert!(registry.failed_servers.contains_key(n), "{n}");
        }
        // OAuth without a token: NeedsAuth (not failed, not retried).
        assert!(!registry.failed_servers.contains_key("oauth_empty"));
        let statuses = registry.get_all_server_names_and_statuses().await.unwrap();
        let oe = statuses.iter().find(|s| s.server_name == "oauth_empty").unwrap();
        assert_eq!(oe.server_status, ServerStatus::NeedsAuth);
        assert!(registry.uses_oauth("oauth_empty"));
        assert!(registry.failed_servers["sse_upper"].contains("not supported"));
    }

    #[tokio::test]
    async fn single_server_upsert_and_remove() {
        let registry = RwLock::new(MCPServerRegistry::new());
        let keep: MCPServerConfig =
            serde_json::from_str(r#"{"command":"definitely-not-a-real-binary-luna-u0"}"#).unwrap();
        let keep_conn = {
            let mut reg = registry.write().await;
            seed_connection(&mut reg, "keep", &keep)
        };
        let mut rx = registry.read().await.subscribe_changes();

        // Add: connect attempt → failed (binary doesn't exist); others untouched.
        let cfg: MCPServerConfig =
            serde_json::from_str(r#"{"command":"definitely-not-a-real-binary-luna-u1"}"#).unwrap();
        MCPServerRegistry::upsert_server_shared(&registry, "new", cfg.clone()).await;
        {
            let reg = registry.read().await;
            assert!(reg.failed_servers.contains_key("new"));
            assert!(Arc::ptr_eq(&reg.servers["keep"], &keep_conn), "other servers untouched");
        }
        assert_eq!(rx.recv().await.unwrap(), "new");

        // OAuth server without a token: needs_auth, not failed.
        let oauth: MCPServerConfig =
            serde_json::from_str(r#"{"url":"https://h.invalid/mcp","auth":{}}"#).unwrap();
        MCPServerRegistry::upsert_server_shared(&registry, "oauth", oauth).await;
        assert_eq!(
            registry.read().await.auth_states.get("oauth"),
            Some(&AuthState::NeedsAuth { challenge: None })
        );

        // Disable → disabled; enable → reconnect attempted (failed again).
        let mut off = cfg.clone();
        off.disabled = true;
        MCPServerRegistry::upsert_server_shared(&registry, "new", off).await;
        {
            let reg = registry.read().await;
            assert!(reg.disabled_servers.contains("new") && !reg.failed_servers.contains_key("new"));
        }
        MCPServerRegistry::upsert_server_shared(&registry, "new", cfg).await;
        assert!(registry.read().await.failed_servers.contains_key("new"));

        // Unchanged connected server: connection kept.
        MCPServerRegistry::upsert_server_shared(&registry, "keep", keep.clone()).await;
        assert!(Arc::ptr_eq(&registry.read().await.servers["keep"], &keep_conn));
        // A UI-only change (display name) neither reconnects nor loses it.
        let renamed = MCPServerConfig { display_name: Some("Keep".into()), ..keep };
        MCPServerRegistry::upsert_server_shared(&registry, "keep", renamed).await;
        {
            let reg = registry.read().await;
            assert!(Arc::ptr_eq(&reg.servers["keep"], &keep_conn));
            assert_eq!(reg.server_config("keep").unwrap().display_name.as_deref(), Some("Keep"));
        }

        // Remove: gone everywhere, notified; unknown → false.
        while rx.try_recv().is_ok() {}
        assert!(MCPServerRegistry::remove_server_shared(&registry, "keep").await);
        assert_eq!(rx.recv().await.unwrap(), "keep");
        assert!(!MCPServerRegistry::remove_server_shared(&registry, "keep").await);
        let reg = registry.read().await;
        assert!(!reg.servers.contains_key("keep") && reg.server_config("keep").is_none());
        let names: Vec<String> =
            reg.get_all_server_names_and_statuses().await.unwrap().into_iter().map(|s| s.server_name).collect();
        assert!(!names.contains(&"keep".to_string()));
    }

    #[tokio::test]
    async fn reinit_failed_to_disabled_to_removed() {
        let mut registry = MCPServerRegistry::new();
        let a: MCPConfig = serde_json::from_str(
            r#"{"mcpServers":{"s":{"url":"http://127.0.0.1:1/mcp"},"keep":{"command":"definitely-not-a-real-binary-luna-t2"}}}"#,
        ).unwrap();
        registry.initialize_from_config(&a).await.unwrap();
        assert!(registry.failed_servers.contains_key("s"));

        // failed -> disabled: no longer failed, reported disabled once.
        let b: MCPConfig = serde_json::from_str(
            r#"{"mcpServers":{"s":{"url":"http://127.0.0.1:1/mcp","disabled":true},"keep":{"command":"definitely-not-a-real-binary-luna-t2"}}}"#,
        ).unwrap();
        registry.initialize_from_config(&b).await.unwrap();
        assert!(!registry.failed_servers.contains_key("s"));
        let st = registry.get_all_server_names_and_statuses().await.unwrap();
        let s_entries: Vec<_> = st.iter().filter(|x| x.server_name == "s").collect();
        assert_eq!(s_entries.len(), 1, "server must be listed exactly once");
        assert_eq!(s_entries[0].server_status, ServerStatus::Disabled);
        assert!(registry.retryable_failed(&b).iter().all(|(n, _)| n != "s"));

        // removed entirely: no trace left anywhere.
        let c: MCPConfig = serde_json::from_str(
            r#"{"mcpServers":{"keep":{"command":"definitely-not-a-real-binary-luna-t2"}}}"#,
        ).unwrap();
        registry.initialize_from_config(&c).await.unwrap();
        assert!(!registry.disabled_servers.contains("s"));
        assert!(!registry.server_configs.contains_key("s"));
        assert!(!registry.failed_servers.contains_key("s"));
        let st = registry.get_all_server_names_and_statuses().await.unwrap();
        assert_eq!(st.len(), 1);
        assert_eq!(st[0].server_name, "keep");

        // empty config: registry fully cleared.
        registry.initialize_from_config(&MCPConfig::new()).await.unwrap();
        assert!(registry.get_all_server_names_and_statuses().await.unwrap().is_empty());
        assert!(registry.server_configs.is_empty());
    }

    #[tokio::test]
    #[ignore = "network: live DeepWiki connect, then re-init to disable / re-enable / remove. \
                Run with `cargo test -p agentic-loop -- --ignored test_remote_reinit_live`."]
    async fn test_remote_reinit_live_connected_server() {
        let on: MCPConfig = serde_json::from_str(
            r#"{"mcpServers":{"dw":{"url":"https://mcp.deepwiki.com/mcp"}}}"#,
        ).unwrap();
        let off: MCPConfig = serde_json::from_str(
            r#"{"mcpServers":{"dw":{"url":"https://mcp.deepwiki.com/mcp","disabled":true}}}"#,
        ).unwrap();
        let mut registry = MCPServerRegistry::new();
        registry.initialize_from_config(&on).await.unwrap();
        assert!(registry.servers.contains_key("dw"), "{:?}", registry.failed_servers);
        let first = registry.servers["dw"].clone();

        // Same config again: existing connection kept (not reconnected).
        registry.initialize_from_config(&on).await.unwrap();
        assert!(Arc::ptr_eq(&first, &registry.servers["dw"]));

        // Disable: connection dropped and status disabled.
        registry.initialize_from_config(&off).await.unwrap();
        assert!(!registry.servers.contains_key("dw"));
        assert!(registry.disabled_servers.contains("dw"));
        assert!(first.read().await.client().is_none(), "disabled server must be disconnected");
        let st = registry.get_all_server_names_and_statuses().await.unwrap();
        assert_eq!(st.len(), 1);
        assert_eq!(st[0].server_status, ServerStatus::Disabled);

        // Re-enable: reconnects.
        registry.initialize_from_config(&on).await.unwrap();
        assert!(registry.servers.contains_key("dw"), "{:?}", registry.failed_servers);
        assert!(!registry.disabled_servers.contains("dw"));
        let second = registry.servers["dw"].clone();

        // Remove: connection shut down and no trace left.
        registry.initialize_from_config(&MCPConfig::new()).await.unwrap();
        assert!(registry.servers.is_empty());
        assert!(registry.get_all_server_names_and_statuses().await.unwrap().is_empty());
        assert!(second.read().await.client().is_none(), "removed server must be disconnected");
    }
}