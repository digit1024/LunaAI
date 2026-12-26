//! Interactive OAuth sign-in (authorization code + PKCE) for remote MCP
//! servers, held by the host app (one [`McpOAuthService`] per process).
//!
//! The host surfaces [`StartedFlow::authorization_url`] to the user (the thin
//! UI opens it in a browser); the authorization server redirects to
//! [`McpOAuthService::redirect_uri`] (desktop loopback,
//! `http://127.0.0.1:{port}/callback`), and whoever receives that callback
//! hands it to [`McpOAuthService::complete_flow`] /
//! [`McpOAuthService::complete_from_callback_url`].
//!
//! Built on rmcp's `AuthorizationManager` (rmcp `transport/auth.rs`):
//! - discovery: `resolve_metadata_from_challenge` (RFC 9728 protected
//!   resource metadata from the 401 challenge, then RFC 8414 / OIDC);
//! - authorize URL + PKCE S256 + 16-byte `CsrfToken` as `state`:
//!   `get_authorization_url` (the PKCE verifier lives in the manager's
//!   in-memory `StateStore`, so the manager is kept with the pending flow);
//! - code exchange incl. RFC 9207 `iss` and RFC 8707 `resource`:
//!   `exchange_code_for_token_with_issuer`, which saves the tokens through
//!   our [`ServerCredentialStore`](super::store::ServerCredentialStore).
//!
//! Dynamic client registration (RFC 7591) is ours rather than rmcp's
//! `register_client`, which always registers a public client
//! (`token_endpoint_auth_method: "none"`): we pick the method the AS
//! supports, keep a returned secret, and cache the registration per
//! (server, issuer, redirect URI) so later sign-ins skip DCR.
//!
//! State handling: `state` is single use (removed on the first callback that
//! passes the issuer check) and expires after `flow_ttl`. A callback with a
//! wrong `iss` is rejected *without* consuming the flow (like rmcp), so a
//! forged callback can't cancel a genuine sign-in.
//!
//! Nothing here logs codes, tokens, secrets, `state` values or full URLs
//! with query strings.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rmcp::transport::auth::{AuthError, AuthorizationManager, AuthorizationMetadata, OAuthClientConfig};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, RwLock};
use tracing::{debug, info, warn};

use super::store::{ClientRegistration, FileTokenStore, now_secs};
use crate::error::AgenticLoopError;
use crate::mcp_config::model::{MCPServerConfig, McpTransport};
use crate::mcp_connection::{MCPConnection, mcp_http_client};
use crate::mcp_servers_registry::MCPServerRegistry;
use crate::mcp_servers_registry::model::AuthState;

/// Settings of the sign-in service (from the host's `[mcp_oauth]`).
#[derive(Debug, Clone)]
pub struct OAuthServiceConfig {
    /// Desktop loopback redirect port (`http://127.0.0.1:{port}/callback`).
    /// Fixed so the registered `redirect_uri` stays stable.
    pub loopback_port: u16,
    /// How long a started sign-in stays valid.
    pub flow_ttl: Duration,
    /// `client_name` sent with dynamic client registration.
    pub client_name: String,
    /// Mobile redirect (`redirect_kind: app`), a custom scheme caught by the
    /// app.
    pub app_redirect_uri: String,
    /// Public base URL of this server (headless setups): when set,
    /// `{public_base_url}/oauth/callback` is registered too (the callback
    /// route itself is not served yet).
    pub public_base_url: Option<String>,
}

/// Default mobile redirect URI.
pub const APP_REDIRECT_URI: &str = "luna://oauth/callback";

impl Default for OAuthServiceConfig {
    fn default() -> Self {
        Self {
            loopback_port: 33418,
            flow_ttl: Duration::from_secs(600),
            client_name: "Luna".into(),
            app_redirect_uri: APP_REDIRECT_URI.into(),
            public_base_url: None,
        }
    }
}

/// Where the authorization server sends the browser back to. The redirect
/// always lands on the *client* (which relays `code` + `state` to the server
/// over the authenticated API).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RedirectKind {
    /// Desktop: a one-shot listener on `http://127.0.0.1:{loopback_port}/callback`.
    #[default]
    Loopback,
    /// Mobile: the custom scheme `luna://oauth/callback`.
    App,
    /// Fallback: the loopback URI; nothing listens, the user pastes the URL
    /// from the browser's address bar.
    Paste,
}

/// Errors of the sign-in service. Messages never contain secrets.
#[derive(Debug, thiserror::Error)]
pub enum OAuthFlowError {
    #[error("unknown MCP server '{0}'")]
    UnknownServer(String),
    #[error("MCP server '{0}' is not a remote (Streamable HTTP) server")]
    NotRemote(String),
    #[error("MCP server '{0}' is disabled")]
    Disabled(String),
    /// The configured (pre-registered) client can't use this redirect.
    #[error("{0}")]
    RedirectNotRegistered(String),
    /// No pending sign-in for this `state` (never issued, already used, or
    /// cancelled).
    #[error("unknown or already used sign-in state")]
    UnknownState,
    #[error("the sign-in expired; start it again")]
    Expired,
    /// The callback's RFC 9207 `iss` is not the issuer the sign-in started
    /// with (the flow stays pending).
    #[error("the authorization response came from an unexpected authorization server")]
    IssuerMismatch,
    /// The AS redirected back with `error=...` (e.g. the user denied access).
    #[error("authorization was denied: {0}")]
    Denied(String),
    #[error("dynamic client registration failed: {0}")]
    Registration(String),
    #[error("OAuth error: {0}")]
    OAuth(String),
    #[error("token store error: {0}")]
    Store(String),
    /// Signed in, but connecting to the MCP server afterwards failed (tokens
    /// are stored; the server shows as failed / auth-expired).
    #[error("signed in, but connecting to the MCP server failed: {0}")]
    Connect(String),
    /// The sign-in task panicked (bug); the server's state was reset.
    #[error("internal error: {0}")]
    Internal(String),
}

/// Rejects URLs a browser shouldn't be sent to (anything but http/https).
fn ensure_http_url(url: &str, what: &str) -> Result<(), OAuthFlowError> {
    match url::Url::parse(url) {
        Ok(u) if matches!(u.scheme(), "http" | "https") => Ok(()),
        Ok(u) => Err(OAuthFlowError::OAuth(format!(
            "the authorization server's {what} uses the unsupported scheme '{}' (only http and https are allowed)",
            u.scheme()
        ))),
        Err(e) => Err(OAuthFlowError::OAuth(format!(
            "the authorization server's {what} is not a valid URL: {e}"
        ))),
    }
}

impl From<AuthError> for OAuthFlowError {
    fn from(e: AuthError) -> Self {
        match e {
            AuthError::AuthorizationServerMismatch { .. } | AuthError::AuthorizationServerMissingIssuer { .. } => {
                Self::IssuerMismatch
            }
            AuthError::CredentialStoreError(m) => Self::Store(m),
            AuthError::RegistrationFailed(m) => Self::Registration(m),
            other => Self::OAuth(other.to_string()),
        }
    }
}

/// A started sign-in: send the user to `authorization_url`.
#[derive(Clone, Serialize)]
pub struct StartedFlow {
    /// Opaque id of this sign-in (not the OAuth `state`).
    pub flow_id: String,
    pub server: String,
    /// Authorization server issuer the sign-in goes to.
    pub issuer: String,
    /// Where the user signs in (contains `state` and the PKCE challenge, not
    /// a secret, but don't log it).
    pub authorization_url: String,
    pub redirect_uri: String,
    /// Unix seconds after which the callback is rejected.
    pub expires_at: u64,
}

impl std::fmt::Debug for StartedFlow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StartedFlow")
            .field("flow_id", &self.flow_id)
            .field("server", &self.server)
            .field("issuer", &self.issuer)
            .field("redirect_uri", &self.redirect_uri)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// Result of a completed sign-in.
#[derive(Debug, Clone, Serialize)]
pub struct CompletedFlow {
    pub server: String,
    pub issuer: String,
    pub tool_count: usize,
}

/// Non-secret view of a pending sign-in (status views).
#[derive(Debug, Clone, Serialize)]
pub struct PendingFlowInfo {
    pub flow_id: String,
    pub server: String,
    pub issuer: String,
    pub expires_at: u64,
}

/// Query parameters of an authorization callback.
#[derive(Default, Clone, Deserialize)]
pub struct CallbackParams {
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub iss: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub error_description: Option<String>,
}

impl std::fmt::Debug for CallbackParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CallbackParams")
            .field("code", &self.code.as_ref().map(|_| "***"))
            .field("state", &self.state.as_ref().map(|_| "***"))
            .field("iss", &self.iss)
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl CallbackParams {
    /// Parse the query string of a callback URL (`?code=..&state=..`).
    pub fn from_url(callback_url: &str) -> Result<Self, OAuthFlowError> {
        let url = url::Url::parse(callback_url).map_err(|e| OAuthFlowError::OAuth(format!("invalid callback URL: {e}")))?;
        let mut p = Self::default();
        for (k, v) in url.query_pairs() {
            let v = Some(v.into_owned());
            match k.as_ref() {
                "code" => p.code = v,
                "state" => p.state = v,
                "iss" => p.iss = v,
                "error" => p.error = v,
                "error_description" => p.error_description = v,
                _ => {}
            }
        }
        Ok(p)
    }
}

struct PendingFlow {
    flow_id: String,
    server: String,
    issuer: String,
    /// Holds the PKCE verifier (in its state store) and the configured client.
    manager: AuthorizationManager,
    deadline: Instant,
    expires_at: u64,
    /// Registry auth state before the flow started (restored on cancel /
    /// failure).
    previous: Option<AuthState>,
}

/// The OAuth sign-in service. Cheap to share (`Arc`).
///
/// `start_flow` and the `complete_*` methods run on their own task (the
/// caller awaits it), so a dropped caller (client disconnect, HTTP timeout)
/// can't stop them half-way, between taking a flow out of the pending map
/// and settling the server's state. Clones share all state.
#[derive(Clone)]
pub struct McpOAuthService {
    registry: Arc<RwLock<MCPServerRegistry>>,
    store: FileTokenStore,
    config: OAuthServiceConfig,
    /// Pending flows by OAuth `state`.
    flows: Arc<Mutex<HashMap<String, PendingFlow>>>,
    /// Servers with a start / complete task running (count per server):
    /// their `Authorizing` state without a pending flow is not an orphan.
    busy: Arc<std::sync::Mutex<HashMap<String, usize>>>,
}

/// Marks a server busy for the lifetime of a start / complete task.
struct BusyGuard {
    busy: Arc<std::sync::Mutex<HashMap<String, usize>>>,
    server: String,
}

impl BusyGuard {
    fn new(busy: &Arc<std::sync::Mutex<HashMap<String, usize>>>, server: &str) -> Self {
        *lock_busy(busy).entry(server.to_string()).or_default() += 1;
        Self { busy: busy.clone(), server: server.to_string() }
    }
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        let mut busy = lock_busy(&self.busy);
        if let Some(n) = busy.get_mut(&self.server) {
            *n -= 1;
            if *n == 0 {
                busy.remove(&self.server);
            }
        }
    }
}

fn lock_busy(m: &std::sync::Mutex<HashMap<String, usize>>) -> std::sync::MutexGuard<'_, HashMap<String, usize>> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Map a failed sign-in task (panic) to an error.
fn join_error(e: tokio::task::JoinError) -> OAuthFlowError {
    warn!(error = %e, "MCP OAuth: sign-in task failed");
    OAuthFlowError::Internal("the sign-in task failed".into())
}

impl McpOAuthService {
    pub fn new(registry: Arc<RwLock<MCPServerRegistry>>, store: FileTokenStore, config: OAuthServiceConfig) -> Self {
        Self {
            registry,
            store,
            config,
            flows: Arc::new(Mutex::new(HashMap::new())),
            busy: Arc::new(std::sync::Mutex::new(HashMap::new())),
        }
    }

    pub fn store(&self) -> &FileTokenStore {
        &self.store
    }

    /// Desktop loopback redirect URI (also used by `paste`).
    pub fn redirect_uri(&self) -> String {
        format!("http://127.0.0.1:{}/callback", self.config.loopback_port)
    }

    /// Redirect URI for `kind`.
    pub fn redirect_uri_for(&self, kind: RedirectKind) -> String {
        match kind {
            RedirectKind::Loopback | RedirectKind::Paste => self.redirect_uri(),
            RedirectKind::App => self.config.app_redirect_uri.clone(),
        }
    }

    /// Every redirect URI a dynamic registration covers (one registration
    /// serves all redirect kinds): loopback, app, and the server-owned
    /// callback when `public_base_url` is set.
    pub fn all_redirect_uris(&self) -> Vec<String> {
        let mut uris = vec![self.redirect_uri(), self.config.app_redirect_uri.clone()];
        if let Some(base) = self.config.public_base_url.as_deref().map(str::trim).filter(|b| !b.is_empty()) {
            uris.push(format!("{}/oauth/callback", base.trim_end_matches('/')));
        }
        uris
    }

    /// Start a sign-in for `server` with the redirect for `kind`: discovery,
    /// client registration (cached or DCR), authorization URL. Replaces a
    /// pending sign-in of the same server. Marks the server `Authorizing`.
    pub async fn start_flow(&self, server: &str, kind: RedirectKind) -> Result<StartedFlow, OAuthFlowError> {
        let this = self.clone();
        let server = server.to_string();
        let guard = BusyGuard::new(&self.busy, &server);
        let task = tokio::spawn(async move {
            let _guard = guard;
            let result = this.start_flow_inner(&server, kind).await;
            if result.is_err() {
                // A failed start may have dropped the previous flow.
                this.reset_if_orphaned_except(&server, 1).await;
            }
            result
        });
        match task.await {
            Ok(result) => result,
            Err(e) => Err(join_error(e)),
        }
    }

    async fn start_flow_inner(&self, server: &str, kind: RedirectKind) -> Result<StartedFlow, OAuthFlowError> {
        let (cfg, challenge, previous) = {
            let reg = self.registry.read().await;
            let cfg = reg
                .server_config(server)
                .cloned()
                .ok_or_else(|| OAuthFlowError::UnknownServer(server.into()))?;
            let state = reg.auth_state(server);
            let challenge = state.as_ref().and_then(|s| s.challenge()).map(str::to_string);
            (cfg, challenge, state)
        };
        if cfg.disabled {
            return Err(OAuthFlowError::Disabled(server.into()));
        }
        let url = match (cfg.transport(), cfg.url.as_deref()) {
            (Ok(McpTransport::StreamableHttp), Some(url)) => url.to_string(),
            _ => return Err(OAuthFlowError::NotRemote(server.into())),
        };
        let redirect_uri = self.redirect_uri_for(kind);
        check_configured_redirect(server, &cfg, kind, &redirect_uri)?;
        let previous = self.drop_flows_of(server).await.or(previous);

        let mut manager = AuthorizationManager::new(url.as_str()).await?;
        let resolution = manager.resolve_metadata_from_challenge(challenge.as_deref()).await?;
        let mut metadata = resolution.metadata;
        let issuer = metadata.issuer.clone().unwrap_or_else(|| metadata.token_endpoint.clone());
        // Clients open this URL in a browser: never hand out javascript:,
        // file: or custom-scheme endpoints.
        ensure_http_url(&metadata.authorization_endpoint, "authorization endpoint")?;
        debug!(server, issuer = %issuer, source = ?resolution.source, "MCP OAuth: metadata resolved");

        let registration = self.client_registration(server, &issuer, &cfg, &metadata, &redirect_uri).await?;
        pin_token_endpoint_auth_method(&mut metadata, registration.token_endpoint_auth_method.as_deref());
        manager.set_metadata(metadata);
        manager.set_credential_store(self.store.credential_store(server, Some(issuer.clone())));

        let mut client_config = OAuthClientConfig::new(registration.client_id.clone(), redirect_uri.clone());
        if let Some(secret) = client_secret_for(&registration, &cfg) {
            client_config = client_config.with_client_secret(secret);
        }
        manager.configure_client(client_config)?;

        let configured_scopes: Vec<String> = cfg
            .auth
            .as_ref()
            .and_then(|a| a.scope.as_deref())
            .map(|s| s.split_whitespace().map(str::to_string).collect())
            .unwrap_or_default();
        let defaults: Vec<&str> = configured_scopes.iter().map(String::as_str).collect();
        let scopes = if configured_scopes.is_empty() {
            manager.select_initial_scopes(&[]).await
        } else {
            manager.select_scopes(None, &defaults)
        };
        let scope_refs: Vec<&str> = scopes.iter().map(String::as_str).collect();
        let authorization_url = manager.get_authorization_url(&scope_refs).await?;
        ensure_http_url(&authorization_url, "authorization URL")?;
        let state = url::Url::parse(&authorization_url)
            .ok()
            .and_then(|u| u.query_pairs().find(|(k, _)| k == "state").map(|(_, v)| v.into_owned()))
            .ok_or_else(|| OAuthFlowError::OAuth("authorization URL without state".into()))?;

        let flow_id = format!("{:032x}", rand::random::<u128>());
        let expires_at = now_secs() + self.config.flow_ttl.as_secs();
        self.flows.lock().await.insert(
            state,
            PendingFlow {
                flow_id: flow_id.clone(),
                server: server.to_string(),
                issuer: issuer.clone(),
                manager,
                deadline: Instant::now() + self.config.flow_ttl,
                expires_at,
                previous,
            },
        );
        self.registry.write().await.set_auth_state(server, AuthState::Authorizing);
        info!(server, issuer = %issuer, ?kind, scopes = ?scopes, "MCP OAuth: sign-in started");
        Ok(StartedFlow {
            flow_id,
            server: server.to_string(),
            issuer,
            authorization_url,
            redirect_uri,
            expires_at,
        })
    }

    /// Complete a sign-in from the callback's query parameters (on its own
    /// task, see the type docs).
    pub async fn complete_from_params(&self, params: CallbackParams) -> Result<CompletedFlow, OAuthFlowError> {
        let this = self.clone();
        let server = match &params.state {
            Some(state) => self.flows.lock().await.get(state).map(|f| f.server.clone()),
            None => None,
        };
        let guard = server.as_deref().map(|s| BusyGuard::new(&self.busy, s));
        let task = tokio::spawn(async move {
            let _guard = guard;
            this.complete_params_inner(params).await
        });
        match task.await {
            Ok(result) => result,
            Err(e) => {
                if let Some(server) = &server {
                    self.reset_if_orphaned(server).await;
                }
                Err(join_error(e))
            }
        }
    }

    async fn complete_params_inner(&self, params: CallbackParams) -> Result<CompletedFlow, OAuthFlowError> {
        let state = params.state.ok_or(OAuthFlowError::UnknownState)?;
        if let Some(error) = params.error {
            // Only a callback carrying a pending state may end that flow.
            let flow = self.flows.lock().await.remove(&state).ok_or(OAuthFlowError::UnknownState)?;
            // Untrusted (from the redirect): capped, and logged Debug-escaped.
            let detail: String = match params.error_description {
                Some(d) => format!("{error}: {d}"),
                None => error,
            }
            .chars()
            .take(300)
            .collect();
            info!(server = %flow.server, error = ?detail, "MCP OAuth: authorization server returned an error");
            self.restore_state(&flow.server, flow.previous).await;
            return Err(OAuthFlowError::Denied(detail));
        }
        let code = params
            .code
            .ok_or_else(|| OAuthFlowError::OAuth("callback without code".into()))?;
        self.complete_flow_inner(&state, &code, params.iss.as_deref()).await
    }

    /// Complete a sign-in from the full callback URL.
    pub async fn complete_from_callback_url(&self, callback_url: &str) -> Result<CompletedFlow, OAuthFlowError> {
        self.complete_from_params(CallbackParams::from_url(callback_url)?).await
    }

    /// Exchange `code` for tokens (checking `state`, its expiry and the RFC
    /// 9207 `iss`), store them, connect the server and publish its tools.
    pub async fn complete_flow(&self, state: &str, code: &str, iss: Option<&str>) -> Result<CompletedFlow, OAuthFlowError> {
        self.complete_from_params(CallbackParams {
            code: Some(code.to_string()),
            state: Some(state.to_string()),
            iss: iss.map(str::to_string),
            error: None,
            error_description: None,
        })
        .await
    }

    async fn complete_flow_inner(&self, state: &str, code: &str, iss: Option<&str>) -> Result<CompletedFlow, OAuthFlowError> {
        let flow = {
            let mut flows = self.flows.lock().await;
            let flow = flows.get(state).ok_or(OAuthFlowError::UnknownState)?;
            if Instant::now() >= flow.deadline {
                let flow = flows.remove(state).expect("present");
                drop(flows);
                info!(server = %flow.server, "MCP OAuth: callback for an expired sign-in rejected");
                self.restore_state(&flow.server, flow.previous).await;
                return Err(OAuthFlowError::Expired);
            }
            if iss.is_some_and(|i| i != flow.issuer) {
                warn!(server = %flow.server, expected = %flow.issuer, received = ?iss, "MCP OAuth: callback issuer mismatch; ignored");
                return Err(OAuthFlowError::IssuerMismatch);
            }
            flows.remove(state).expect("present")
        };
        let server = flow.server.clone();

        match flow.manager.exchange_code_for_token_with_issuer(code, state, iss).await {
            Ok(_) => {}
            Err(e @ (AuthError::AuthorizationServerMismatch { .. } | AuthError::AuthorizationServerMissingIssuer { .. })) => {
                // rmcp left its state in place: keep the flow pending.
                warn!(server = %server, error = %e, "MCP OAuth: callback issuer check failed; ignored");
                self.flows.lock().await.insert(state.to_string(), flow);
                return Err(OAuthFlowError::IssuerMismatch);
            }
            Err(e) => {
                warn!(server = %server, error = %e, "MCP OAuth: code exchange failed");
                self.restore_state(&server, flow.previous).await;
                return Err(e.into());
            }
        }
        info!(server = %server, issuer = %flow.issuer, "MCP OAuth: signed in; connecting");
        let tool_count = self.connect_authorized(&server).await?;
        Ok(CompletedFlow {
            server,
            issuer: flow.issuer,
            tool_count,
        })
    }

    /// Cancel the pending sign-in of `server` (restores its previous state).
    /// An `Authorizing` server with no pending sign-in (orphaned) is reset
    /// too. Returns whether anything was cancelled or reset.
    pub async fn cancel_flow(&self, server: &str) -> bool {
        match self.drop_flows_of(server).await {
            Some(previous) => {
                info!(server, "MCP OAuth: sign-in cancelled");
                self.restore_state(server, Some(previous)).await;
                true
            }
            None => self.reset_if_orphaned(server).await,
        }
    }

    /// Reset `server` if it is `Authorizing` with no pending sign-in and no
    /// sign-in task running (should not happen; a safety net). Returns
    /// whether it was reset. The new state:
    /// - connected: the connection's own state (connected, or auth_expired
    ///   if its session was rejected);
    /// - tokens stored: failed ("sign-in interrupted"), so the background
    ///   retry loop / the restart endpoint reconnect with those tokens (a
    ///   rejected token then turns into auth_expired);
    /// - otherwise: needs_auth.
    pub async fn reset_if_orphaned(&self, server: &str) -> bool {
        self.reset_if_orphaned_except(server, 0).await
    }

    /// [`reset_if_orphaned`](Self::reset_if_orphaned), tolerating
    /// `own_tasks` running tasks of the caller itself.
    async fn reset_if_orphaned_except(&self, server: &str, own_tasks: usize) -> bool {
        if lock_busy(&self.busy).get(server).copied().unwrap_or(0) > own_tasks {
            return false;
        }
        if self.flows.lock().await.values().any(|f| f.server == server) {
            return false;
        }
        let has_tokens = self.store.has_tokens(server).await;
        let mut reg = self.registry.write().await;
        if reg.auth_states.get(server) != Some(&AuthState::Authorizing) {
            return false;
        }
        // Re-check under the registry lock: a sign-in may have started (or
        // its flow been inserted) since the checks above. Lock order is
        // registry → flows; nothing holds `flows` while awaiting the registry.
        let busy = lock_busy(&self.busy).get(server).copied().unwrap_or(0) > own_tasks;
        if busy || self.flows.lock().await.values().any(|f| f.server == server) {
            return false;
        }
        if reg.servers.contains_key(server) {
            reg.clear_auth_state(server);
        } else if has_tokens {
            reg.set_failed(server, "sign-in was interrupted; reconnecting with the stored session".into());
        } else {
            reg.set_auth_state(server, AuthState::NeedsAuth { challenge: None });
        }
        warn!(server, "MCP OAuth: reset an orphaned sign-in state");
        true
    }

    /// Sign `server` out: cancel a pending sign-in, delete its tokens (client
    /// registrations are kept), drop its connection and mark it `NeedsAuth`.
    pub async fn disconnect(&self, server: &str) -> Result<(), OAuthFlowError> {
        if self.registry.read().await.server_config(server).is_none() {
            return Err(OAuthFlowError::UnknownServer(server.into()));
        }
        self.drop_flows_of(server).await;
        let removed = self
            .store
            .clear_tokens(server, None)
            .await
            .map_err(|e| OAuthFlowError::Store(e.to_string()))?;
        let old = self.registry.write().await.mark_needs_auth(server);
        if let Some(old) = old {
            MCPServerRegistry::shutdown_connections(vec![old], Duration::from_secs(2)).await;
        }
        info!(server, removed_accounts = removed.len(), "MCP OAuth: signed out");
        Ok(())
    }

    /// Pending sign-ins (expired ones are dropped first).
    pub async fn pending_flows(&self) -> Vec<PendingFlowInfo> {
        self.prune_expired().await;
        self.flows
            .lock()
            .await
            .values()
            .map(|f| PendingFlowInfo {
                flow_id: f.flow_id.clone(),
                server: f.server.clone(),
                issuer: f.issuer.clone(),
                expires_at: f.expires_at,
            })
            .collect()
    }

    /// Drop expired sign-ins and restore their servers' state. Returns how
    /// many were dropped.
    pub async fn prune_expired(&self) -> usize {
        let now = Instant::now();
        let expired: Vec<PendingFlow> = {
            let mut flows = self.flows.lock().await;
            let keys: Vec<String> = flows.iter().filter(|(_, f)| now >= f.deadline).map(|(k, _)| k.clone()).collect();
            keys.iter().filter_map(|k| flows.remove(k)).collect()
        };
        let n = expired.len();
        for f in expired {
            info!(server = %f.server, "MCP OAuth: sign-in expired");
            self.restore_state(&f.server, f.previous).await;
        }
        // Safety net: `Authorizing` servers without a pending sign-in.
        let authorizing: Vec<String> = {
            let reg = self.registry.read().await;
            reg.auth_states
                .iter()
                .filter(|(_, s)| **s == AuthState::Authorizing)
                .map(|(n, _)| n.clone())
                .collect()
        };
        for server in authorizing {
            self.reset_if_orphaned(&server).await;
        }
        n
    }

    /// Remove pending flows of `server`; returns the state to restore (the
    /// oldest flow's `previous`, or `NeedsAuth`) if any flow was pending.
    async fn drop_flows_of(&self, server: &str) -> Option<AuthState> {
        let mut flows = self.flows.lock().await;
        let keys: Vec<String> = flows.iter().filter(|(_, f)| f.server == server).map(|(k, _)| k.clone()).collect();
        let mut previous = None;
        let mut any = false;
        for k in keys {
            if let Some(f) = flows.remove(&k) {
                any = true;
                if previous.is_none() {
                    previous = f.previous;
                }
            }
        }
        any.then(|| previous.unwrap_or(AuthState::NeedsAuth { challenge: None }))
    }

    /// Put `server` back into its pre-sign-in state, unless something else
    /// changed it meanwhile (only an `Authorizing` state is replaced).
    async fn restore_state(&self, server: &str, previous: Option<AuthState>) {
        let mut reg = self.registry.write().await;
        if reg.auth_states.get(server) != Some(&AuthState::Authorizing) {
            return;
        }
        match previous.filter(|p| *p != AuthState::Authorizing) {
            Some(state) => reg.set_auth_state(server, state),
            None if reg.servers.contains_key(server) => reg.clear_auth_state(server),
            None => reg.set_auth_state(server, AuthState::NeedsAuth { challenge: None }),
        }
    }

    /// Connect `server` with its fresh tokens (outside the registry lock)
    /// and swap the connection in.
    async fn connect_authorized(&self, server: &str) -> Result<usize, OAuthFlowError> {
        let Some(cfg) = self.registry.read().await.server_config(server).cloned() else {
            return Err(OAuthFlowError::UnknownServer(server.into()));
        };
        let mut conn = MCPConnection::new(server.to_string(), cfg).with_token_store(Some(self.store.clone()));
        match conn.connect_and_list().await {
            Ok(()) => {
                let tool_count = conn.tools().len();
                let old = self.registry.write().await.commit_authorized(server, conn);
                if let Some(old) = old {
                    MCPServerRegistry::shutdown_connections(vec![old], Duration::from_secs(2)).await;
                }
                info!(server, tool_count, "MCP OAuth: server connected after sign-in");
                Ok(tool_count)
            }
            Err(e) => {
                let msg = conn.redact_message(&e.to_string());
                warn!(server, error = %msg, "MCP OAuth: connecting after sign-in failed");
                let mut reg = self.registry.write().await;
                match e {
                    AgenticLoopError::MCPAuthRequired(_) => reg.set_auth_state(
                        server,
                        AuthState::AuthExpired {
                            challenge: conn.auth_challenge().map(str::to_string),
                        },
                    ),
                    _ => reg.set_failed(server, msg.clone()),
                }
                Err(OAuthFlowError::Connect(msg))
            }
        }
    }

    /// The client to sign in with: pre-registered (config), cached DCR
    /// registration for this redirect URI, or a new DCR registration.
    async fn client_registration(
        &self,
        server: &str,
        issuer: &str,
        cfg: &MCPServerConfig,
        metadata: &AuthorizationMetadata,
        redirect_uri: &str,
    ) -> Result<ClientRegistration, OAuthFlowError> {
        if let Some(client_id) = cfg.auth.as_ref().and_then(|a| a.client_id.clone()) {
            // Pre-registered: the secret stays in the config (not stored).
            let has_secret = cfg.auth.as_ref().is_some_and(|a| a.client_secret.is_some());
            let method = choose_auth_method(metadata, has_secret);
            let reg = ClientRegistration {
                client_id,
                client_secret: None,
                redirect_uris: configured_redirects(cfg, &self.redirect_uri()),
                issuer: Some(issuer.to_string()),
                token_endpoint_auth_method: Some(method.to_string()),
                source: "config".into(),
                registered_at: now_secs(),
            };
            self.store
                .save_registration(server, issuer, reg.clone())
                .await
                .map_err(|e| OAuthFlowError::Store(e.to_string()))?;
            return Ok(reg);
        }
        let cached = self
            .store
            .account(server, Some(issuer))
            .await
            .map_err(|e| OAuthFlowError::Store(e.to_string()))?
            .and_then(|rec| {
                rec.registrations
                    .iter()
                    .rev() // newest first
                    .find(|r| r.source == "dcr" && r.redirect_uris.iter().any(|u| u == redirect_uri))
                    .cloned()
            });
        if let Some(reg) = cached {
            debug!(server, issuer, client_id = %reg.client_id, "MCP OAuth: reusing client registration");
            return Ok(reg);
        }
        // One registration for every redirect kind, so switching between
        // desktop / mobile / paste doesn't register again.
        let all = self.all_redirect_uris();
        let reg = match self.register_client(issuer, metadata, &all).await {
            Ok(reg) => reg,
            // Some authorization servers refuse custom-scheme redirect URIs:
            // retry with the http(s) ones when this flow doesn't need the app URI.
            Err(OAuthFlowError::Registration(first))
                if redirect_uri.starts_with("http") && all.iter().any(|u| !u.starts_with("http")) =>
            {
                info!(server, issuer, error = ?first, "MCP OAuth: registration with all redirect URIs refused; retrying without the app URI");
                let web: Vec<String> = all.into_iter().filter(|u| u.starts_with("http")).collect();
                self.register_client(issuer, metadata, &web).await?
            }
            Err(e) => return Err(e),
        };
        if !reg.redirect_uris.iter().any(|u| u == redirect_uri) {
            return Err(OAuthFlowError::Registration(
                "the authorization server did not accept the redirect URI for this sign-in".into(),
            ));
        }
        self.store
            .save_registration(server, issuer, reg.clone())
            .await
            .map_err(|e| OAuthFlowError::Store(e.to_string()))?;
        info!(server, issuer, client_id = %reg.client_id, method = ?reg.token_endpoint_auth_method, "MCP OAuth: client registered (DCR)");
        Ok(reg)
    }

    /// RFC 7591 dynamic client registration.
    async fn register_client(
        &self,
        issuer: &str,
        metadata: &AuthorizationMetadata,
        redirect_uris: &[String],
    ) -> Result<ClientRegistration, OAuthFlowError> {
        let Some(endpoint) = metadata.registration_endpoint.as_deref() else {
            return Err(OAuthFlowError::Registration(
                "the authorization server does not support dynamic client registration; \
                 configure auth.client_id for this server"
                    .into(),
            ));
        };
        let method = choose_auth_method(metadata, false);
        let body = serde_json::json!({
            "client_name": self.config.client_name,
            "redirect_uris": redirect_uris,
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": method,
            "application_type": "native",
        });
        let resp = mcp_http_client()
            .post(endpoint)
            .header(http::header::CONTENT_TYPE, "application/json")
            .header(http::header::ACCEPT, "application/json")
            .body(body.to_string())
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .map_err(|e| OAuthFlowError::Registration(format!("request failed: {}", without_url(&e))))?;
        let status = resp.status();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| OAuthFlowError::Registration(format!("reading response: {}", without_url(&e))))?;
        if !status.is_success() {
            // Error bodies are `{error, error_description}`; keep it short.
            // (untrusted: no control characters, capped).
            let text: String = String::from_utf8_lossy(&bytes)
                .chars()
                .filter(|c| !c.is_control())
                .take(300)
                .collect();
            return Err(OAuthFlowError::Registration(format!("HTTP {status}: {text}")));
        }
        #[derive(Deserialize)]
        struct DcrResponse {
            client_id: String,
            #[serde(default)]
            client_secret: Option<String>,
            #[serde(default)]
            redirect_uris: Option<Vec<String>>,
            #[serde(default)]
            token_endpoint_auth_method: Option<String>,
        }
        let parsed: DcrResponse = serde_json::from_slice(&bytes)
            .map_err(|e| OAuthFlowError::Registration(format!("invalid registration response: {e}")))?;
        let client_secret = parsed.client_secret.filter(|s| !s.is_empty());
        let agreed = parsed.token_endpoint_auth_method.unwrap_or_else(|| method.to_string());
        if agreed != "none" && client_secret.is_none() {
            return Err(OAuthFlowError::Registration(format!(
                "registered with '{agreed}' but no client_secret was issued"
            )));
        }
        Ok(ClientRegistration {
            client_id: parsed.client_id,
            client_secret,
            redirect_uris: parsed.redirect_uris.unwrap_or_else(|| redirect_uris.to_vec()),
            issuer: Some(issuer.to_string()),
            token_endpoint_auth_method: Some(agreed),
            source: "dcr".into(),
            registered_at: now_secs(),
        })
    }
}

/// Redirect URIs a configured (pre-registered) client may use: the loopback
/// URI plus any listed in `auth.redirect_uris`.
fn configured_redirects(cfg: &MCPServerConfig, loopback: &str) -> Vec<String> {
    let mut uris = vec![loopback.to_string()];
    if let Some(auth) = &cfg.auth {
        for u in &auth.redirect_uris {
            if !uris.contains(u) {
                uris.push(u.clone());
            }
        }
    }
    uris
}

/// A configured client_id is registered by the user with the provider, so
/// only redirects they declared can work: loopback (and paste) always, the
/// app redirect only when listed in `auth.redirect_uris`.
fn check_configured_redirect(
    server: &str,
    cfg: &MCPServerConfig,
    kind: RedirectKind,
    redirect_uri: &str,
) -> Result<(), OAuthFlowError> {
    let Some(auth) = cfg.auth.as_ref().filter(|a| a.client_id.is_some()) else {
        return Ok(());
    };
    if kind == RedirectKind::App && !auth.redirect_uris.iter().any(|u| u == redirect_uri) {
        return Err(OAuthFlowError::RedirectNotRegistered(format!(
            "MCP server '{server}' uses a pre-registered client_id, which can only sign in through the \
             desktop loopback or paste flow. To sign in from the mobile app, register {redirect_uri} \
             as a redirect URI with the provider and add it to \"auth\": {{\"redirect_uris\": [...]}} \
             for this server in mcp_config.json."
        )));
    }
    Ok(())
}

/// `token_endpoint_auth_method` to use with this AS: a public client
/// (`none`, PKCE) when allowed and we have no secret, else
/// `client_secret_basic`, else `client_secret_post`. RFC 8414: an absent
/// list means `client_secret_basic`, but MCP authorization servers are
/// expected to accept public clients, so an absent list registers `none`.
pub(crate) fn choose_auth_method(metadata: &AuthorizationMetadata, has_secret: bool) -> &'static str {
    let Some(supported) = metadata
        .additional_fields
        .get("token_endpoint_auth_methods_supported")
        .and_then(|v| v.as_array())
    else {
        return if has_secret { "client_secret_basic" } else { "none" };
    };
    let has = |m: &str| supported.iter().any(|v| v.as_str() == Some(m));
    if !has_secret && has("none") {
        "none"
    } else if has("client_secret_basic") {
        "client_secret_basic"
    } else if has("client_secret_post") {
        "client_secret_post"
    } else {
        "none"
    }
}

/// Make rmcp authenticate the token endpoint with the method agreed at
/// registration: rmcp `configure_client` uses HTTP Basic unless the
/// metadata lists `client_secret_post` without `client_secret_basic`, so
/// narrow the advertised list to the agreed method.
pub(crate) fn pin_token_endpoint_auth_method(metadata: &mut AuthorizationMetadata, method: Option<&str>) {
    if let Some(method) = method {
        metadata.additional_fields.insert(
            "token_endpoint_auth_methods_supported".into(),
            serde_json::json!([method]),
        );
    }
}

/// Secret for the token endpoint: from the registration (DCR) or the config
/// (pre-registered client with the same id).
pub(crate) fn client_secret_for(reg: &ClientRegistration, cfg: &MCPServerConfig) -> Option<String> {
    reg.client_secret.clone().or_else(|| {
        cfg.auth
            .as_ref()
            .filter(|a| a.client_id.as_deref() == Some(reg.client_id.as_str()))
            .and_then(|a| a.client_secret.clone())
    })
}

/// A reqwest error without its URL (may carry a query string).
fn without_url(e: &reqwest::Error) -> String {
    let mut s = e.to_string();
    if let Some(url) = e.url() {
        s = s.replace(url.as_str(), "<url>");
    }
    s
}
