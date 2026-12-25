//! Connection for single MCP server
//!
//! This module provides a connection manager for a single MCP server using the
//! stdio transport (local child process) or Streamable HTTP (remote server).
pub mod model;

use std::sync::Arc;
use std::time::Duration;
use rust_mcp_sdk::schema::{CallToolRequestParams, CallToolResult, RequestMetaObject};
use tracing::{debug, info, warn};

use crate::error::{AgenticLoopError, Result};
use crate::mcp_config::model::{MCPServerConfig, McpTransport};
use crate::mcp_config::redact::{redact_secrets, redact_url};

/// Default per-request transport timeout for remote (Streamable HTTP) MCP
/// servers. The SDK applies it to every request that doesn't pass its own
/// timeout, *including tool calls*, so it is deliberately generous: the agent
/// loop enforces the user-facing `server.tool_call_timeout_secs` (default
/// 240s) around each tool call. Must stay >= that default (asserted in the
/// root crate's config tests). Startup is bounded separately by
/// `mcp_servers_registry::HTTP_INIT_TIMEOUT` and [`HTTP_LIST_TOOLS_TIMEOUT`].
pub const HTTP_REQUEST_TIMEOUT: Duration = Duration::from_secs(300);
/// Explicit bound for `tools/list` on remote servers.
pub const HTTP_LIST_TOOLS_TIMEOUT: Duration = Duration::from_secs(15);
/// Retries for a failed remote request (on top of the first attempt).
pub const HTTP_MAX_RETRIES: usize = 1;

use rust_mcp_sdk::{
    mcp_client::{client_runtime, ClientHandler, McpClientOptions},
    schema::{ClientCapabilities, Implementation, RpcError},
    McpClient, RequestOptions, StdioTransport, StreamableTransportOptions, ToMcpClientHandler,
    TransportOptions,
};

fn default_client_details() -> rust_mcp_sdk::ClientDetails
{
    rust_mcp_sdk::ClientDetails {
        client_info: Implementation {
            name: "agentic-loop".into(),
            version: "0.1.0".into(),
            title: Some("Agentic Loop MCP Client".into()),
            description: Some("MCP Client for Agentic Loop".into()),
            icons: vec![],
            website_url: None,
        },
        capabilities: ClientCapabilities::default(),
    }
}

/// MCP Connection manages a connection to a single MCP server
pub struct MCPConnection {
    server_name: String,
    // Boxed: the config is large and `MCPConnection` is moved through enums
    // in the registry (clippy::large_enum_variant).
    config: Box<MCPServerConfig>,
    client: Option<Arc<dyn McpClient + Send + Sync>>,
    tools: Vec<rust_mcp_sdk::schema::Tool>,
}

impl MCPConnection {
    /// Create a new MCP connection for the given server configuration
    pub fn new(server_name: String, config: MCPServerConfig) -> Self {
        Self {
            server_name,
            config: Box::new(config),
            client: None,
            tools: Vec::new(),
        }
    }

    /// Connect to the MCP server.
    ///
    /// Stdio servers are spawned as a child process; remote servers are reached
    /// over Streamable HTTP (with optional static `headers`).
    pub async fn connect(&mut self) -> Result<&mut Self> {
        let result = match self.config.transport()? {
            McpTransport::Stdio => self.connect_stdio().await,
            McpTransport::StreamableHttp => self.connect_http().await,
        };
        result.map_err(|e| self.redact_error(e))?;
        info!(server = %self.server_name, "Successfully connected to MCP server");
        Ok(self)
    }

    /// Resolved transport of this connection's config.
    pub fn transport(&self) -> Result<McpTransport> {
        self.config.transport()
    }

    /// Scrub URL secrets, header values and the client secret from an error
    /// message before it is logged, stored or returned.
    pub fn redact_message(&self, message: &str) -> String {
        redact_secrets(message, &self.config)
    }

    fn redact_error(&self, e: AgenticLoopError) -> AgenticLoopError {
        match e {
            AgenticLoopError::MCPConnectionError(msg) => {
                AgenticLoopError::MCPConnectionError(self.redact_message(&msg))
            }
            other => other,
        }
    }

    async fn connect_stdio(&mut self) -> Result<()> {
        let command = self.config.command.clone().unwrap_or_default();
        debug!(
            server = %self.server_name,
            command = %command,
            "Starting MCP server process"
        );

        // Step 1: Define client details and capabilities
        let client_details = default_client_details();

        // Step 2: Create transport with server launch
        // Use env HashMap directly (or None if empty)`
        let env: Option<std::collections::HashMap<String, String>> = if self.config.env.is_empty() {
            None
        } else {
            Some(self.config.env.clone())
        };

        let transport = StdioTransport::create_with_server_launch(
            &command,
            self.config.args.clone(),
            env,
            TransportOptions::default(),
        )
        .map_err(|e| AgenticLoopError::MCPConnectionError(
            format!("Failed to create stdio transport: {}", e)
        ))?;

        // Step 3: Create handler
        let handler = SimpleClientHandler;

        // Step 4: Create MCP client
        let client = client_runtime::create_client(McpClientOptions::new(
            client_details,
            transport,
            handler.to_mcp_client_handler(),
        ));

        // Step 5: Start the MCP client
        client.clone().start().await
            .map_err(|e| AgenticLoopError::MCPConnectionError(
                format!("Failed to start MCP client: {}", e)
            ))?;

        self.client = Some(client);
        Ok(())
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

        if self.config.auth.is_some() {
            return Err(AgenticLoopError::MCPConnectionError(
                "OAuth not yet supported".into(),
            ));
        }

        let custom_headers = if self.config.headers.is_empty() {
            None
        } else {
            Some(self.config.headers.clone())
        };
        let transport_options = StreamableTransportOptions {
            mcp_url: url,
            request_options: RequestOptions {
                request_timeout: HTTP_REQUEST_TIMEOUT,
                max_retries: Some(HTTP_MAX_RETRIES),
                custom_headers,
                ..RequestOptions::default()
            },
        };

        let client = client_runtime::with_transport_options(
            default_client_details(),
            transport_options,
            SimpleClientHandler,
            None,
        );

        client.clone().start().await
            .map_err(|e| AgenticLoopError::MCPConnectionError(
                format!("Failed to connect to remote MCP server: {}", e)
            ))?;

        self.client = Some(client);
        Ok(())
    }

    /// Disconnect from the MCP server by shutting down the client
    pub async fn disconnect(&mut self) -> Result<()> {
        if let Some(client) = self.client.take() {
            debug!(server = %self.server_name, "Disconnecting from MCP server");
            client.shut_down().await
                .map_err(|e| AgenticLoopError::MCPConnectionError(
                    format!("Failed to shut down MCP client: {}", e)
                ))?;
        }
        Ok(())
    }

    /// Restart the MCP server: best-effort shutdown of the existing child,
    /// then reconnect and rediscover tools.
    ///
    /// The shutdown phase is bounded by a short timeout so a wedged child
    /// process (e.g. one that timed out mid tool-call) cannot stall the
    /// reconnect indefinitely.
    pub async fn restart(&mut self) -> Result<&mut Self> {
        info!(server = %self.server_name, "Restarting MCP server");

        // Best-effort disconnect; ignore errors and timeouts so a hung server
        // cannot block the reconnect.
        if self.client.is_some() {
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
        self.tools.clear();

        self.connect().await?;
        self.update_tools().await?;
        info!(server = %self.server_name, "MCP server restarted");
        Ok(self)
    }

    /// Get a reference to the MCP client (if connected)
    pub fn client(&self) -> Option<&Arc<dyn McpClient + Send + Sync>> {
        self.client.as_ref()
    }

    /// Get the server name
    pub fn server_name(&self) -> &str {
        &self.server_name

    }
    //get the tools list from the MCP server
    pub async fn update_tools(&mut self) -> Result<&mut Self> {
        let client = self.client.as_ref().ok_or_else(|| {
            AgenticLoopError::MCPConnectionError(format!(
                "MCP server '{}' is not connected",
                self.server_name
            ))
        })?;
        // Remote servers: bound tools/list explicitly, since the transport
        // default (HTTP_REQUEST_TIMEOUT) is sized for long tool calls.
        let is_http = matches!(self.config.transport(), Ok(McpTransport::StreamableHttp));
        let listed = if is_http {
            match tokio::time::timeout(HTTP_LIST_TOOLS_TIMEOUT, client.request_tool_list(None)).await {
                Ok(r) => r,
                Err(_) => {
                    return Err(AgenticLoopError::MCPConnectionError(format!(
                        "Timed out after {}s listing tools",
                        HTTP_LIST_TOOLS_TIMEOUT.as_secs()
                    )));
                }
            }
        } else {
            client.request_tool_list(None).await
        };
        match listed {
            Ok(tools_list_result) => {
                self.tools = tools_list_result.tools;
                Ok(self)
            }
            Err(e) => {
                let msg = redact_secrets(&format!("Failed to get tools list: {}", e), &self.config);
                tracing::error!("Failed to get tools list for server '{}': {}", self.server_name, msg);
                Err(AgenticLoopError::MCPConnectionError(msg))
            }
        }
    }
    //get the tools list from the MCP server
    pub fn tools(&self) -> &Vec<rust_mcp_sdk::schema::Tool> {
        &self.tools
    }
//call a tool
pub async fn call_tool(&self, name: String, arguments: serde_json::Map<String, serde_json::Value>) -> Result<CallToolResult> {
    let client = self.client.as_ref().ok_or_else(|| {
        AgenticLoopError::MCPConnectionError(format!(
            "MCP server '{}' is not connected",
            self.server_name
        ))
    })?;
    let tool_call = CallToolRequestParams {
        name,
        arguments: Some(arguments),
        meta: RequestMetaObject::default(),
        input_responses: None,
        request_state: None,
    };
    let tool_result = client.request_tool_call(tool_call).await.map_err(|e| AgenticLoopError::MCPConnectionError(
        redact_secrets(&format!("Failed to call tool: {}", e), &self.config)
    ))?;
    Ok(tool_result)
}

}

/// Simple client handler implementation
struct SimpleClientHandler;

#[async_trait::async_trait]
impl ClientHandler for SimpleClientHandler {
    // Use default implementations for all handler methods
    // Override specific methods as needed for custom behavior
    /// Forward the MCP server's stderr lines to the `mcp_stderr` tracing target.
    /// (The SDK's stderr reader is no longer busy-looping since v1.0, so the old
    /// NoStderrTransport workaround is gone; this keeps the previous log routing.)
    async fn handle_process_error(
        &self,
        error_message: String,
        _runtime: &dyn McpClient,
    ) -> std::result::Result<(), RpcError> {
        warn!(target: "mcp_stderr", "{}", error_message);
        Ok(())
    }
}


#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    //WARNING: This test will run "npx -y @modelcontextprotocol/server-everything@latest" -
    //It will fail if npx is not installed or not in the path!
    //NOTE: rust-mcp-sdk 2.x speaks the stateless MCP 2026-07-28 protocol (no initialize
    //handshake). Legacy servers that require initialization first (e.g. mcp-shell-server)
    //are NOT compatible and will answer tools/list with -32602.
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
        let text = tool_result.content.first().unwrap().as_text_content().unwrap().text.clone();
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
    async fn test_http_with_auth_reports_oauth_unsupported() {
        let mut conn = MCPConnection::new("oauth".into(), MCPServerConfig {
            url: Some("https://example.invalid/mcp".into()),
            auth: Some(crate::mcp_config::model::McpAuthSettings::default()),
            ..Default::default()
        });
        let err = conn.connect().await.err().expect("must fail").to_string();
        assert!(err.contains("OAuth not yet supported"), "{err}");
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
        let text = r.content.first().unwrap().as_text_content().unwrap().text.clone();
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
        let text = r.content.first().unwrap().as_text_content().unwrap().text.clone();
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
        // NOTE: the SDK's `start()` may return Ok for an unreachable endpoint;
        // the failure must then surface at the first request (registry calls
        // `update_tools` right after `connect`, mirroring `init_server`).
        let res = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            conn.connect().await?;
            conn.update_tools().await.map(|_| ())
        })
        .await
        .expect("connect+list_tools to closed port must not hang");
        let err = res.expect_err("must fail").to_string();
        assert!(!err.contains("LEAKME"), "{err}");
    }

    #[tokio::test]
    async fn test_entry_without_url_or_command_fails_on_connect() {
        let mut conn = MCPConnection::new("empty".into(), MCPServerConfig::default());
        let err = conn.connect().await.err().expect("must fail").to_string();
        assert!(err.contains("url") && err.contains("command"), "{err}");
    }
}
