//! Connection for single MCP server
//!
//! This module provides a connection manager for a single MCP server using stdio transport.
pub mod model;

use std::sync::Arc;
use std::time::Duration;
use rust_mcp_sdk::schema::{CallToolRequestParams, CallToolResult, RequestMetaObject};
use tracing::{debug, info, warn};

use crate::error::{AgenticLoopError, Result};
use crate::mcp_config::model::MCPServerConfig;

use rust_mcp_sdk::{
    mcp_client::{client_runtime, ClientHandler, McpClientOptions},
    schema::{ClientCapabilities, Implementation, RpcError},
    McpClient, StdioTransport, ToMcpClientHandler, TransportOptions,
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
    config: MCPServerConfig,
    client: Option<Arc<dyn McpClient + Send + Sync>>,
    tools: Vec<rust_mcp_sdk::schema::Tool>,
}

impl MCPConnection {
    /// Create a new MCP connection for the given server configuration
    pub fn new(server_name: String, config: MCPServerConfig) -> Self {
        Self {
            server_name,
            config,
            client: None,
            tools: Vec::new(),
        }
    }

    /// Connect to the MCP server by spawning the process and establishing the connection
    pub async fn connect(&mut self) -> Result<&mut Self> {
        debug!(
            server = %self.server_name,
            command = %self.config.command,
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
            &self.config.command,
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

        info!(server = %self.server_name, "Successfully connected to MCP server");
        Ok(self)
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
        match client.request_tool_list(None).await {
            Ok(tools_list_result) => {
                self.tools = tools_list_result.tools;
                Ok(self)
            }
            Err(e) => {
                tracing::error!("Failed to get tools list for server '{}': {}", self.server_name, e);
                Err(AgenticLoopError::MCPConnectionError(
                    format!("Failed to get tools list: {}", e)
                ))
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
        format!("Failed to call tool: {}", e)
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
            command: "npx".into(),
            args: vec!["-y".into(), "@modelcontextprotocol/server-everything@latest".into()],
            env: HashMap::new(),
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
}