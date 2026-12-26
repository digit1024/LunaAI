//! "Add connector" (gallery + custom URL with probe) and card management
//! (remove, enable/disable, rename) for MCP servers.

use std::collections::BTreeSet;

use cosmic::app;

use crate::client::http_client::{
    headers_from_rows, AddAuthBody, AddServerBody, McpApiError, PatchServerBody,
};
use crate::server::dto::{
    AddServerResponse, GalleryEntry, MCPServerStatus, ProbeOutcome, ProbeResult,
};
use crate::ui::app::{LunaThinApp, Message};
use crate::ui::handlers::mcp::{card_error, ensure_file_client, friendly_error, remove_server, upsert_server};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddTab {
    Gallery,
    Custom,
}

#[derive(Debug, Clone)]
pub enum GalleryState {
    Loading,
    Loaded(Vec<GalleryEntry>),
    Failed(String),
}

#[derive(Debug, Clone)]
pub enum ProbeState {
    Idle,
    Running,
    Done(ProbeResult),
}

/// State of the "Add connector" view.
pub struct AddConnectorState {
    pub tab: AddTab,
    pub gallery: GalleryState,
    /// Gallery entry being added (its form, or the in-flight add).
    pub picked: Option<GalleryEntry>,
    pub url: String,
    pub probe: ProbeState,
    probe_seq: u64,
    /// Aborts the in-flight probe request when dropped.
    probe_handle: Option<cosmic::iced::task::Handle>,
    pub name: String,
    name_edited: bool,
    pub display_name: String,
    display_edited: bool,
    pub headers: Vec<(String, String)>,
    pub client_id: String,
    pub client_secret: String,
    pub scope: String,
    pub show_advanced: bool,
    pub profiles: BTreeSet<String>,
    pub submitting: bool,
    pub error: Option<String>,
}

impl AddConnectorState {
    fn new(current_profile: &str) -> Self {
        let mut profiles = BTreeSet::new();
        if !current_profile.is_empty() {
            profiles.insert(current_profile.to_string());
        }
        Self {
            tab: AddTab::Gallery,
            gallery: GalleryState::Loading,
            picked: None,
            url: String::new(),
            probe: ProbeState::Idle,
            probe_seq: 0,
            probe_handle: None,
            name: String::new(),
            name_edited: false,
            display_name: String::new(),
            display_edited: false,
            headers: Vec::new(),
            client_id: String::new(),
            client_secret: String::new(),
            scope: String::new(),
            show_advanced: false,
            profiles,
            submitting: false,
            error: None,
        }
    }

    /// Clear the per-server form (keeps tab, gallery and profiles).
    fn reset_form(&mut self) {
        self.picked = None;
        self.probe = ProbeState::Idle;
        self.probe_handle = None;
        self.probe_seq += 1;
        self.name.clear();
        self.name_edited = false;
        self.display_name.clear();
        self.display_edited = false;
        self.headers.clear();
        self.client_id.clear();
        self.client_secret.clear();
        self.scope.clear();
        self.show_advanced = false;
        self.submitting = false;
        self.error = None;
    }

    /// The server URL being added.
    pub fn target_url(&self) -> String {
        match (&self.tab, &self.picked) {
            (AddTab::Gallery, Some(e)) => e.url.clone(),
            _ => self.url.trim().to_string(),
        }
    }

    /// The request body for the current form.
    pub fn add_body(&self) -> AddServerBody {
        AddServerBody {
            name: self.name.trim().to_string(),
            url: self.target_url(),
            display_name: Some(self.display_name.trim().to_string()).filter(|s| !s.is_empty()),
            headers: headers_from_rows(&self.headers),
            auth: AddAuthBody::from_fields(&self.client_id, &self.client_secret, &self.scope),
            enable_for_profiles: self.profiles.iter().cloned().collect(),
        }
    }
}

/// `[a-z0-9_-]{1,48}` (the server's rule).
pub fn valid_server_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 48
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Turn a gallery id into a valid server name.
pub fn name_from_id(id: &str) -> String {
    let s: String = id
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '-' })
        .take(48)
        .collect();
    if s.is_empty() { "server".into() } else { s }
}

/// Default header row from a gallery `header_hint` (`"Name: value"`), else
/// `Authorization: Bearer `.
pub fn header_row_from_hint(hint: Option<&str>) -> (String, String) {
    if let Some((k, v)) = hint.and_then(|h| h.split_once(':')) {
        let k = k.trim();
        if !k.is_empty() && !k.contains(' ') {
            return (k.to_string(), v.trim().to_string());
        }
    }
    ("Authorization".into(), "Bearer ".into())
}

/// Notice after an add when some profiles can't use the server.
pub fn access_notice(label: &str, without: &[String]) -> Option<String> {
    (!without.is_empty()).then(|| {
        format!(
            "{label} added. Not enabled for: {} — their tools policy doesn't include it.",
            without.join(", ")
        )
    })
}

#[derive(Debug, Clone)]
pub enum McpManageMsg {
    OpenAdd,
    CloseAdd,
    SelectTab(AddTab),
    GalleryLoaded(Result<Vec<GalleryEntry>, McpApiError>),
    GalleryPick(String),
    GalleryBack,
    UrlChanged(String),
    Probe,
    ProbeCancel,
    ProbeDone { seq: u64, result: Result<ProbeResult, McpApiError> },
    NameChanged(String),
    DisplayNameChanged(String),
    HeaderNameChanged(usize, String),
    HeaderValueChanged(usize, String),
    AddHeaderRow,
    RemoveHeaderRow(usize),
    ClientIdChanged(String),
    ClientSecretChanged(String),
    ScopeChanged(String),
    ToggleAdvanced,
    ToggleProfile(String),
    Submit,
    AddDone(Result<AddServerResponse, McpApiError>),
    // Card actions
    Remove(String),
    RemoveConfirm,
    RemoveDismiss,
    RemoveDone { name: String, result: Result<(), McpApiError> },
    SetDisabled(String, bool),
    BeginRename(String),
    RenameChanged(String),
    RenameSave,
    RenameCancel,
}

fn wrap(m: McpManageMsg) -> Message {
    Message::McpManage(m)
}

fn not_connected() -> McpApiError {
    McpApiError::Transport("Not connected to server".into())
}

fn dialog_error(state: &AddConnectorState, e: &McpApiError) -> String {
    let label = if state.display_name.trim().is_empty() {
        state.name.trim().to_string()
    } else {
        state.display_name.trim().to_string()
    };
    let url = state.target_url();
    let host = url::Url::parse(&url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_else(|| url.clone());
    friendly_error(e.code(), &label, &host, &e.to_string())
}

/// Handle add-connector and card-management messages.
pub fn handle_mcp_manage_messages(app: &mut LunaThinApp, message: Message) -> Option<app::Task<Message>> {
    let Message::McpManage(msg) = message else {
        return None;
    };
    Some(handle(app, msg))
}

fn handle(app: &mut LunaThinApp, msg: McpManageMsg) -> app::Task<Message> {
    use McpManageMsg as M;
    // Form edits only apply while the dialog is open.
    macro_rules! form {
        ($f:expr) => {{
            if let Some(state) = app.mcp_add.as_mut() {
                #[allow(clippy::redundant_closure_call)]
                ($f)(state);
            }
            app::Task::none()
        }};
    }
    match msg {
        M::OpenAdd => {
            app.mcp_add = Some(AddConnectorState::new(&app.current_profile));
            let client = ensure_file_client(app);
            app::Task::perform(
                async move {
                    let result = match client {
                        Some(c) => c.mcp_gallery().await,
                        None => Err(not_connected()),
                    };
                    wrap(M::GalleryLoaded(result))
                },
                cosmic::Action::App,
            )
        }
        M::CloseAdd => {
            app.mcp_add = None; // drops (aborts) any running probe
            app::Task::none()
        }
        M::SelectTab(tab) => form!(|s: &mut AddConnectorState| {
            if s.tab != tab {
                s.tab = tab;
                s.reset_form();
            }
        }),
        M::GalleryLoaded(result) => form!(|s: &mut AddConnectorState| {
            s.gallery = match result {
                Ok(entries) => GalleryState::Loaded(entries),
                Err(e) => GalleryState::Failed(e.to_string()),
            };
        }),
        M::GalleryPick(id) => {
            let Some(state) = app.mcp_add.as_mut() else {
                return app::Task::none();
            };
            let GalleryState::Loaded(entries) = &state.gallery else {
                return app::Task::none();
            };
            let Some(entry) = entries.iter().find(|e| e.id == id && !e.installed).cloned() else {
                return app::Task::none();
            };
            state.reset_form();
            state.name = name_from_id(&entry.id);
            state.display_name = entry.display_name.clone();
            let needs_form = entry.needs_client_id() || entry.auth == "headers";
            if entry.auth == "headers" {
                state.headers.push(header_row_from_hint(entry.header_hint.as_deref()));
            }
            state.show_advanced = entry.needs_client_id();
            state.picked = Some(entry);
            if needs_form {
                app::Task::none()
            } else {
                handle(app, M::Submit)
            }
        }
        M::GalleryBack => form!(|s: &mut AddConnectorState| s.reset_form()),
        M::UrlChanged(url) => form!(|s: &mut AddConnectorState| {
            s.url = url;
            // A new URL invalidates the previous result.
            if !matches!(s.probe, ProbeState::Idle) {
                s.probe = ProbeState::Idle;
                s.probe_handle = None;
                s.probe_seq += 1;
            }
            s.error = None;
        }),
        M::Probe => {
            let Some(state) = app.mcp_add.as_mut() else {
                return app::Task::none();
            };
            let url = state.url.trim().to_string();
            if url.is_empty() {
                state.error = Some("Enter the server URL first.".into());
                return app::Task::none();
            }
            state.error = None;
            state.probe_seq += 1;
            state.probe = ProbeState::Running;
            let seq = state.probe_seq;
            let headers = headers_from_rows(&state.headers);
            let client = ensure_file_client(app);
            let (task, handle) = app::Task::perform(
                async move {
                    let result = match client {
                        Some(c) => c.probe_mcp(&url, &headers).await,
                        None => Err(not_connected()),
                    };
                    wrap(M::ProbeDone { seq, result })
                },
                cosmic::Action::App,
            )
            .abortable();
            if let Some(state) = app.mcp_add.as_mut() {
                state.probe_handle = Some(handle.abort_on_drop());
            }
            task
        }
        M::ProbeCancel => form!(|s: &mut AddConnectorState| {
            s.probe_handle = None; // aborts the request
            s.probe_seq += 1;
            s.probe = ProbeState::Idle;
        }),
        M::ProbeDone { seq, result } => form!(|s: &mut AddConnectorState| {
            if seq != s.probe_seq {
                return;
            }
            s.probe_handle = None;
            match result {
                Ok(r) => {
                    if !s.name_edited {
                        s.name = r.suggested_name.clone();
                    }
                    if !s.display_edited {
                        s.display_name = r.suggested_display_name.clone();
                    }
                    if r.result == ProbeOutcome::NeedsHeaders && s.headers.is_empty() {
                        s.headers.push(header_row_from_hint(None));
                    }
                    if r.result == ProbeOutcome::Oauth && r.needs_client_id == Some(true) {
                        s.show_advanced = true;
                    }
                    s.probe = ProbeState::Done(r);
                }
                Err(e) => {
                    s.probe = ProbeState::Idle;
                    s.error = Some(dialog_error(s, &e));
                }
            }
        }),
        M::NameChanged(v) => form!(|s: &mut AddConnectorState| {
            s.name = v;
            s.name_edited = true;
        }),
        M::DisplayNameChanged(v) => form!(|s: &mut AddConnectorState| {
            s.display_name = v;
            s.display_edited = true;
        }),
        M::HeaderNameChanged(i, v) => form!(|s: &mut AddConnectorState| {
            if let Some(row) = s.headers.get_mut(i) {
                row.0 = v;
            }
        }),
        M::HeaderValueChanged(i, v) => form!(|s: &mut AddConnectorState| {
            if let Some(row) = s.headers.get_mut(i) {
                row.1 = v;
            }
        }),
        M::AddHeaderRow => form!(|s: &mut AddConnectorState| s.headers.push((String::new(), String::new()))),
        M::RemoveHeaderRow(i) => form!(|s: &mut AddConnectorState| {
            if i < s.headers.len() {
                s.headers.remove(i);
            }
        }),
        M::ClientIdChanged(v) => form!(|s: &mut AddConnectorState| s.client_id = v),
        M::ClientSecretChanged(v) => form!(|s: &mut AddConnectorState| s.client_secret = v),
        M::ScopeChanged(v) => form!(|s: &mut AddConnectorState| s.scope = v),
        M::ToggleAdvanced => form!(|s: &mut AddConnectorState| s.show_advanced = !s.show_advanced),
        M::ToggleProfile(p) => form!(|s: &mut AddConnectorState| {
            if !s.profiles.remove(&p) {
                s.profiles.insert(p);
            }
        }),
        M::Submit => {
            let Some(state) = app.mcp_add.as_mut() else {
                return app::Task::none();
            };
            if state.submitting {
                return app::Task::none();
            }
            let body = state.add_body();
            if !valid_server_name(&body.name) {
                state.error = Some(friendly_error("invalid_name", "", "", ""));
                return app::Task::none();
            }
            if body.url.is_empty() {
                state.error = Some("Enter the server URL first.".into());
                return app::Task::none();
            }
            state.submitting = true;
            state.error = None;
            let client = ensure_file_client(app);
            app::Task::perform(
                async move {
                    let result = match client {
                        Some(c) => c.add_mcp(&body).await,
                        None => Err(not_connected()),
                    };
                    wrap(M::AddDone(result))
                },
                cosmic::Action::App,
            )
        }
        M::AddDone(result) => {
            let Some(state) = app.mcp_add.as_mut() else {
                // Dialog closed meanwhile: still show the new server.
                if let Ok(resp) = result {
                    upsert_server(app, resp.server, false);
                }
                return app::Task::none();
            };
            match result {
                Ok(resp) => {
                    app.mcp_add = None;
                    let name = resp.server.name.clone();
                    let needs_auth = matches!(
                        resp.server.status,
                        MCPServerStatus::NeedsAuth | MCPServerStatus::AuthExpired
                    );
                    if let Some(notice) = access_notice(resp.server.label(), &resp.profiles_without_access) {
                        app.inline_info = Some(notice);
                    }
                    upsert_server(app, resp.server, false);
                    if needs_auth {
                        return app::Task::done(cosmic::Action::App(Message::McpAuthorize(name)));
                    }
                    app::Task::none()
                }
                Err(e) => {
                    state.submitting = false;
                    state.error = Some(dialog_error(state, &e));
                    app::Task::none()
                }
            }
        }
        M::Remove(name) => {
            app.mcp.confirm_remove = Some(name);
            app::Task::none()
        }
        M::RemoveDismiss => {
            app.mcp.confirm_remove = None;
            app::Task::none()
        }
        M::RemoveConfirm => {
            let Some(name) = app.mcp.confirm_remove.take() else {
                return app::Task::none();
            };
            app.mcp.errors.remove(&name);
            let client = ensure_file_client(app);
            app::Task::perform(
                async move {
                    let result = match client {
                        Some(c) => c.delete_mcp(&name).await,
                        None => Err(not_connected()),
                    };
                    wrap(M::RemoveDone { name, result })
                },
                cosmic::Action::App,
            )
        }
        M::RemoveDone { name, result } => {
            match result {
                Ok(()) => remove_server(app, &name),
                Err(e) => {
                    let err = card_error(app, &name, &e);
                    app.mcp.errors.insert(name, err);
                }
            }
            app::Task::none()
        }
        M::SetDisabled(name, disabled) => {
            app.mcp.errors.remove(&name);
            patch_task(app, name, PatchServerBody::disabled(disabled))
        }
        M::BeginRename(name) => {
            let current = app
                .mcp_servers
                .iter()
                .find(|s| s.name == name)
                .map(|s| s.label().to_string())
                .unwrap_or_default();
            app.mcp.renaming = Some((name, current));
            app::Task::none()
        }
        M::RenameChanged(v) => {
            if let Some((_, draft)) = app.mcp.renaming.as_mut() {
                *draft = v;
            }
            app::Task::none()
        }
        M::RenameCancel => {
            app.mcp.renaming = None;
            app::Task::none()
        }
        M::RenameSave => {
            let Some((name, draft)) = app.mcp.renaming.take() else {
                return app::Task::none();
            };
            // "" clears the display name (falls back to the config key).
            patch_task(app, name, PatchServerBody::display_name(draft.trim()))
        }
    }
}

fn patch_task(app: &mut LunaThinApp, name: String, body: PatchServerBody) -> app::Task<Message> {
    let client = ensure_file_client(app);
    app::Task::perform(
        async move {
            let result = match client {
                Some(c) => c.update_mcp(&name, &body).await,
                None => Err(not_connected()),
            };
            Message::McpEntryResult { name, result }
        },
        cosmic::Action::App,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert!(valid_server_name("cloudflare_docs"));
        assert!(!valid_server_name("Bad Name"));
        assert!(!valid_server_name(""));
        assert!(!valid_server_name(&"a".repeat(49)));
        assert_eq!(name_from_id("Cloudflare Docs"), "cloudflare-docs");
        assert_eq!(name_from_id(""), "server");
        assert!(valid_server_name(&name_from_id(&"x".repeat(80))));
    }

    #[test]
    fn header_hint_rows() {
        assert_eq!(
            header_row_from_hint(Some("X-Api-Key: <your key>")),
            ("X-Api-Key".into(), "<your key>".into())
        );
        assert_eq!(header_row_from_hint(Some("Use your API key")), ("Authorization".into(), "Bearer ".into()));
        assert_eq!(header_row_from_hint(None), ("Authorization".into(), "Bearer ".into()));
    }

    #[test]
    fn notice_names_profiles() {
        assert_eq!(access_notice("Notion", &[]), None);
        let n = access_notice("Notion", &["kids".into(), "work".into()]).unwrap();
        assert!(n.contains("kids, work") && n.starts_with("Notion added"));
    }

    #[test]
    fn add_body_from_state() {
        let mut s = AddConnectorState::new("default");
        s.tab = AddTab::Custom;
        s.url = " https://mcp.example.com/mcp ".into();
        s.name = "example".into();
        s.display_name = "  ".into();
        s.headers = vec![("Authorization".into(), "Bearer k".into())];
        s.scope = "read".into();
        let v = serde_json::to_value(s.add_body()).unwrap();
        assert_eq!(
            v,
            serde_json::json!({
                "name": "example", "url": "https://mcp.example.com/mcp",
                "headers": {"Authorization": "Bearer k"},
                "auth": {"scope": "read"},
                "enable_for_profiles": ["default"]
            })
        );

        // A picked gallery entry supplies the URL on the gallery tab.
        let mut g = AddConnectorState::new("");
        g.picked = Some(serde_json::from_str(
            r#"{"id":"d","display_name":"D","url":"https://d/mcp","auth":"none"}"#,
        ).unwrap());
        g.name = "d".into();
        let v = serde_json::to_value(g.add_body()).unwrap();
        assert_eq!(v, serde_json::json!({"name": "d", "url": "https://d/mcp"}));
    }
}
