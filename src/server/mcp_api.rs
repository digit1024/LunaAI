//! MCP server status views and the remote-MCP OAuth HTTP API.
//!
//! - [`mcp_server_infos`] / [`mcp_server_info`]: the one builder of the
//!   `MCPServerInfo` DTO, shared by `GET /api/mcp-servers`, the endpoints
//!   below and the `mcp_server_updated` WebSocket event.
//! - OAuth endpoints (all behind the api_key layer): the client owns the
//!   browser; the authorization server redirects to the client, which relays
//!   the callback (`code` + `state`, or the whole URL) to `oauth/complete`.
//! - [`spawn_mcp_event_forwarder`]: per WebSocket connection, turns registry
//!   status-change notifications into `McpServerUpdated` / `McpServerRemoved`.
//!
//! Responses and logs never contain tokens, authorization codes, `state`
//! values, client secrets or header values.

use super::dto::{MCPServerInfo, MCPServerStatus, ServerEvent};
use super::handlers::ServerContext;
use agentic_loop::mcp_oauth::{CallbackParams, OAuthFlowError, RedirectKind};
use agentic_loop::mcp_servers_registry::MCPServerRegistry;
use agentic_loop::mcp_servers_registry::model::ServerStatus;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc};

/// Transport / auth / url / display name of a server config for the status
/// DTO. Never includes header values or secrets.
pub(super) fn mcp_server_descriptor(
    cfg: Option<&agentic_loop::mcp_config::model::MCPServerConfig>,
) -> (&'static str, &'static str, Option<String>, Option<String>) {
    use agentic_loop::mcp_config::model::McpTransport;
    let Some(cfg) = cfg else {
        return ("stdio", "none", None, None);
    };
    let is_http = matches!(cfg.transport(), Ok(McpTransport::StreamableHttp));
    let auth = if cfg.auth.is_some() {
        "oauth"
    } else if !cfg.headers.is_empty() {
        "headers"
    } else {
        "none"
    };
    if is_http {
        // Remote URLs may embed credentials (query keys, token path segments).
        let url = cfg
            .url
            .as_deref()
            .map(agentic_loop::mcp_config::redact::redact_url);
        ("http", auth, url, cfg.display_name.clone())
    } else {
        ("stdio", "none", None, cfg.display_name.clone())
    }
}

/// Status entries of all servers (or just `only`), built under one read
/// lock from tool snapshots (never waits on a busy connection).
async fn build_infos(registry: &MCPServerRegistry, only: Option<&str>) -> Vec<MCPServerInfo> {
    let Ok(statuses) = registry.get_all_server_names_and_statuses().await else {
        return Vec::new();
    };
    let mut tool_names: std::collections::HashMap<String, Vec<String>> = registry
        .tools_by_server()
        .into_iter()
        .map(|(name, tools)| (name, tools.iter().map(|t| t.name.to_string()).collect()))
        .collect();
    let mut infos: Vec<MCPServerInfo> = statuses
        .into_iter()
        .filter(|s| only.is_none_or(|n| n == s.server_name))
        .map(|server| {
            let mut d = mcp_server_descriptor(registry.server_config(&server.server_name));
            // Remote servers that turned out to need OAuth (401 challenge,
            // stored tokens) report "oauth" even without `auth` in config.
            if d.0 == "http" && registry.uses_oauth(&server.server_name) {
                d.1 = "oauth";
            }
            let (transport, auth, url, display_name) = d;
            let tools: Vec<String> = match &server.server_status {
                // Expired / re-authorizing sessions keep their cached tool
                // list (shown greyed by the clients).
                ServerStatus::Connected | ServerStatus::AuthExpired | ServerStatus::Authorizing => {
                    tool_names.remove(&server.server_name).unwrap_or_default()
                }
                ServerStatus::Failed(_) | ServerStatus::Disabled | ServerStatus::NeedsAuth => Vec::new(),
            };
            MCPServerInfo {
                name: server.server_name,
                display_name,
                transport,
                auth,
                url,
                tool_count: tools.len() as u32,
                tools,
                account_label: None,
                scopes: Vec::new(),
                expires_at: None,
                status: match server.server_status {
                    ServerStatus::Connected => MCPServerStatus::Connected,
                    ServerStatus::Failed(error) => MCPServerStatus::Failed { error },
                    ServerStatus::Disabled => MCPServerStatus::Disabled,
                    ServerStatus::NeedsAuth => MCPServerStatus::NeedsAuth,
                    ServerStatus::Authorizing => MCPServerStatus::Authorizing,
                    ServerStatus::AuthExpired => MCPServerStatus::AuthExpired,
                },
            }
        })
        .collect();
    infos.sort_by(|a, b| a.name.cmp(&b.name));
    infos
}

/// Add the non-secret OAuth summary (account label, scopes, expiry) from the
/// token store. Runs outside the registry lock.
async fn add_oauth_summaries(ctx: &ServerContext, infos: &mut [MCPServerInfo]) {
    let store = ctx.mcp_oauth.store();
    for info in infos.iter_mut().filter(|i| i.auth == "oauth") {
        if let Some(sum) = store.summary(&info.name).await.filter(|s| s.has_tokens) {
            info.account_label = sum.account_label;
            info.scopes = sum.scopes;
            info.expires_at = sum.expires_at;
        }
    }
}

/// All MCP servers, sorted by name.
pub(super) async fn mcp_server_infos(ctx: &ServerContext) -> Vec<MCPServerInfo> {
    let mut infos = {
        let registry = ctx.mcp_registry.read().await;
        build_infos(&registry, None).await
    };
    add_oauth_summaries(ctx, &mut infos).await;
    infos
}

/// One MCP server (`None`: not configured / removed).
pub(super) async fn mcp_server_info(ctx: &ServerContext, name: &str) -> Option<MCPServerInfo> {
    let mut infos = {
        let registry = ctx.mcp_registry.read().await;
        build_infos(&registry, Some(name)).await
    };
    add_oauth_summaries(ctx, &mut infos).await;
    infos.into_iter().next()
}

#[derive(Debug, Serialize)]
pub struct ListMCPServersResponse {
    pub servers: Vec<MCPServerInfo>,
}

pub async fn list_mcp_servers_handler(State(ctx): State<Arc<ServerContext>>) -> Json<ListMCPServersResponse> {
    Json(ListMCPServersResponse {
        servers: mcp_server_infos(&ctx).await,
    })
}

// ---------------------------------------------------------------------------
// Errors

/// JSON error body: `{"error": "<message>", "code": "<machine code>"}`.
#[derive(Debug, Serialize)]
struct ApiError {
    error: String,
    code: &'static str,
}

pub(super) fn api_error(status: StatusCode, code: &'static str, error: impl Into<String>) -> Response {
    (status, Json(ApiError { error: error.into(), code })).into_response()
}

/// Map a sign-in error to a status code and a secret-free body.
fn flow_error(e: OAuthFlowError) -> Response {
    let (status, code) = match &e {
        OAuthFlowError::UnknownServer(_) => (StatusCode::NOT_FOUND, "unknown_server"),
        OAuthFlowError::UnknownState => (StatusCode::BAD_REQUEST, "unknown_state"),
        OAuthFlowError::Expired => (StatusCode::BAD_REQUEST, "expired"),
        OAuthFlowError::IssuerMismatch => (StatusCode::BAD_REQUEST, "issuer_mismatch"),
        OAuthFlowError::Denied(_) => (StatusCode::BAD_REQUEST, "denied"),
        OAuthFlowError::NotRemote(_) => (StatusCode::CONFLICT, "not_remote"),
        OAuthFlowError::Disabled(_) => (StatusCode::CONFLICT, "disabled"),
        OAuthFlowError::RedirectNotRegistered(_) => (StatusCode::CONFLICT, "redirect_not_registered"),
        OAuthFlowError::Registration(_) => (StatusCode::BAD_GATEWAY, "registration_failed"),
        OAuthFlowError::OAuth(_) => (StatusCode::BAD_GATEWAY, "oauth_error"),
        OAuthFlowError::Connect(_) => (StatusCode::BAD_GATEWAY, "connect_failed"),
        OAuthFlowError::Store(_) => (StatusCode::INTERNAL_SERVER_ERROR, "token_store"),
        OAuthFlowError::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
    };
    if status.is_server_error() {
        tracing::warn!(code, error = %e, "MCP OAuth request failed");
    } else {
        tracing::info!(code, error = %e, "MCP OAuth request rejected");
    }
    api_error(status, code, e.to_string())
}

/// The server's entry, or 404.
async fn info_or_404(ctx: &ServerContext, name: &str) -> Response {
    match mcp_server_info(ctx, name).await {
        Some(info) => Json(info).into_response(),
        None => api_error(StatusCode::NOT_FOUND, "unknown_server", format!("unknown MCP server '{name}'")),
    }
}

/// `Some(404 response)` when `name` is not configured.
async fn unknown_server(ctx: &ServerContext, name: &str) -> Option<Response> {
    if ctx.mcp_registry.read().await.server_config(name).is_some() {
        None
    } else {
        Some(api_error(StatusCode::NOT_FOUND, "unknown_server", format!("unknown MCP server '{name}'")))
    }
}

// ---------------------------------------------------------------------------
// OAuth endpoints

#[derive(Debug, Default, Deserialize)]
pub struct OAuthStartRequest {
    /// `loopback` (default) | `app` | `paste`.
    #[serde(default)]
    pub redirect_kind: RedirectKind,
}

#[derive(Debug, Serialize)]
pub struct OAuthStartResponse {
    pub flow_id: String,
    pub authorization_url: String,
    pub redirect_uri: String,
    pub issuer: String,
    pub expires_at: u64,
}

/// `POST /api/mcp-servers/{name}/oauth/start` `{redirect_kind}`.
pub async fn oauth_start_handler(
    State(ctx): State<Arc<ServerContext>>,
    Path(name): Path<String>,
    body: Option<Json<OAuthStartRequest>>,
) -> Response {
    let kind = body.map(|Json(b)| b.redirect_kind).unwrap_or_default();
    match ctx.mcp_oauth.start_flow(&name, kind).await {
        Ok(f) => Json(OAuthStartResponse {
            flow_id: f.flow_id,
            authorization_url: f.authorization_url,
            redirect_uri: f.redirect_uri,
            issuer: f.issuer,
            expires_at: f.expires_at,
        })
        .into_response(),
        Err(e) => flow_error(e),
    }
}

/// `oauth/complete` body: `{callback_url}`, `{state, code, iss?}` or
/// `{state, error, error_description?}`.
#[derive(Default, Deserialize)]
pub struct OAuthCompleteRequest {
    #[serde(default)]
    pub callback_url: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub iss: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub error_description: Option<String>,
}

/// `POST /api/mcp-servers/oauth/complete`: relay of the authorization
/// callback from the client. Returns the server's updated entry.
pub async fn oauth_complete_handler(
    State(ctx): State<Arc<ServerContext>>,
    Json(req): Json<OAuthCompleteRequest>,
) -> Response {
    let params = match req.callback_url.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
        Some(url) => match CallbackParams::from_url(url) {
            Ok(p) => p,
            Err(_) => return api_error(StatusCode::BAD_REQUEST, "invalid_callback", "not a valid callback URL"),
        },
        None => CallbackParams {
            code: req.code,
            state: req.state,
            iss: req.iss,
            error: req.error,
            error_description: req.error_description,
        },
    };
    if params.state.is_none() {
        return api_error(StatusCode::BAD_REQUEST, "missing_state", "the callback has no state parameter");
    }
    if params.error.is_none() && params.code.is_none() {
        return api_error(StatusCode::BAD_REQUEST, "missing_code", "the callback has neither code nor error");
    }
    match ctx.mcp_oauth.complete_from_params(params).await {
        Ok(done) => info_or_404(&ctx, &done.server).await,
        Err(e) => flow_error(e),
    }
}

/// `POST /api/mcp-servers/{name}/oauth/cancel`.
pub async fn oauth_cancel_handler(State(ctx): State<Arc<ServerContext>>, Path(name): Path<String>) -> Response {
    if let Some(resp) = unknown_server(&ctx, &name).await {
        return resp;
    }
    ctx.mcp_oauth.cancel_flow(&name).await;
    info_or_404(&ctx, &name).await
}

/// `POST /api/mcp-servers/{name}/oauth/disconnect`: delete tokens, drop the
/// connection → `needs_auth`.
pub async fn oauth_disconnect_handler(State(ctx): State<Arc<ServerContext>>, Path(name): Path<String>) -> Response {
    match ctx.mcp_oauth.disconnect(&name).await {
        Ok(()) => info_or_404(&ctx, &name).await,
        Err(e) => flow_error(e),
    }
}

/// `POST /api/mcp-servers/{name}/restart`: restart a connected server, or
/// retry a failed one now. The result (connected / failed / auth_expired)
/// is in the returned entry.
pub async fn restart_handler(State(ctx): State<Arc<ServerContext>>, Path(name): Path<String>) -> Response {
    // An orphaned `authorizing` (no sign-in pending) is reset first: to
    // failed when tokens are stored (retried below), else needs_auth.
    ctx.mcp_oauth.reset_if_orphaned(&name).await;
    let (connected, failed_cfg, disabled, store) = {
        let reg = ctx.mcp_registry.read().await;
        let Some(cfg) = reg.server_config(&name).cloned() else {
            return api_error(StatusCode::NOT_FOUND, "unknown_server", format!("unknown MCP server '{name}'"));
        };
        (
            reg.servers.contains_key(&name),
            reg.failed_servers.contains_key(&name).then_some(cfg.clone()),
            cfg.disabled,
            reg.token_store(),
        )
    };
    if disabled {
        return api_error(StatusCode::CONFLICT, "disabled", format!("MCP server '{name}' is disabled"));
    }
    if connected {
        if let Err(e) = MCPServerRegistry::restart_shared(&ctx.mcp_registry, &name, None).await {
            tracing::info!(server = %name, error = %e, "MCP restart requested by API failed");
        }
    } else if let Some(cfg) = failed_cfg {
        let probes = MCPServerRegistry::probe_servers_with_store(vec![(name.clone(), cfg)], store).await;
        ctx.mcp_registry.write().await.commit_probe_results(probes);
    } else {
        // needs_auth / authorizing / auth_expired: a restart can't help.
        return api_error(
            StatusCode::CONFLICT,
            "needs_auth",
            format!("MCP server '{name}' needs an OAuth sign-in; use oauth/start"),
        );
    }
    info_or_404(&ctx, &name).await
}

// ---------------------------------------------------------------------------
// WebSocket push

/// Forward registry status changes to one WebSocket connection as
/// `McpServerUpdated` / `McpServerRemoved`. Bursts are coalesced per server;
/// if the subscriber lags, every server is resent. Abort the returned task
/// when the connection closes. Subscribes before returning, so no change
/// after this call is missed.
pub(super) async fn spawn_mcp_event_forwarder(
    ctx: Arc<ServerContext>,
    out: mpsc::Sender<ServerEvent>,
) -> tokio::task::JoinHandle<()> {
    let mut rx = ctx.mcp_registry.read().await.subscribe_changes();
    tokio::spawn(async move {
        loop {
            let mut names = BTreeSet::new();
            let mut resync = false;
            match rx.recv().await {
                Ok(name) => {
                    names.insert(name);
                }
                Err(broadcast::error::RecvError::Lagged(_)) => resync = true,
                Err(broadcast::error::RecvError::Closed) => return,
            }
            loop {
                match rx.try_recv() {
                    Ok(name) => {
                        names.insert(name);
                    }
                    Err(broadcast::error::TryRecvError::Lagged(_)) => resync = true,
                    Err(_) => break,
                }
            }
            let events: Vec<ServerEvent> = if resync {
                mcp_server_infos(&ctx)
                    .await
                    .into_iter()
                    .map(|server| ServerEvent::McpServerUpdated { server })
                    .collect()
            } else {
                let mut events = Vec::with_capacity(names.len());
                for name in names {
                    events.push(match mcp_server_info(&ctx, &name).await {
                        Some(server) => ServerEvent::McpServerUpdated { server },
                        None => ServerEvent::McpServerRemoved { name },
                    });
                }
                events
            };
            for event in events {
                if out.send(event).await.is_err() {
                    return; // connection closed
                }
            }
        }
    })
}

/// How often expired sign-ins are dropped (their servers go back to
/// `needs_auth` / `auth_expired`, which is pushed to clients).
pub(super) const OAUTH_PRUNE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

/// Periodically drop expired sign-in flows until `shutdown` is cancelled.
pub(super) fn spawn_oauth_prune_loop(
    ctx: Arc<ServerContext>,
    shutdown: tokio_util::sync::CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(OAUTH_PRUNE_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = tick.tick() => {
                    let n = ctx.mcp_oauth.prune_expired().await;
                    if n > 0 {
                        tracing::info!(count = n, "Expired MCP OAuth sign-ins dropped");
                    }
                }
            }
        }
    })
}

#[cfg(test)]
#[path = "mcp_api_tests.rs"]
mod tests;
