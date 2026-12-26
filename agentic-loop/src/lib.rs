//! Agentic Loop Library
//!
//! A library for implementing agentic loop execution patterns.

pub mod error;
pub mod mcp_config;
pub mod mcp_connection;
pub mod mcp_servers_registry;
pub mod mcp_oauth;
pub mod mcp_probe;

/// MCP protocol types used in this crate's public API, re-exported from the
/// official `rmcp` SDK so dependents don't need a direct `rmcp` dependency.
pub mod mcp {
    pub use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock, TextContent, Tool};
}

/// Module prelude for common imports
pub mod prelude {
    pub use crate::error::{AgenticLoopError, Result};
    pub use crate::mcp_config;
}



