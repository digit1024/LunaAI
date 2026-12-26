//! Server DTOs for client-server communication
//!
//! These are the data transfer objects used between the thin client and server.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Commands sent from client to server
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientCommand {
    HealthCheck,
    StartConversation {
        title: Option<String>,
        #[serde(default)]
        internal: Option<bool>,
    },
    LoadConversation {
        conversation_id: String,
    },
    ListConversations {
        query: Option<String>,
        limit: Option<u32>,
        offset: Option<u32>,
        #[serde(default)]
        include_internal: Option<bool>,
    },
    DeleteConversation {
        conversation_id: String,
    },
    TruncateConversation {
        conversation_id: String,
        message_id: String, // Delete all messages up to and including this message
    },
    StopStreaming {
        conversation_id: Option<String>,
    },
    /// Manually summarize (compact) a conversation's history.
    SummarizeConversation {
        conversation_id: String,
    },
    /// Resume the agentic loop from persisted history (no new user message).
    ResumeAgent {
        conversation_id: String,
    },
    ChangeProfile {
        profile: String,
    },
    ListProfiles,
    SendMessage {
        conversation_id: Option<String>,
        content: String,
        #[serde(default)]
        attachment_ids: Option<Vec<String>>,
        #[serde(default)]
        internal: Option<bool>,
    },
    RenameConversation {
        conversation_id: String,
        title: String,
    },
    SetConversationInternal {
        conversation_id: String,
        internal: bool,
    },
    ListMemories {
        query: Option<String>,
        limit: Option<u32>,
        offset: Option<u32>,
    },
    UpdateMemory {
        id: i64,
        content: Option<String>,
        category: Option<String>,
        importance: Option<i32>,
    },
    DeleteMemory {
        id: i64,
    },
}

/// Events sent from server to client
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerEvent {
    HealthOk {
        timestamp: i64,
        profile: String,
        /// Ephemeral token for `/api/static/` URLs; absent on older servers.
        #[serde(default)]
        static_token: String,
    },
    Error {
        message: String,
    },
    /// Informational message (e.g. summarization started/finished) – show as info banner or toast.
    Info {
        message: String,
    },
    ConversationCreated {
        conversation_id: String,
    },
    ConversationLoaded {
        conversation: ConversationView,
    },
    ConversationsList {
        conversations: Vec<ConversationSummary>,
    },
    SearchResults {
        results: Vec<SearchResult>,
    },
    ProfileChanged {
        profile: String,
    },
    ProfilesList {
        profiles: Vec<String>,
        default_profile: String,
    },
    MessageAccepted {
        conversation_id: String,
        message_id: String,
    },
    StreamingStarted {
        conversation_id: String,
    },
    AssistantDelta {
        conversation_id: String,
        chunk: String,
        seq: u64,
    },
    ReasoningContentDelta {
        conversation_id: String,
        chunk: String,
    },
    AssistantComplete {
        conversation_id: String,
        content: String,
        reasoning_content: Option<String>,
    },
    ToolPlanned {
        conversation_id: String,
        tools: Vec<PlannedToolView>,
    },
    ToolStarted {
        conversation_id: String,
        tool_call_id: String,
        name: String,
        params_json: Value,
    },
    ToolResult {
        conversation_id: String,
        tool_call_id: String,
        name: String,
        result_json: Value,
    },
    ToolError {
        conversation_id: String,
        tool_call_id: String,
        name: String,
        error: String,
    },
    ConversationComplete {
        conversation_id: String,
    },
    ConversationDeleted {
        conversation_id: String,
    },
    ConversationRenamed {
        conversation_id: String,
        title: String,
    },
    ConversationInternalChanged {
        conversation_id: String,
        internal: bool,
    },
    MemoriesList {
        memories: Vec<MemoryView>,
    },
    MemoryUpdated {
        memory: MemoryView,
    },
    MemoryDeleted {
        id: i64,
    },
    StreamingStopped {
        conversation_id: String,
    },
    /// Memory RAG injected a fresh memory block for this turn.
    MemoriesRecalled {
        conversation_id: String,
        message_id: String,
        memories: Vec<MemoryView>,
        #[serde(default)]
        memory_ids: Vec<i64>,
    },
    /// An MCP server's status, tools or sign-in state changed (global).
    McpServerUpdated {
        server: MCPServerInfo,
    },
    /// An MCP server was removed from the server config (global).
    McpServerRemoved {
        name: String,
    },
    /// A tool call in this conversation needs an MCP sign-in first.
    McpAuthRequired {
        conversation_id: String,
        server: String,
        #[serde(default)]
        display_name: Option<String>,
        #[serde(default)]
        tool: Option<String>,
        /// `"needs_auth"` | `"auth_expired"`
        #[serde(default)]
        status: String,
    },
}

/// Summary of a conversation for listing
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ConversationSummary {
    pub id: String,
    pub title: String,
    pub last_message_preview: Option<String>,
    pub updated_at: i64,
    #[serde(default)]
    pub internal: bool,
}

/// Search result
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SearchResult {
    pub conversation_id: String,
    #[serde(default)]
    pub conversation_title: String,
    pub snippet: String,
    pub timestamp: i64,
    pub rank: f64,
}

/// Long-term memory entry for UI display
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct MemoryView {
    pub id: i64,
    pub content: String,
    pub category: Option<String>,
    pub importance: i32,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Full conversation view with messages
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ConversationView {
    pub id: String,
    pub title: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub messages: Vec<MessageView>,
    pub profile_name: Option<String>,
    #[serde(default)]
    pub internal: bool,
}

/// Message within a conversation
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct MessageView {
    pub id: String,
    pub role: String,
    pub content: String,
    pub timestamp: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCallView>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_params_json: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_result_json: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Vec<AttachmentView>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
    #[serde(default)]
    pub is_summary: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summarized_count: Option<usize>,
    #[serde(default)]
    pub recalled_memories: Vec<MemoryView>,
}

/// Tool call information
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ToolCallView {
    pub id: String,
    pub name: String,
    /// Parameters can be sent as either "parameters" or "arguments" from server
    #[serde(alias = "arguments")]
    pub parameters: Value,
}

/// Planned tool for execution
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PlannedToolView {
    pub id: String,
    pub name: String,
    pub params_json: Value,
}

/// File attachment descriptor from the server (no server paths / content).
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AttachmentView {
    pub uid: String,
    pub file_name: String,
    pub mime_type: String,
    pub file_size: u64,
}

/// MCP Server status
///
/// `Unknown` absorbs statuses added by newer servers so a single
/// unrecognised entry doesn't fail the whole list.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum MCPServerStatus {
    Connected,
    Failed { error: String },
    Disabled,
    /// OAuth sign-in required (no usable token).
    NeedsAuth,
    /// An OAuth sign-in is in progress.
    Authorizing,
    /// The OAuth session was rejected; cached tools are still listed.
    AuthExpired,
    #[serde(other)]
    Unknown,
}

/// MCP Server information
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct MCPServerInfo {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// `"stdio"` | `"http"` (absent on older servers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    /// `"none"` | `"headers"` | `"oauth"` (absent on older servers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<String>,
    /// Remote endpoint (http transport only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default)]
    pub tool_count: u32,
    #[serde(default)]
    pub tools: Vec<String>,
    /// OAuth only: account label, when the provider reported one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_label: Option<String>,
    /// OAuth only: granted scopes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
    /// OAuth only: access-token expiry (unix seconds), if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    #[serde(flatten)]
    pub status: MCPServerStatus,
}

impl MCPServerInfo {
    /// Name to show in the UI (display name, falling back to the config key).
    pub fn label(&self) -> &str {
        self.display_name.as_deref().unwrap_or(&self.name)
    }
}

/// MCP Servers list response
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct MCPServersResponse {
    pub servers: Vec<MCPServerInfo>,
}

/// `redirect_kind` for `POST /api/mcp-servers/{name}/oauth/start`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OAuthRedirectKind {
    Loopback,
    App,
    Paste,
}

/// Response of `POST /api/mcp-servers/{name}/oauth/start`.
#[derive(Clone, Deserialize, Serialize)]
pub struct OAuthStart {
    pub flow_id: String,
    pub authorization_url: String,
    pub redirect_uri: String,
    #[serde(default)]
    pub issuer: String,
    #[serde(default)]
    pub expires_at: u64,
}

// Manual Debug: the authorization URL carries the state (and PKCE challenge).
impl std::fmt::Debug for OAuthStart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthStart")
            .field("flow_id", &"<redacted>")
            .field("authorization_url", &"<redacted>")
            .field("redirect_uri", &self.redirect_uri)
            .field("issuer", &self.issuer)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

impl OAuthStart {
    /// Port of a loopback `redirect_uri` (`http://127.0.0.1:{port}/callback`).
    pub fn loopback_port(&self) -> Option<u16> {
        let url = url::Url::parse(&self.redirect_uri).ok()?;
        match url.host() {
            Some(url::Host::Ipv4(ip)) if ip.is_loopback() => url.port_or_known_default(),
            _ => None,
        }
    }
}

/// One preset of `GET /api/mcp-gallery`.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct GalleryEntry {
    pub id: String,
    pub display_name: String,
    pub url: String,
    /// `"none"` | `"oauth"` | `"headers"`
    #[serde(default)]
    pub auth: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub docs_url: String,
    #[serde(default)]
    pub needs_client_id: Option<bool>,
    #[serde(default)]
    pub client_id_hint: Option<String>,
    #[serde(default)]
    pub header_hint: Option<String>,
    /// A configured server already uses this URL.
    #[serde(default)]
    pub installed: bool,
}

impl GalleryEntry {
    pub fn needs_client_id(&self) -> bool {
        self.needs_client_id.unwrap_or(false)
    }
}

/// Outcome of `POST /api/mcp-servers/probe`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeOutcome {
    NoAuth,
    Oauth,
    NeedsHeaders,
    NotMcp,
    Unreachable,
    #[serde(other)]
    Unknown,
}

/// Response of `POST /api/mcp-servers/probe`.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ProbeResult {
    pub result: ProbeOutcome,
    #[serde(default)]
    pub tool_count: Option<u32>,
    #[serde(default)]
    pub tools: Option<Vec<String>>,
    #[serde(default)]
    pub issuer: Option<String>,
    #[serde(default)]
    pub scopes: Option<Vec<String>>,
    #[serde(default)]
    pub dcr_supported: Option<bool>,
    #[serde(default)]
    pub needs_client_id: Option<bool>,
    #[serde(default)]
    pub suggested_name: String,
    #[serde(default)]
    pub suggested_display_name: String,
    #[serde(default)]
    pub error: Option<String>,
}

impl ProbeResult {
    /// Host of the issuer (`https://github.com/login/oauth` → `github.com`).
    pub fn issuer_host(&self) -> Option<String> {
        let issuer = self.issuer.as_deref()?;
        url::Url::parse(issuer)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .or_else(|| Some(issuer.to_string()))
    }
}

/// `201` response of `POST /api/mcp-servers`.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AddServerResponse {
    #[serde(flatten)]
    pub server: MCPServerInfo,
    #[serde(default)]
    pub profiles_with_access: Vec<String>,
    #[serde(default)]
    pub profiles_without_access: Vec<String>,
}

/// Error body of the MCP endpoints: `{"error": "<message>", "code": "<code>"}`.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ApiErrorBody {
    pub error: String,
    #[serde(default)]
    pub code: String,
}


#[cfg(test)]
mod mcp_dto_tests {
    use super::*;

    #[test]
    fn mcp_list_tolerates_unknown_status_and_new_fields() {
        let json = r#"{"servers":[
            {"name":"fs","tool_count":2,"tools":["a","b"],"status":"connected"},
            {"name":"old","tool_count":0,"status":"failed","error":"boom"},
            {"name":"dw","display_name":"DeepWiki","transport":"http","auth":"none",
             "url":"https://mcp.deepwiki.com/mcp","tool_count":3,"tools":[],"status":"connected"},
            {"name":"off","transport":"stdio","auth":"none","tool_count":0,"tools":[],"status":"disabled"},
            {"name":"notion","transport":"http","auth":"oauth","tool_count":0,"tools":[],
             "status":"needs_auth","account_label":"x@y","scopes":["r"]}
        ]}"#;
        let resp: MCPServersResponse = serde_json::from_str(json).expect("list must parse");
        assert_eq!(resp.servers.len(), 5);
        assert!(matches!(resp.servers[0].status, MCPServerStatus::Connected));
        assert!(resp.servers[0].transport.is_none());
        match &resp.servers[1].status {
            MCPServerStatus::Failed { error } => assert_eq!(error, "boom"),
            other => panic!("expected Failed, got {other:?}"),
        }
        assert_eq!(resp.servers[2].label(), "DeepWiki");
        assert_eq!(resp.servers[2].url.as_deref(), Some("https://mcp.deepwiki.com/mcp"));
        assert!(matches!(resp.servers[3].status, MCPServerStatus::Disabled));
        assert!(matches!(resp.servers[4].status, MCPServerStatus::NeedsAuth));
        assert_eq!(resp.servers[4].account_label.as_deref(), Some("x@y"));
        assert_eq!(resp.servers[4].label(), "notion");
    }

    // ---- Tester-added (PR1 verification) ----

    #[test]
    fn mcp_list_arbitrary_unknown_status_and_old_server_payload() {
        // Old server: only name/tool_count/tools/status, lowercase statuses.
        let old = r#"{"servers":[
            {"name":"a","tool_count":1,"tools":["t"],"status":"connected"},
            {"name":"b","tool_count":0,"tools":[],"status":"failed","error":"e"}
        ]}"#;
        let r: MCPServersResponse = serde_json::from_str(old).unwrap();
        assert!(r.servers.iter().all(|s| s.display_name.is_none()
            && s.transport.is_none() && s.auth.is_none() && s.url.is_none()));
        assert_eq!(r.servers[0].label(), "a");

        // Unknown statuses of various shapes, plus extra unknown fields.
        let newer = r#"{"servers":[
            {"name":"x","status":"foo"},
            {"name":"y","status":"auth_expired","error":"expired","tool_count":4},
            {"name":"z","status":"connecting","tools":["q"],"extra":{"nested":true}}
        ]}"#;
        let r: MCPServersResponse = serde_json::from_str(newer).expect("must tolerate");
        assert_eq!(r.servers.len(), 3);
        assert!(matches!(r.servers[0].status, MCPServerStatus::Unknown));
        assert!(matches!(r.servers[1].status, MCPServerStatus::AuthExpired));
        assert!(matches!(r.servers[2].status, MCPServerStatus::Unknown));
        assert_eq!(r.servers[0].tool_count, 0);
        assert_eq!(r.servers[1].tool_count, 4);
    }

    #[test]
    fn mcp_parses_every_status() {
        let cases = [
            ("connected", "Connected"),
            ("disabled", "Disabled"),
            ("needs_auth", "NeedsAuth"),
            ("authorizing", "Authorizing"),
            ("auth_expired", "AuthExpired"),
            ("connecting", "Unknown"),
        ];
        for (wire, want) in cases {
            let json = format!(r#"{{"name":"n","status":"{wire}"}}"#);
            let info: MCPServerInfo = serde_json::from_str(&json).unwrap();
            let got = format!("{:?}", info.status);
            assert_eq!(got, want, "status {wire}");
        }
        let failed: MCPServerInfo =
            serde_json::from_str(r#"{"name":"n","status":"failed","error":"x"}"#).unwrap();
        assert!(matches!(failed.status, MCPServerStatus::Failed { ref error } if error == "x"));
    }

    #[test]
    fn mcp_oauth_fields_parse() {
        let json = r#"{"name":"notion","display_name":"Notion","transport":"http","auth":"oauth",
            "url":"https://mcp.notion.com/mcp","tool_count":2,"tools":["a","b"],
            "account_label":"ana@example.com","scopes":["read","write"],"expires_at":1767000000,
            "status":"connected"}"#;
        let info: MCPServerInfo = serde_json::from_str(json).unwrap();
        assert_eq!(info.account_label.as_deref(), Some("ana@example.com"));
        assert_eq!(info.scopes, vec!["read", "write"]);
        assert_eq!(info.expires_at, Some(1767000000));
    }

    #[test]
    fn mcp_ws_events_parse() {
        let upd = r#"{"type":"mcp_server_updated","server":{"name":"gh","transport":"http",
            "auth":"oauth","tool_count":0,"tools":[],"status":"authorizing"}}"#;
        match serde_json::from_str::<ServerEvent>(upd).unwrap() {
            ServerEvent::McpServerUpdated { server } => {
                assert_eq!(server.name, "gh");
                assert!(matches!(server.status, MCPServerStatus::Authorizing));
            }
            other => panic!("unexpected {other:?}"),
        }
        let auth = r#"{"type":"mcp_auth_required","conversation_id":"c1","server":"notion",
            "display_name":"Notion","tool":"notion_search","status":"auth_expired"}"#;
        match serde_json::from_str::<ServerEvent>(auth).unwrap() {
            ServerEvent::McpAuthRequired { conversation_id, server, display_name, tool, status } => {
                assert_eq!(conversation_id, "c1");
                assert_eq!(server, "notion");
                assert_eq!(display_name.as_deref(), Some("Notion"));
                assert_eq!(tool.as_deref(), Some("notion_search"));
                assert_eq!(status, "auth_expired");
            }
            other => panic!("unexpected {other:?}"),
        }
        let minimal = r#"{"type":"mcp_auth_required","conversation_id":"c","server":"s"}"#;
        assert!(matches!(
            serde_json::from_str::<ServerEvent>(minimal).unwrap(),
            ServerEvent::McpAuthRequired { display_name: None, .. }
        ));
        let rm = r#"{"type":"mcp_server_removed","name":"gh"}"#;
        assert!(matches!(
            serde_json::from_str::<ServerEvent>(rm).unwrap(),
            ServerEvent::McpServerRemoved { name } if name == "gh"
        ));
    }

    #[test]
    fn oauth_start_and_error_parse() {
        let start: OAuthStart = serde_json::from_str(
            r#"{"flow_id":"f","authorization_url":"https://as/authorize?x=1",
                "redirect_uri":"http://127.0.0.1:33418/callback","issuer":"https://as","expires_at":5}"#,
        )
        .unwrap();
        assert_eq!(start.loopback_port(), Some(33418));
        let mut other = start.clone();
        other.redirect_uri = "luna://oauth/callback".into();
        assert_eq!(other.loopback_port(), None);
        other.redirect_uri = "http://example.com:80/callback".into();
        assert_eq!(other.loopback_port(), None);

        let dbg = format!("{start:?}");
        assert!(!dbg.contains("authorize?x=1") && !dbg.contains("\"f\""), "{dbg}");

        let err: ApiErrorBody =
            serde_json::from_str(r#"{"error":"flow expired","code":"expired"}"#).unwrap();
        assert_eq!(err.code, "expired");
        assert_eq!(
            serde_json::to_string(&OAuthRedirectKind::Loopback).unwrap(),
            r#""loopback""#
        );
    }

    #[test]
    fn gallery_parses() {
        let json = r#"[
            {"id":"deepwiki","display_name":"DeepWiki","url":"https://mcp.deepwiki.com/mcp",
             "auth":"none","description":"d","docs_url":"https://x","installed":true},
            {"id":"github","display_name":"GitHub","url":"https://api.githubcopilot.com/mcp/",
             "auth":"oauth","description":"d","docs_url":"https://x","needs_client_id":true,
             "client_id_hint":"make an app"},
            {"id":"k","display_name":"K","url":"https://k/mcp","auth":"headers",
             "description":"","docs_url":"","header_hint":"Authorization: Bearer <key>"}
        ]"#;
        let g: Vec<GalleryEntry> = serde_json::from_str(json).unwrap();
        assert!(g[0].installed && !g[0].needs_client_id());
        assert!(g[1].needs_client_id() && !g[1].installed);
        assert_eq!(g[1].client_id_hint.as_deref(), Some("make an app"));
        assert_eq!(g[2].header_hint.as_deref(), Some("Authorization: Bearer <key>"));
    }

    #[test]
    fn probe_parses_every_result() {
        let oauth: ProbeResult = serde_json::from_str(
            r#"{"result":"oauth","issuer":"https://github.com/login/oauth","scopes":["repo"],
                "dcr_supported":false,"needs_client_id":true,
                "suggested_name":"github","suggested_display_name":"Github"}"#,
        )
        .unwrap();
        assert_eq!(oauth.result, ProbeOutcome::Oauth);
        assert_eq!(oauth.issuer_host().as_deref(), Some("github.com"));
        assert_eq!(oauth.needs_client_id, Some(true));

        let ok: ProbeResult = serde_json::from_str(
            r#"{"result":"no_auth","tool_count":2,"tools":["a","b"],
                "suggested_name":"deepwiki","suggested_display_name":"Deepwiki"}"#,
        )
        .unwrap();
        assert_eq!(ok.result, ProbeOutcome::NoAuth);
        assert_eq!(ok.tool_count, Some(2));

        for (wire, want) in [
            ("needs_headers", ProbeOutcome::NeedsHeaders),
            ("not_mcp", ProbeOutcome::NotMcp),
            ("unreachable", ProbeOutcome::Unreachable),
            ("something_new", ProbeOutcome::Unknown),
        ] {
            let json = format!(
                r#"{{"result":"{wire}","error":"e","suggested_name":"n","suggested_display_name":"N"}}"#
            );
            let r: ProbeResult = serde_json::from_str(&json).unwrap();
            assert_eq!(r.result, want);
            assert_eq!(r.error.as_deref(), Some("e"));
        }
    }

    #[test]
    fn add_response_parses() {
        let json = r#"{"name":"notion","display_name":"Notion","transport":"http","auth":"oauth",
            "url":"https://mcp.notion.com/mcp","tool_count":0,"tools":[],"status":"needs_auth",
            "profiles_with_access":["default"],"profiles_without_access":["kids"]}"#;
        let r: AddServerResponse = serde_json::from_str(json).unwrap();
        assert_eq!(r.server.name, "notion");
        assert!(matches!(r.server.status, MCPServerStatus::NeedsAuth));
        assert_eq!(r.profiles_with_access, vec!["default"]);
        assert_eq!(r.profiles_without_access, vec!["kids"]);

        let failed = r#"{"name":"x","tool_count":0,"tools":[],"status":"failed","error":"boom"}"#;
        let r: AddServerResponse = serde_json::from_str(failed).unwrap();
        assert!(matches!(r.server.status, MCPServerStatus::Failed { ref error } if error == "boom"));
        assert!(r.profiles_without_access.is_empty());
    }
}
