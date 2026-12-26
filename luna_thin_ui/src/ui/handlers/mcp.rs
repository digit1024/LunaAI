//! MCP server management: OAuth sign-in (loopback + paste), cancel,
//! disconnect, restart and live card updates.
//!
//! Authorize sequence (one loopback flow at a time, the port is shared):
//! 1. `oauth_start(loopback)`: the server owns the loopback port, so the
//!    client learns it from the returned `redirect_uri`.
//! 2. Bind `127.0.0.1:{port}` synchronously. Nothing can hit the port before
//!    this, because the browser is only opened in step 3, so the late bind
//!    can't race the redirect.
//! 3. Open the authorization URL in the browser, then await the listener.
//! 4. Relay `{state, code, iss}` / `{state, error…}` via `oauth_complete`.
//!
//! If the bind fails, the same flow is reused for the paste fallback (the
//! server uses the identical redirect URI for `loopback` and `paste`), so no
//! second discovery/registration round trip is needed.

use std::collections::HashMap;

use cosmic::app;
use tokio::sync::oneshot;

use crate::client::FileClient;
use crate::client::http_client::{McpApiError, OAuthCompleteBody};
use crate::client::oauth_loopback::{self, CallbackParams, LoopbackError};
use crate::server::dto::{MCPServerInfo, MCPServerStatus, OAuthRedirectKind, OAuthStart};
use crate::ui::app::{ConnectionStatus, LunaThinApp, Message};

/// Where a local sign-in currently is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlowPhase {
    /// `oauth_start` in flight.
    Starting,
    /// Browser opened; waiting for the loopback hit or a pasted URL.
    WaitingBrowser,
    /// `oauth_complete` in flight.
    Completing,
}

/// Client-side state of one server's sign-in.
#[derive(Debug)]
pub struct McpFlow {
    pub id: u64,
    pub phase: FlowPhase,
    /// Dropping or firing this stops the loopback listener.
    pub loopback_cancel: Option<oneshot::Sender<()>>,
    pub authorization_url: Option<String>,
    pub notice: Option<String>,
    pub paste_open: bool,
    pub paste_text: String,
    pub paste_error: Option<String>,
}

impl McpFlow {
    fn new(id: u64, phase: FlowPhase) -> Self {
        Self {
            id,
            phase,
            loopback_cancel: None,
            authorization_url: None,
            notice: None,
            paste_open: false,
            paste_text: String::new(),
            paste_error: None,
        }
    }
}

/// An error shown on a server card.
#[derive(Debug, Clone)]
pub struct McpCardError {
    pub code: String,
    pub message: String,
}

/// Why the loopback listener stopped without a callback.
#[derive(Debug, Clone)]
pub enum LoopbackFailure {
    Timeout,
    Cancelled,
    Io(String),
}

impl From<LoopbackError> for LoopbackFailure {
    fn from(e: LoopbackError) -> Self {
        match e {
            LoopbackError::Timeout => LoopbackFailure::Timeout,
            LoopbackError::Cancelled => LoopbackFailure::Cancelled,
            other => LoopbackFailure::Io(other.to_string()),
        }
    }
}

/// Inline "needs your permission" card in a conversation (ephemeral).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthCard {
    pub conversation_id: String,
    pub server: String,
    pub display_name: String,
    pub tool: Option<String>,
    /// The session expired (Reconnect) rather than never signed in.
    pub expired: bool,
    /// The server became connected: offer [Continue].
    pub connected: bool,
}

/// What an [`AuthCard`] shows right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthCardPhase {
    /// [Authorize] / [Reconnect].
    NeedsAction,
    /// "Waiting for browser…" + [Cancel].
    Waiting,
    /// "<name> connected" + [Continue].
    Connected,
}

impl AuthCard {
    pub fn phase(&self, flow_active: bool, server_authorizing: bool) -> AuthCardPhase {
        if self.connected {
            AuthCardPhase::Connected
        } else if flow_active || server_authorizing {
            AuthCardPhase::Waiting
        } else {
            AuthCardPhase::NeedsAction
        }
    }
}

/// UI state for the MCP page beyond the server list itself.
#[derive(Debug, Default)]
pub struct McpUiState {
    pub flows: HashMap<String, McpFlow>,
    pub errors: HashMap<String, McpCardError>,
    pub confirm_disconnect: Option<String>,
    /// Server awaiting "Remove" confirmation.
    pub confirm_remove: Option<String>,
    /// Inline rename: (server name, draft display name).
    pub renaming: Option<(String, String)>,
    /// Inline sign-in cards in conversations, keyed by (conversation, server).
    pub auth_cards: Vec<AuthCard>,
    next_flow_id: u64,
}

impl McpUiState {
    fn next_id(&mut self) -> u64 {
        self.next_flow_id += 1;
        self.next_flow_id
    }

    fn flow_matches(&self, name: &str, id: u64) -> bool {
        self.flows.get(name).is_some_and(|f| f.id == id)
    }

    /// Add a card; one for the same (conversation, server) is replaced.
    pub fn add_auth_card(&mut self, card: AuthCard) {
        self.auth_cards
            .retain(|c| !(c.conversation_id == card.conversation_id && c.server == card.server));
        self.auth_cards.push(card);
    }

    pub fn dismiss_auth_card(&mut self, conversation_id: &str, server: &str) {
        self.auth_cards
            .retain(|c| !(c.conversation_id == conversation_id && c.server == server));
    }

    pub fn auth_cards_for<'a>(&'a self, conversation_id: &'a str) -> impl Iterator<Item = &'a AuthCard> {
        self.auth_cards.iter().filter(move |c| c.conversation_id == conversation_id)
    }

    /// Follow a server's status: connected → [Continue]; signed out again →
    /// back to [Authorize] / [Reconnect].
    pub fn on_server_status(&mut self, server: &str, status: &MCPServerStatus) {
        for card in self.auth_cards.iter_mut().filter(|c| c.server == server) {
            match status {
                MCPServerStatus::Connected => card.connected = true,
                MCPServerStatus::NeedsAuth => {
                    card.connected = false;
                    card.expired = false;
                }
                MCPServerStatus::AuthExpired => {
                    card.connected = false;
                    card.expired = true;
                }
                _ => {}
            }
        }
    }
}

pub(crate) fn ensure_file_client(app: &mut LunaThinApp) -> Option<FileClient> {
    if app.file_client.is_none() && app.connection_status == ConnectionStatus::Connected {
        let rest_base = app.rest_base.clone().unwrap_or_else(|| {
            app.server_config
                .http_rest_base_uris()
                .into_iter()
                .next()
                .unwrap_or_else(|| app.server_config.http_uri())
        });
        app.file_client = Some(FileClient::with_rest_base(app.server_config.clone(), rest_base));
    }
    app.file_client.clone()
}

fn not_connected() -> McpApiError {
    McpApiError::Transport("Not connected to server".into())
}

fn server_label(app: &LunaThinApp, name: &str) -> String {
    app.mcp_servers
        .iter()
        .find(|s| s.name == name)
        .map(|s| s.label().to_string())
        .unwrap_or_else(|| name.to_string())
}

fn server_host(app: &LunaThinApp, name: &str) -> String {
    app.mcp_servers
        .iter()
        .find(|s| s.name == name)
        .and_then(|s| s.url.as_deref())
        .and_then(|u| url::Url::parse(u).ok())
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| server_label(app, name))
}

/// Friendly copy for an API error code (plan §2 error table).
pub fn friendly_error(code: &str, label: &str, host: &str, message: &str) -> String {
    match code {
        "denied" => format!("Permission was declined. Luna can't use {label} tools."),
        "expired" | "unknown_state" => "Sign-in link expired. Start again.".to_string(),
        "registration_failed" => format!(
            "{label} doesn't allow automatic sign-up. Add a client_id to the server config."
        ),
        "connect_failed" => format!("Can't reach {host} — check the URL or your network."),
        "invalid_name" => {
            "Names can only use a–z, 0–9, '_' and '-' (up to 48 characters).".to_string()
        }
        "name_taken" => "A server with that name already exists".to_string(),
        "invalid_url" => "That doesn't look like a valid URL.".to_string(),
        "url_not_allowed" => {
            "Luna only connects to https URLs on the public internet (local http allowed)".to_string()
        }
        "not_found" => format!("{label} no longer exists on the server."),
        "not_editable" => format!(
            "{label} is defined in the server's main config and can't be changed from the app."
        ),
        "invalid_headers" => format!("Check the header names and values: {message}"),
        "unknown_profile" => "One of the selected profiles no longer exists.".to_string(),
        "config_write_failed" => "Luna couldn't save mcp_config.json on the server.".to_string(),
        _ if message.is_empty() => "Something went wrong.".to_string(),
        _ => message.to_string(),
    }
}

pub(crate) fn card_error(app: &LunaThinApp, name: &str, e: &McpApiError) -> McpCardError {
    let label = server_label(app, name);
    let host = server_host(app, name);
    McpCardError {
        code: e.code().to_string(),
        message: friendly_error(e.code(), &label, &host, &e.to_string()),
    }
}

/// Replace or insert a server entry. Fires the success toast on the
/// authorizing → connected transition (or when a local flow just finished).
pub fn upsert_server(app: &mut LunaThinApp, info: MCPServerInfo, had_local_flow: bool) {
    let prev_authorizing = app
        .mcp_servers
        .iter()
        .find(|s| s.name == info.name)
        .is_some_and(|s| matches!(s.status, MCPServerStatus::Authorizing));
    let was_connected = app
        .mcp_servers
        .iter()
        .find(|s| s.name == info.name)
        .is_some_and(|s| matches!(s.status, MCPServerStatus::Connected));
    let now_connected = matches!(info.status, MCPServerStatus::Connected);
    let had_local_flow = had_local_flow || app.mcp.flows.contains_key(&info.name);

    if now_connected && !was_connected && (prev_authorizing || had_local_flow) {
        app.inline_info = Some(format!(
            "{} connected · {} tools ready",
            info.label(),
            info.tool_count
        ));
    }
    if now_connected {
        // Finished elsewhere (another client, or the HTTP response raced
        // the WebSocket event): stop any local listener.
        app.mcp.flows.remove(&info.name);
        app.mcp.errors.remove(&info.name);
    } else if flow_is_dead(app.mcp.flows.get(&info.name), &info.status) {
        // The server no longer has a pending sign-in (cancelled or
        // replaced elsewhere, failed, disabled…): drop the local flow,
        // which stops the listener and frees the port. The server already
        // knows, so no cancel is sent.
        app.mcp.flows.remove(&info.name);
    }
    app.mcp.on_server_status(&info.name, &info.status);
    match app.mcp_servers.iter_mut().find(|s| s.name == info.name) {
        Some(slot) => *slot = info,
        None => app.mcp_servers.push(info),
    }
}

/// Whether a server update means the local flow can no longer complete.
///
/// Only flows waiting for the browser are dropped: while `Starting`, a
/// stale pre-start `needs_auth` event may still arrive, and while
/// `Completing`, the pending HTTP response carries the outcome (and the
/// error copy), so it resolves the flow itself.
fn flow_is_dead(flow: Option<&McpFlow>, status: &MCPServerStatus) -> bool {
    flow.is_some_and(|f| f.phase == FlowPhase::WaitingBrowser)
        && matches!(
            status,
            MCPServerStatus::NeedsAuth
                | MCPServerStatus::Failed { .. }
                | MCPServerStatus::Disabled
                | MCPServerStatus::AuthExpired
        )
}

pub fn remove_server(app: &mut LunaThinApp, name: &str) {
    app.mcp_servers.retain(|s| s.name != name);
    app.mcp.auth_cards.retain(|c| c.server != name);
    app.mcp.flows.remove(name);
    app.mcp.errors.remove(name);
    app.mcp_expanded_servers.remove(name);
    if app.mcp.confirm_disconnect.as_deref() == Some(name) {
        app.mcp.confirm_disconnect = None;
    }
    if app.mcp.confirm_remove.as_deref() == Some(name) {
        app.mcp.confirm_remove = None;
    }
    if app.mcp.renaming.as_ref().is_some_and(|(n, _)| n == name) {
        app.mcp.renaming = None;
    }
}

fn entry_task(
    client: Option<FileClient>,
    name: String,
    op: fn(FileClient, String) -> futures::future::BoxFuture<'static, Result<MCPServerInfo, McpApiError>>,
) -> app::Task<Message> {
    app::Task::perform(
        async move {
            let result = match client {
                Some(c) => op(c, name.clone()).await,
                None => Err(not_connected()),
            };
            Message::McpEntryResult { name, result }
        },
        cosmic::Action::App,
    )
}

fn cancel_op(c: FileClient, n: String) -> futures::future::BoxFuture<'static, Result<MCPServerInfo, McpApiError>> {
    Box::pin(async move { c.oauth_cancel(&n).await })
}
fn disconnect_op(c: FileClient, n: String) -> futures::future::BoxFuture<'static, Result<MCPServerInfo, McpApiError>> {
    Box::pin(async move { c.oauth_disconnect(&n).await })
}
fn restart_op(c: FileClient, n: String) -> futures::future::BoxFuture<'static, Result<MCPServerInfo, McpApiError>> {
    Box::pin(async move { c.restart_mcp(&n).await })
}

fn open_browser(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("https://") || lower.starts_with("http://")) {
        return false;
    }
    webbrowser::open(url).is_ok()
}

fn complete_task(
    client: Option<FileClient>,
    name: String,
    flow_id: u64,
    body: OAuthCompleteBody,
) -> app::Task<Message> {
    app::Task::perform(
        async move {
            let result = match client {
                Some(c) => c.oauth_complete(&body).await,
                None => Err(not_connected()),
            };
            Message::McpOAuthDone { name, flow_id, result }
        },
        cosmic::Action::App,
    )
}

/// Handle MCP management messages.
pub fn handle_mcp_messages(app: &mut LunaThinApp, message: Message) -> Option<app::Task<Message>> {
    let task = match message {
        Message::McpAuthorize(name) => authorize(app, name),
        Message::McpOAuthStarted { name, flow_id, result } => started(app, name, flow_id, result),
        Message::McpOAuthCallback { name, flow_id, result } => callback(app, name, flow_id, result),
        Message::McpOAuthDone { name, flow_id, result } => done(app, name, flow_id, result),
        Message::McpOAuthCancel(name) => {
            // Dropping the flow drops the cancel sender → listener stops.
            app.mcp.flows.remove(&name);
            let client = ensure_file_client(app);
            entry_task(client, name, cancel_op)
        }
        Message::McpOpenSignInPage(name) => {
            if let Some(url) = app.mcp.flows.get(&name).and_then(|f| f.authorization_url.clone())
                && !open_browser(&url)
                && let Some(flow) = app.mcp.flows.get_mut(&name)
            {
                flow.notice = Some(format!("Couldn't open a browser. Open this link manually: {url}"));
            }
            app::Task::none()
        }
        Message::McpPasteOpen(name) => {
            let id = app.mcp.next_id();
            // A server-side flow may exist without a local one (started from
            // another client or before a restart): paste still works.
            let flow = app
                .mcp
                .flows
                .entry(name)
                .or_insert_with(|| McpFlow::new(id, FlowPhase::WaitingBrowser));
            flow.paste_open = true;
            app::Task::none()
        }
        Message::McpPasteChanged(name, text) => {
            if let Some(flow) = app.mcp.flows.get_mut(&name) {
                flow.paste_text = text;
                flow.paste_error = None;
            }
            app::Task::none()
        }
        Message::McpPasteSubmit(name) => {
            let Some(flow) = app.mcp.flows.get_mut(&name) else {
                return Some(app::Task::none());
            };
            let url = flow.paste_text.trim().to_string();
            if url.is_empty() {
                flow.paste_error = Some("Paste the full URL from your browser's address bar.".into());
                return Some(app::Task::none());
            }
            flow.phase = FlowPhase::Completing;
            flow.paste_error = None;
            let flow_id = flow.id;
            let client = ensure_file_client(app);
            complete_task(client, name, flow_id, OAuthCompleteBody::from_callback_url(url))
        }
        Message::McpRestart(name) => {
            app.mcp.errors.remove(&name);
            let client = ensure_file_client(app);
            entry_task(client, name, restart_op)
        }
        Message::McpDisconnect(name) => {
            app.mcp.confirm_disconnect = Some(name);
            app::Task::none()
        }
        Message::McpDisconnectConfirm => {
            let Some(name) = app.mcp.confirm_disconnect.take() else {
                return Some(app::Task::none());
            };
            app.mcp.errors.remove(&name);
            let client = ensure_file_client(app);
            entry_task(client, name, disconnect_op)
        }
        Message::McpDisconnectDismiss => {
            app.mcp.confirm_disconnect = None;
            app::Task::none()
        }
        Message::McpEntryResult { name, result } => {
            match result {
                Ok(info) => upsert_server(app, info, false),
                Err(e) => {
                    let err = card_error(app, &name, &e);
                    app.mcp.errors.insert(name, err);
                }
            }
            app::Task::none()
        }
        Message::McpAuthCardDismiss { conversation_id, server } => {
            app.mcp.dismiss_auth_card(&conversation_id, &server);
            app::Task::none()
        }
        Message::McpAuthCardContinue { conversation_id, server } => {
            app.mcp.dismiss_auth_card(&conversation_id, &server);
            crate::ui::handlers::chat::send_text_message(app, Some(conversation_id), "Continue".into());
            app::Task::none()
        }
        Message::McpDismissError(name) => {
            app.mcp.errors.remove(&name);
            app::Task::none()
        }
        _ => return None,
    };
    Some(task)
}

fn authorize(app: &mut LunaThinApp, name: String) -> app::Task<Message> {
    app.mcp.errors.remove(&name);
    let mut tasks = Vec::new();

    // Only one loopback flow at a time (shared port): the newest click wins,
    // the older sign-in is cancelled locally and on the server.
    let others: Vec<String> = app
        .mcp
        .flows
        .iter()
        .filter(|(n, f)| **n != name && (f.loopback_cancel.is_some() || f.phase == FlowPhase::Starting))
        .map(|(n, _)| n.clone())
        .collect();
    let client = ensure_file_client(app);
    for other in others {
        app.mcp.flows.remove(&other);
        app.inline_info = Some(format!(
            "Cancelled the sign-in for {} to start {}.",
            server_label(app, &other),
            server_label(app, &name)
        ));
        tasks.push(entry_task(client.clone(), other, cancel_op));
    }

    let id = app.mcp.next_id();
    // Replacing an existing flow of this server drops its listener.
    app.mcp.flows.insert(name.clone(), McpFlow::new(id, FlowPhase::Starting));
    tasks.push(app::Task::perform(
        async move {
            let result = match client {
                Some(c) => c.oauth_start(&name, OAuthRedirectKind::Loopback).await,
                None => Err(not_connected()),
            };
            Message::McpOAuthStarted { name, flow_id: id, result }
        },
        cosmic::Action::App,
    ));
    app::Task::batch(tasks)
}

fn started(
    app: &mut LunaThinApp,
    name: String,
    flow_id: u64,
    result: Result<OAuthStart, McpApiError>,
) -> app::Task<Message> {
    if !app.mcp.flow_matches(&name, flow_id) {
        // Cancelled while starting: the cancel may have reached the server
        // before this flow existed, so cancel again. A newer flow for the
        // same server already replaced this one server-side.
        if result.is_ok() && !app.mcp.flows.contains_key(&name) {
            let client = ensure_file_client(app);
            return entry_task(client, name, cancel_op);
        }
        return app::Task::none();
    }
    let start = match result {
        Ok(s) => s,
        Err(e) => {
            app.mcp.flows.remove(&name);
            let err = card_error(app, &name, &e);
            app.mcp.errors.insert(name, err);
            return app::Task::none();
        }
    };

    let listener = match start.loopback_port() {
        Some(port) => oauth_loopback::bind(port).map_err(|e| e.to_string()),
        None => Err("the server returned a non-loopback redirect URI".to_string()),
    };
    let opened = open_browser(&start.authorization_url);
    let Some(flow) = app.mcp.flows.get_mut(&name) else {
        return app::Task::none();
    };
    flow.phase = FlowPhase::WaitingBrowser;
    if !opened {
        flow.notice = Some(format!(
            "Couldn't open a browser. Open this link manually: {}",
            start.authorization_url
        ));
    }
    flow.authorization_url = Some(start.authorization_url);
    match listener {
        Ok(listener) => {
            let (tx, rx) = oneshot::channel();
            flow.loopback_cancel = Some(tx);
            let expected_state = flow
                .authorization_url
                .as_deref()
                .and_then(oauth_loopback::state_from_authorization_url);
            app::Task::perform(
                async move {
                    let result = listener
                        .wait(expected_state, rx, oauth_loopback::DEFAULT_TIMEOUT)
                        .await
                        .map_err(LoopbackFailure::from);
                    Message::McpOAuthCallback { name, flow_id, result }
                },
                cosmic::Action::App,
            )
        }
        Err(e) => {
            tracing::info!(server = %name, error = %e, "OAuth loopback unavailable, using paste fallback");
            flow.paste_open = true;
            flow.notice = Some(format!(
                "Luna couldn't listen for the browser ({e}). After signing in, paste the URL your browser ends up on."
            ));
            app::Task::none()
        }
    }
}

fn callback(
    app: &mut LunaThinApp,
    name: String,
    flow_id: u64,
    result: Result<CallbackParams, LoopbackFailure>,
) -> app::Task<Message> {
    if !app.mcp.flow_matches(&name, flow_id) {
        return app::Task::none();
    }
    match result {
        Ok(params) => {
            if let Some(flow) = app.mcp.flows.get_mut(&name) {
                flow.loopback_cancel = None;
                flow.phase = FlowPhase::Completing;
            }
            let client = ensure_file_client(app);
            complete_task(client, name, flow_id, OAuthCompleteBody::from_params(&params))
        }
        Err(LoopbackFailure::Cancelled) => app::Task::none(),
        Err(LoopbackFailure::Timeout) => {
            app.mcp.flows.remove(&name);
            app.mcp.errors.insert(
                name.clone(),
                McpCardError {
                    code: "expired".into(),
                    message: "Sign-in timed out. Start again.".into(),
                },
            );
            let client = ensure_file_client(app);
            entry_task(client, name, cancel_op)
        }
        Err(LoopbackFailure::Io(e)) => {
            if let Some(flow) = app.mcp.flows.get_mut(&name) {
                flow.loopback_cancel = None;
                flow.paste_open = true;
                flow.notice = Some(format!(
                    "Luna stopped listening for the browser ({e}). Paste the URL your browser ends up on."
                ));
            }
            app::Task::none()
        }
    }
}

fn done(
    app: &mut LunaThinApp,
    name: String,
    flow_id: u64,
    result: Result<MCPServerInfo, McpApiError>,
) -> app::Task<Message> {
    let is_current = app.mcp.flow_matches(&name, flow_id);
    match result {
        Ok(info) => {
            if is_current {
                app.mcp.flows.remove(&name);
            }
            upsert_server(app, info, is_current);
        }
        Err(e) if is_current => {
            let pasted = app
                .mcp
                .flows
                .get(&name)
                .is_some_and(|f| f.paste_open);
            // A malformed paste can simply be corrected and resubmitted.
            if pasted && matches!(e.code(), "invalid_callback" | "missing_state" | "missing_code") {
                if let Some(flow) = app.mcp.flows.get_mut(&name) {
                    flow.phase = FlowPhase::WaitingBrowser;
                    flow.paste_error = Some(
                        "That doesn't look like the sign-in URL. Copy the whole address after signing in."
                            .into(),
                    );
                }
            } else {
                app.mcp.flows.remove(&name);
                let err = card_error(app, &name, &e);
                app.mcp.errors.insert(name, err);
            }
        }
        Err(_) => {}
    }
    app::Task::none()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(conv: &str, server: &str) -> AuthCard {
        AuthCard {
            conversation_id: conv.into(),
            server: server.into(),
            display_name: server.to_uppercase(),
            tool: None,
            expired: false,
            connected: false,
        }
    }

    #[test]
    fn auth_cards_add_replace_filter_dismiss() {
        let mut st = McpUiState::default();
        st.add_auth_card(card("c1", "notion"));
        st.add_auth_card(card("c2", "notion"));
        st.add_auth_card(card("c1", "github"));
        // Duplicate (c1, notion) replaces the first one.
        let mut dup = card("c1", "notion");
        dup.expired = true;
        st.add_auth_card(dup);
        assert_eq!(st.auth_cards.len(), 3);
        let c1: Vec<_> = st.auth_cards_for("c1").collect();
        assert_eq!(c1.len(), 2);
        assert!(c1.iter().any(|c| c.server == "notion" && c.expired));
        assert_eq!(st.auth_cards_for("c2").count(), 1);
        assert_eq!(st.auth_cards_for("other").count(), 0);

        st.dismiss_auth_card("c1", "notion");
        assert_eq!(st.auth_cards_for("c1").count(), 1);
        assert_eq!(st.auth_cards_for("c2").count(), 1, "other conversation untouched");
    }

    #[test]
    fn auth_card_follows_server_status() {
        let mut st = McpUiState::default();
        st.add_auth_card(card("c1", "notion"));
        st.add_auth_card(card("c1", "github"));
        let phase = |st: &McpUiState, s: &str, flow: bool, authz: bool| {
            st.auth_cards.iter().find(|c| c.server == s).unwrap().phase(flow, authz)
        };
        assert_eq!(phase(&st, "notion", false, false), AuthCardPhase::NeedsAction);
        assert_eq!(phase(&st, "notion", true, false), AuthCardPhase::Waiting);
        assert_eq!(phase(&st, "notion", false, true), AuthCardPhase::Waiting);

        st.on_server_status("notion", &MCPServerStatus::Connected);
        assert_eq!(phase(&st, "notion", false, false), AuthCardPhase::Connected);
        assert_eq!(phase(&st, "github", false, false), AuthCardPhase::NeedsAction);

        st.on_server_status("notion", &MCPServerStatus::AuthExpired);
        let n = st.auth_cards.iter().find(|c| c.server == "notion").unwrap();
        assert!(!n.connected && n.expired);
    }

    #[test]
    fn dead_flow_detection() {
        let waiting = McpFlow::new(1, FlowPhase::WaitingBrowser);
        let starting = McpFlow::new(2, FlowPhase::Starting);
        let completing = McpFlow::new(3, FlowPhase::Completing);
        for status in [
            MCPServerStatus::NeedsAuth,
            MCPServerStatus::Disabled,
            MCPServerStatus::AuthExpired,
            MCPServerStatus::Failed { error: "x".into() },
        ] {
            assert!(flow_is_dead(Some(&waiting), &status), "{status:?}");
            assert!(!flow_is_dead(Some(&starting), &status), "{status:?}");
            assert!(!flow_is_dead(Some(&completing), &status), "{status:?}");
        }
        assert!(!flow_is_dead(Some(&waiting), &MCPServerStatus::Authorizing));
        assert!(!flow_is_dead(Some(&waiting), &MCPServerStatus::Unknown));
        assert!(!flow_is_dead(None, &MCPServerStatus::NeedsAuth));
    }

    #[test]
    fn friendly_copy() {
        assert_eq!(
            friendly_error("denied", "Notion", "mcp.notion.com", "x"),
            "Permission was declined. Luna can't use Notion tools."
        );
        assert_eq!(friendly_error("expired", "N", "h", "x"), "Sign-in link expired. Start again.");
        assert_eq!(friendly_error("unknown_state", "N", "h", "x"), "Sign-in link expired. Start again.");
        assert!(friendly_error("registration_failed", "Notion", "h", "x").starts_with("Notion doesn't allow"));
        assert_eq!(
            friendly_error("connect_failed", "N", "mcp.x.com", "x"),
            "Can't reach mcp.x.com — check the URL or your network."
        );
        assert_eq!(friendly_error("oauth_error", "N", "h", "raw"), "raw");
        assert_eq!(friendly_error("name_taken", "N", "h", "x"), "A server with that name already exists");
        assert_eq!(
            friendly_error("url_not_allowed", "N", "h", "x"),
            "Luna only connects to https URLs on the public internet (local http allowed)"
        );
        assert!(friendly_error("invalid_headers", "N", "h", "bad X").ends_with("bad X"));
        assert!(friendly_error("not_editable", "Notion", "h", "x").starts_with("Notion is defined"));
        for code in ["invalid_name", "invalid_url", "not_found", "unknown_profile", "config_write_failed"] {
            assert_ne!(friendly_error(code, "N", "h", "raw"), "raw", "{code}");
        }
    }
}
