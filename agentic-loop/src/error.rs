use thiserror::Error;

/// Error types for the agentic loop library
#[derive(Error, Debug)]
pub enum AgenticLoopError {
    #[error("Generic error: {0}")]
    Generic(String),
    
    /// MCP configuration errors
    #[error("MCP config file not found: {0}")]
    MCPConfigNotFound(String),
    
    #[error("Failed to read MCP config file: {0}")]
    MCPConfigReadError(#[from] std::io::Error),
    
    #[error("Failed to parse MCP config JSON: {0}")]
    MCPConfigParseError(#[from] serde_json::Error),

    #[error("Failed to connect to MCP server: {0}")]
    MCPConnectionError(String),

    /// A remote MCP server rejected the connection because authorization is
    /// required (HTTP 401/403 with a `WWW-Authenticate` challenge). Distinct
    /// from [`Self::MCPConnectionError`] so an OAuth flow can react to it.
    #[error("MCP server requires authorization: {0}")]
    MCPAuthRequired(String),
}




/// Result type alias for agentic loop operations
pub type Result<T> = std::result::Result<T, AgenticLoopError>;

