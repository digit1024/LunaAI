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
/// `Unknown` absorbs statuses added by newer servers (e.g. `needs_auth`) so a
/// single unrecognised entry doesn't fail the whole list.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum MCPServerStatus {
    Connected,
    Failed { error: String },
    Disabled,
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
        assert!(matches!(resp.servers[4].status, MCPServerStatus::Unknown));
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
        assert!(r.servers.iter().all(|s| matches!(s.status, MCPServerStatus::Unknown)));
        assert_eq!(r.servers[0].tool_count, 0);
        assert_eq!(r.servers[1].tool_count, 4);
    }
}
