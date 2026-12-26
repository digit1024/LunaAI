//! OAuth 2.1 (authorization code + PKCE) for remote MCP servers.
pub mod flow;
pub mod store;

pub use flow::{
    APP_REDIRECT_URI, CallbackParams, CompletedFlow, McpOAuthService, OAuthFlowError, OAuthServiceConfig, PendingFlowInfo,
    RedirectKind, StartedFlow,
};
