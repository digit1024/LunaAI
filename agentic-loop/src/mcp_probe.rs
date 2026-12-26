//! Probe a remote MCP URL before it is added: does it speak MCP, does it
//! need a sign-in, which authorization server? Nothing is persisted and no
//! client is registered.
//!
//! 1. MCP connect + `tools/list` without credentials (or with the given
//!    headers), bounded by the caller's timeout;
//! 2. on "authorization required": OAuth discovery from the 401 challenge
//!    (RFC 9728 protected resource metadata → RFC 8414 / OIDC, rmcp's
//!    `AuthorizationManager`, same as the sign-in flow). Discovered metadata
//!    means OAuth; a 401 without metadata means the server wants static
//!    headers (API key);
//! 3. any other failure: one plain JSON-RPC POST (no redirects) tells a bare
//!    401/403 (needs headers) from "reachable but not an MCP endpoint" and
//!    from "unreachable".
//!
//! The caller is responsible for vetting the URL (SSRF guard). Errors are
//! redacted (no header values, no URL secrets).

use std::collections::HashMap;
use std::time::Duration;

use rmcp::transport::auth::AuthorizationManager;

use crate::error::AgenticLoopError;
use crate::mcp_config::model::MCPServerConfig;
use crate::mcp_connection::MCPConnection;

/// Result of [`probe_remote`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeOutcome {
    /// Connected without a sign-in (with the given headers, if any).
    NoAuth { tools: Vec<String> },
    /// Needs an OAuth sign-in; what discovery found.
    OAuth(OAuthDiscovery),
    /// 401 / authorization required, but no OAuth metadata: static headers
    /// (API key) are needed.
    NeedsHeaders { error: String },
    /// Reachable, but the MCP handshake failed.
    NotMcp { error: String },
    /// Connection failed or timed out.
    Unreachable { error: String },
}

/// OAuth facts of a protected MCP server.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OAuthDiscovery {
    pub issuer: Option<String>,
    pub scopes: Vec<String>,
    /// RFC 7591 dynamic client registration endpoint advertised.
    pub dcr_supported: bool,
    /// Client ID metadata documents (CIMD) supported.
    pub cimd_supported: bool,
}

impl OAuthDiscovery {
    /// A client id must be registered by hand (no DCR, no CIMD; e.g. GitHub).
    pub fn needs_client_id(&self) -> bool {
        !self.dcr_supported && !self.cimd_supported
    }
}

/// OAuth discovery for `url` from an optional `WWW-Authenticate` challenge.
/// `Ok(None)`: nothing published (only synthesized fallback endpoints).
pub async fn discover_oauth(url: &str, challenge: Option<&str>) -> Result<Option<OAuthDiscovery>, String> {
    let manager = AuthorizationManager::new(url).await.map_err(|e| e.to_string())?;
    let resolution = manager.resolve_metadata_from_challenge(challenge).await.map_err(|e| e.to_string())?;
    if !resolution.source.is_discovered() {
        return Ok(None);
    }
    let md = resolution.metadata;
    let cimd_supported = md
        .additional_fields
        .get("client_id_metadata_document_supported")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    Ok(Some(OAuthDiscovery {
        issuer: md.issuer.clone(),
        scopes: md.scopes_supported.clone().unwrap_or_default(),
        dcr_supported: md.registration_endpoint.as_deref().is_some_and(|e| !e.trim().is_empty()),
        cimd_supported,
    }))
}

/// HTTP status of a plain JSON-RPC `ping` POST to `url` (with `headers`,
/// no redirects, body not read); `Err` when nothing answers.
async fn plain_post_status(url: &str, headers: &HashMap<String, String>, timeout: Duration) -> Result<u16, String> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .build()
        .map_err(|e| e.to_string())?;
    let mut req = client
        .post(url)
        .header(http::header::CONTENT_TYPE, "application/json")
        .header(http::header::ACCEPT, "application/json, text/event-stream")
        .body(r#"{"jsonrpc":"2.0","id":0,"method":"ping"}"#);
    for (k, v) in headers {
        req = req.header(k.as_str(), v.as_str());
    }
    req.send().await.map(|r| r.status().as_u16()).map_err(|e| {
        let mut s = e.to_string();
        if let Some(u) = e.url() {
            s = s.replace(u.as_str(), "<url>");
        }
        s
    })
}

/// Probe `url` (see module docs). Each step is bounded by `timeout`.
pub async fn probe_remote(url: &str, headers: HashMap<String, String>, timeout: Duration) -> ProbeOutcome {
    let cfg = MCPServerConfig { url: Some(url.to_string()), headers: headers.clone(), ..Default::default() };
    let mut conn = MCPConnection::new("probe".into(), cfg);
    let result = tokio::time::timeout(timeout, conn.connect_and_list()).await;
    let outcome = match result {
        Ok(Ok(())) => {
            let tools = conn.tools().iter().map(|t| t.name.to_string()).collect();
            ProbeOutcome::NoAuth { tools }
        }
        Ok(Err(AgenticLoopError::MCPAuthRequired(msg))) => {
            let challenge = conn.auth_challenge().map(str::to_string);
            match tokio::time::timeout(timeout, discover_oauth(url, challenge.as_deref())).await {
                Ok(Ok(Some(d))) => ProbeOutcome::OAuth(d),
                Ok(Ok(None)) => ProbeOutcome::NeedsHeaders {
                    error: "the server requires credentials but publishes no OAuth metadata; add the API key header it expects".into(),
                },
                Ok(Err(e)) => ProbeOutcome::NeedsHeaders {
                    error: conn.redact_message(&format!("authorization required ({msg}); OAuth discovery failed: {e}")),
                },
                Err(_) => ProbeOutcome::NeedsHeaders {
                    error: "authorization required; OAuth discovery timed out".into(),
                },
            }
        }
        Ok(Err(e)) => {
            // A bare 401/403 (no OAuth challenge) is not typed as
            // "authorization required" by the transport: ask once more.
            let error = conn.redact_message(&e.to_string());
            match plain_post_status(url, &headers, timeout.min(Duration::from_secs(5))).await {
                Ok(401 | 403) => ProbeOutcome::NeedsHeaders {
                    error: "the server rejected the request as unauthorized and publishes no OAuth metadata; add the API key header it expects".into(),
                },
                Ok(_) => ProbeOutcome::NotMcp { error },
                Err(_) => ProbeOutcome::Unreachable { error },
            }
        }
        Err(_) => ProbeOutcome::Unreachable {
            error: format!("no answer within {}s", timeout.as_secs()),
        },
    };
    if conn.client().is_some() {
        let _ = tokio::time::timeout(Duration::from_secs(2), conn.disconnect()).await;
    }
    outcome
}
