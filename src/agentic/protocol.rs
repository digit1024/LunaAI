use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;

use crate::config::AttachmentRagConfig;
use crate::embeddings::EmbeddingProvider;
use crate::services::client_tools::ClientTools;

/// Context passed into the agent loop for internal tools (e.g. schedule_task).
#[derive(Clone)]
pub struct RunContext {
    pub conversation_id: Option<Uuid>,
    pub profile_name: String,
    /// Allowed tool names from tools policy; internal tools are only added if their name is in this set.
    pub allowed_tool_names: std::collections::HashSet<String>,
    /// Embedding provider for memory vector index. None when embedding is disabled.
    pub embedding_provider: Option<Arc<dyn EmbeddingProvider>>,
    /// Thresholds for attachment document RAG.
    pub attachment_rag: AttachmentRagConfig,
    /// `spawn_worker` nesting depth of this run: 0 for top-level runs,
    /// parent + 1 for workers. Bounded by `[agentic].max_worker_depth`.
    pub depth: u32,
    /// Tools of the phone this run's message came from, if it offered any.
    /// Never passed on to workers.
    pub client_tools: Option<Arc<ClientTools>>,
}

impl std::fmt::Debug for RunContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunContext")
            .field("conversation_id", &self.conversation_id)
            .field("profile_name", &self.profile_name)
            .field("allowed_tool_names", &self.allowed_tool_names)
            .field("embedding_provider", &self.embedding_provider.as_ref().map(|_| "Some"))
            .field("attachment_rag", &self.attachment_rag)
            .field("depth", &self.depth)
            .field("client_tools", &self.client_tools)
            .finish()
    }
}

/// Capacity of the bounded agent-update channel between the agentic loop and
/// its persistence/broadcast consumer. Bounded so a stalled consumer applies
/// backpressure to the loop instead of growing memory without limit.
pub const AGENT_UPDATE_CHANNEL_CAP: usize = 256;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlannedTool {
    pub id: String,
    pub name: String,
    pub params_json: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AgentUpdate {
    AssistantStreamingStarted,
    AssistantDelta {
        text_chunk: String,
        seq: u64,
    },
    ReasoningContentDelta {
        chunk: String,
    },
    AssistantComplete {
        full_text: String,
        reasoning_content: Option<String>, // For DeepSeek thinking/reasoning content
    },
    ToolPlanned {
        plan_items: Vec<PlannedTool>,
    },
    ToolStarted {
        tool_call_id: String,
        name: String,
        params_json: String,
    },
    ToolResult {
        tool_call_id: String,
        name: String,
        result_json: String,
    },
    ToolError {
        tool_call_id: String,
        name: String,
        error: String,
        retryable: bool,
    },
    ConversationComplete {
        final_text: String,
    },
    ModelError {
        error: String,
    },
    /// A tool call hit an MCP server that needs a sign-in (sent at most once
    /// per server per run). No durable side effect.
    McpAuthRequired {
        server: String,
        display_name: String,
        tool: String,
        /// `needs_auth` | `auth_expired`
        status: String,
    },
}