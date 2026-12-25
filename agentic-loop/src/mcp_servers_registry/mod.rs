use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use rust_mcp_sdk::schema::CallToolResult;
use tokio::sync::RwLock;
use tracing::{error, warn};

use crate::{
    error::{AgenticLoopError, Result},
    mcp_config::model::{MCPServerConfig, McpTransport},
    mcp_connection::MCPConnection,
    mcp_servers_registry::model::{ServerStatus, ServerWithStatus},
};
pub mod model;

enum ServerInitResult {
    Connected {
        name: String,
        connection: MCPConnection,
    },
    Failed {
        name: String,
        error: String,
    },
}

/// Outcome of probing (trying to connect) one MCP server, captured *without*
/// mutating registry state. Lets a background retry run the (potentially slow
/// or hanging) connect/handshake outside the registry lock, then commit the
/// result in a short critical section.
pub enum ServerProbe {
    Connected {
        name: String,
        connection: MCPConnection,
    },
    Failed {
        name: String,
        error: String,
    },
}

/// Upper bound for connecting to a remote (Streamable HTTP) server and
/// listing its tools during init/retry, so an unreachable endpoint cannot
/// stall startup.
pub const HTTP_INIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);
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

async fn init_server(name: String, config: MCPServerConfig) -> ServerInitResult {
    let is_http = matches!(config.transport(), Ok(McpTransport::StreamableHttp));
    let mut conn = MCPConnection::new(name.clone(), config);

    let result = {
        let fut = async {
            conn.connect().await?;
            conn.update_tools().await?;
            Ok::<(), AgenticLoopError>(())
        };
        if is_http {
            match tokio::time::timeout(HTTP_INIT_TIMEOUT, fut).await {
                Ok(r) => r,
                Err(_) => Err(AgenticLoopError::MCPConnectionError(format!(
                    "Timed out after {}s connecting to remote MCP server",
                    HTTP_INIT_TIMEOUT.as_secs()
                ))),
            }
        } else {
            fut.await
        }
    };

    match result {
        Ok(()) => ServerInitResult::Connected {
            name,
            connection: conn,
        },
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
//Registry of MCP servers with connections to the servers
pub struct MCPServerRegistry {
    pub servers: HashMap<String, Arc<RwLock<crate::mcp_connection::MCPConnection>>>,
    
    
    pub tools_white_list: Vec<String>, // tool_name -> enabled
    pub failed_servers: HashMap<String, String>, // server_name -> error_message
    /// Servers present in config with `disabled: true` (never connected).
    pub disabled_servers: HashSet<String>,
    /// Config snapshot per server name (from the last `initialize_from_config`),
    /// used by status views (transport, url, display name). Never expose
    /// header values or secrets from it.
    pub server_configs: HashMap<String, MCPServerConfig>,
}

impl Default for MCPServerRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl MCPServerRegistry {
    pub fn new() -> Self {
        Self {
            servers: HashMap::new(),
    
            tools_white_list: Vec::new(),
            failed_servers: HashMap::new(),
            disabled_servers: HashSet::new(),
            server_configs: HashMap::new(),
        }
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
        for stale in known.iter().filter(|n| !config.servers.contains_key(*n)) {
            if let Some(conn) = self.servers.remove(stale) {
                to_disconnect.push(conn);
            }
            self.failed_servers.remove(stale);
            self.disabled_servers.remove(stale);
            self.server_configs.remove(stale);
        }

        for (server_name, server_config) in config.servers.iter() {
            server_config.validate(server_name);
            let changed = self.server_configs.get(server_name) != Some(server_config);
            self.server_configs
                .insert(server_name.clone(), server_config.clone());
            self.failed_servers.remove(server_name);
            self.disabled_servers.remove(server_name);
            if (server_config.disabled || changed)
                && let Some(conn) = self.servers.remove(server_name)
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
            .map(|(server_name, server_config)| {
                init_server(server_name.clone(), server_config.clone())
            });
        let results = futures::future::join_all(init_futures).await;

        for result in results {
            match result {
                ServerInitResult::Connected { name, connection } => {
                    self.servers
                        .insert(name, Arc::new(RwLock::new(connection)));
                }
                ServerInitResult::Failed { name, error } => {
                    self.failed_servers.insert(name, error);
                }
            }
        }
        Ok(self)
    }

    /// Servers recorded as failed during initialization that still have a
    /// matching entry in `config`, so they can be retried. Entries that can
    /// never succeed by retrying (disabled, invalid transport, OAuth not yet
    /// supported) are skipped. Returns `(server_name, server_config)` pairs.
    pub fn retryable_failed(
        &self,
        config: &crate::mcp_config::MCPConfig,
    ) -> Vec<(String, MCPServerConfig)> {
        self.failed_servers
            .keys()
            .filter_map(|name| config.servers.get(name).cloned().map(|cfg| (name.clone(), cfg)))
            .filter(|(_, cfg)| !cfg.disabled && cfg.transport().is_ok() && cfg.auth.is_none())
            .collect()
    }

    /// Attempt to connect the given servers concurrently **without** mutating
    /// registry state, so a slow or hanging server cannot block concurrent
    /// readers (tool calls, status endpoint) while holding the registry lock.
    /// Pair the result with [`commit_probe_results`] under a short write lock.
    pub async fn probe_servers(entries: Vec<(String, MCPServerConfig)>) -> Vec<ServerProbe> {
        let results =
            futures::future::join_all(entries.into_iter().map(|(name, cfg)| init_server(name, cfg)))
                .await;
        results
            .into_iter()
            .map(|r| match r {
                ServerInitResult::Connected { name, connection } => {
                    ServerProbe::Connected { name, connection }
                }
                ServerInitResult::Failed { name, error } => ServerProbe::Failed { name, error },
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
                    self.servers.insert(name.clone(), Arc::new(RwLock::new(connection)));
                    recovered.push(name);
                }
                ServerProbe::Failed { name, error } => {
                    // Only refresh the message if the server is still tracked
                    // as failed (it may have been enabled/removed meanwhile).
                    if self.failed_servers.contains_key(&name) {
                        self.failed_servers.insert(name, error);
                    }
                }
            }
        }
        recovered
    }

    /// Get the tools list from the MCP servers
    pub async fn get_enabled_tools(&self) -> Result<Vec<rust_mcp_sdk::schema::Tool>> {
        
        //otherwise return only the tools in the tools_white_list
        let mut tools = Vec::new();
        for server_connection in self.servers.values() {
            
                let server_tools = server_connection.read().await.tools().iter().filter(|tool| self.tools_white_list.contains(&tool.name.clone())).cloned().collect::<Vec<rust_mcp_sdk::schema::Tool>>();
                tools.extend(server_tools.clone());
            }
        Ok(tools)
    }

    pub async fn get_all_tools(&self) -> Result<Vec<rust_mcp_sdk::schema::Tool>> {
        let mut tools = Vec::new();
        for server_connection in self.servers.values() {
            let server_tools = server_connection.read().await.tools().to_vec();
            tools.extend(server_tools.clone());
        }
        Ok(tools)
    }
    pub async fn get_all_tools_by_server_name(&self, server_name: &str) -> Result<Vec<rust_mcp_sdk::schema::Tool>> {
        if let Some(server_connection) = self.servers.get(server_name) {
            let server_tools = server_connection.read().await.tools().to_vec();
            Ok(server_tools)
        } else {
            Ok(Vec::new()) // Return empty vec if server not found
        }
    }
    pub async fn get_enabled_tools_by_server_name(&self, server_name: &str) -> Result<Vec<rust_mcp_sdk::schema::Tool>> {
        if let Some(server_connection) = self.servers.get(server_name) {
            let server_tools = server_connection.read().await.tools().iter().filter(|tool| self.tools_white_list.contains(&tool.name.clone())).cloned().collect::<Vec<rust_mcp_sdk::schema::Tool>>();
            Ok(server_tools)
        } else {
            Ok(Vec::new()) // Return empty vec if server not found
        }
    }
    
    /// Config entry for a server, if known.
    pub fn server_config(&self, server_name: &str) -> Option<&MCPServerConfig> {
        self.server_configs.get(server_name)
    }

    pub async fn get_all_server_names_and_statuses(&self) -> Result<Vec<ServerWithStatus>> {
        let mut  all_servers_with_statuses = self.servers.keys().cloned().collect::<Vec<String>>().iter().map(|name| ServerWithStatus { server_name: name.clone(), server_status: ServerStatus::Connected }).collect::<Vec<ServerWithStatus>>() ;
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
        let mut tools = Vec::new();
        for server_connection in self.servers.values() {
            let server_tools = server_connection.read().await.tools().to_vec();
            tools.extend(server_tools.clone());
        }
        self.tools_white_list.extend(tools.iter().map(|tool| tool.name.clone()));
    }
    //disables all tools
    pub async fn disable_all_tools(&mut self) {
        self.tools_white_list.clear();
    }
    //disable  tool by server name 
    pub async fn disable_tool_by_server_name(&mut self, server_name: &str) {
        if let Some(server_connection) = self.servers.get(server_name) {
            let tool_names: Vec<String> = server_connection.read().await.tools().iter().map(|tool| tool.name.clone()).collect();
            for tool_name in tool_names {
                self.disable_tool(&tool_name).await;
            }
        } else {
            tracing::warn!(server_name = %server_name, "Server not found in registry, skipping disable_tool_by_server_name");
        }
    }
    //enable tool by server name
    pub async fn enable_tools_by_server_name(&mut self, server_name: &str) {
        if let Some(server_connection) = self.servers.get(server_name) {
            let tool_names: Vec<String> = server_connection.read().await.tools().iter().map(|tool| tool.name.clone()).collect();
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

    //call tool 
    pub async fn call_tool(&mut self, tool_name: String, arguments: serde_json::Map<String, serde_json::Value>) -> Result<CallToolResult> {
        //find the server connection for the tool
        for server_connection in self.servers.values() {
            let connection_guard = server_connection.read().await;
            if connection_guard.tools().iter().any(|tool| tool.name == tool_name) {
                // Found the server with this tool, drop the guard and call the tool
                drop(connection_guard);
                return server_connection.read().await.call_tool(tool_name, arguments).await;
            }
        }
        Err(AgenticLoopError::MCPConnectionError(
            format!("Tool '{}' not found in any MCP server", tool_name)
        ))
    }

    /// Find the name of the MCP server that owns a tool, if any.
    pub async fn find_server_for_tool(&self, tool_name: &str) -> Option<String> {
        for (server_name, server_connection) in self.servers.iter() {
            if server_connection
                .read()
                .await
                .tools()
                .iter()
                .any(|tool| tool.name == tool_name)
            {
                return Some(server_name.clone());
            }
        }
        None
    }

    /// Restart a registered MCP server by name.
    ///
    /// Best-effort shuts down the existing child process, re-spawns it, and
    /// re-discovers tools. Returns an error if the server is not registered
    /// or if the reconnect/tool-discovery fails.
    pub async fn restart_server(&self, server_name: &str) -> Result<()> {
        let server_connection = self.servers.get(server_name).ok_or_else(|| {
            AgenticLoopError::MCPConnectionError(format!(
                "Server '{}' not found in registry",
                server_name
            ))
        })?;
        server_connection.write().await.restart().await?;
        Ok(())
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
        assert_eq!(registry.failed_servers.len(), 5, "{:?}", registry.failed_servers);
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
        let conn = Arc::new(RwLock::new(MCPConnection::new(name.into(), cfg.clone())));
        registry.servers.insert(name.into(), conn.clone());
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
        for n in ["blank", "sse_upper", "oauth_empty"] {
            assert!(registry.failed_servers.contains_key(n), "{n}");
        }
        assert!(registry.failed_servers["oauth_empty"].contains("OAuth not yet supported"));
        assert!(registry.failed_servers["sse_upper"].contains("not supported"));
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