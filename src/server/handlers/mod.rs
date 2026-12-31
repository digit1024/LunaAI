use crate::{
    config::AppConfig,
    embeddings::EmbeddingProvider,
    llm,
    prompts::PromptManager,
    server::conversation_subscriptions::ConnectionId,
    server::dto::{ClientCommand, ServerEvent},
    services::{client_tools::{ClientToolBroker, PhoneOffer}, ScheduleService},
    storage::{Storage},
};
use agentic_loop::mcp_servers_registry::MCPServerRegistry;
use anyhow::{anyhow, Context, Result};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
use tokio::sync::{mpsc::Sender, RwLock};
use uuid::Uuid;

mod agent;
mod conversation;
mod helpers;
mod memory;
mod profile;
mod spawn;

pub(crate) use helpers::record_and_build_memories_recalled_event;
pub use spawn::run_scheduled_task;

pub struct ServerContext {
    pub config: Arc<AppConfig>,
    pub server_cfg: Arc<crate::config::ServerConfig>,
    /// Ephemeral token for static file URLs (not the permanent API key).
    pub static_token: String,
    /// Per-IP auth failure throttle (brute-force slowdown).
    pub auth_throttle: Arc<crate::server::http::AuthThrottle>,
    pub prompt_manager: PromptManager,
    pub storage: Arc<Storage>,
    pub mcp_registry: Arc<RwLock<MCPServerRegistry>>,
    /// OAuth sign-in for remote MCP servers (start / complete / cancel /
    /// disconnect); shares `mcp_registry` and its token store.
    pub mcp_oauth: Arc<agentic_loop::mcp_oauth::McpOAuthService>,
    /// `mcp_config.json` (live config; servers added / edited / removed from
    /// the apps are written here).
    pub mcp_config_store: Arc<crate::config::mcp_store::McpConfigStore>,
    pub subscriptions: Arc<crate::server::conversation_subscriptions::ConversationSubscriptions>,
    pub schedule_service: Arc<ScheduleService>,
    /// Embedding provider for memory vector search. None when embedding is disabled.
    pub embedding_provider: Option<Arc<dyn EmbeddingProvider>>,
    /// Per-conversation agent runs (abort handles); prevents double-spawn across connections.
    pub active_agent_runs: Arc<RwLock<HashMap<Uuid, tokio::task::AbortHandle>>>,
    /// Calls to the phones that messages came from.
    pub client_tools: Arc<ClientToolBroker>,
}

pub(crate) struct RunAgentOptions {
    pub auto_summarize: bool,
    pub triggering_message_rowid: Option<i64>,
    /// The triggering message was spoken in a client's voice mode.
    pub voice_mode: bool,
    /// What the user heard of the previous reply before cutting in.
    pub interrupted_reply: Option<String>,
    /// What the phone that sent the message can do.
    pub phone: Option<PhoneOffer>,
}

/// Voice-mode details of a sent message.
#[derive(Default)]
pub(crate) struct VoiceTurn {
    pub voice_mode: bool,
    pub interrupted_reply: Option<String>,
}

pub struct SessionState {
    pub profile_name: String,
    pub llm_client: Arc<dyn crate::llm::LlmClient>,
    pub active_conversation_id: Option<Uuid>,
}

impl SessionState {
    pub fn new(config: &AppConfig) -> Result<Self> {
        let default_name = &config.default;
        let resolved = config.resolve_default_profile().ok_or_else(|| {
            let hint = if !config.profiles.contains_key(default_name) {
                format!(
                    "Profile '{default_name}' is not defined in [profiles]. Add [profiles.{default_name}] with model_preset and tools_policy (see docs/sample_config.toml)."
                )
            } else {
                let preset_name = config
                    .profiles
                    .get(default_name)
                    .map(|p| p.model_preset.clone())
                    .unwrap_or_default();
                format!(
                    "Profile '{default_name}' references model_preset '{preset_name}' which is not defined in [model_presets]. Add [model_presets.{preset_name}] (see docs/sample_config.toml)."
                )
            };
            anyhow::anyhow!("No default profile or preset configured. {}", hint)
        })?;
        Ok(Self {
            profile_name: config.default.clone(),
            llm_client: llm::build_llm_client(resolved.preset()),
            active_conversation_id: None,
        })
    }

    pub fn update_profile(&mut self, profile_name: &str, config: &AppConfig) -> Result<()> {
        let resolved = config
            .resolve_profile(profile_name)
            .context("Profile or its model preset not found")?;
        self.profile_name = profile_name.to_string();
        self.llm_client = llm::build_llm_client(resolved.preset());
        Ok(())
    }

    /// Allow-set of tool names for the active profile, computed from the
    /// registry's **current** tool snapshots (cheap: no connection locks).
    /// Computed per agent run rather than cached on the session, so servers
    /// that connect after the session was created (OAuth sign-in, background
    /// retry, restart) are picked up by the next run.
    pub async fn compute_allowed_tool_names(
        &self,
        config: &AppConfig,
        mcp_registry: &RwLock<MCPServerRegistry>,
    ) -> Result<HashSet<String>> {
        let resolved = self.active_resolved(config)?;
        crate::tools_policy::compute_allowed_tool_names(mcp_registry, config, resolved.profile())
            .await
            .context("Compute tools policy for profile")
    }

    /// Resolve current profile name to profile + preset. Use for building messages and token counts.
    pub fn active_resolved(&self, config: &AppConfig) -> Result<crate::config::ResolvedProfile> {
        config
            .resolve_profile(&self.profile_name)
            .or_else(|| config.resolve_default_profile())
            .context("No active profile configured")
    }
}

pub struct ServerHandler {
    pub ctx: Arc<ServerContext>,
    pub session: SessionState,
    pub connection_id: ConnectionId,
    outbound: Sender<ServerEvent>,
}

impl ServerHandler {
    pub fn new(
        ctx: Arc<ServerContext>,
        connection_id: ConnectionId,
        outbound: Sender<ServerEvent>,
    ) -> Result<Self> {
        Ok(Self {
            session: SessionState::new(&ctx.config)?,
            ctx,
            connection_id,
            outbound,
        })
    }

    pub async fn handle_command(&mut self, command: ClientCommand) {
        // A client tool result can hold contacts or notifications.
        if !matches!(command, ClientCommand::ClientToolResult { .. }) {
            tracing::debug!("Received command: {:?}", command);
        }
        let result = match command {
            ClientCommand::HealthCheck => self.handle_health().await,
            ClientCommand::StartConversation { title, internal } => {
                self.handle_start_conversation(title, internal).await
            }
            ClientCommand::LoadConversation { conversation_id } => {
                self.handle_load_conversation(conversation_id).await
            }
            ClientCommand::ListConversations {
                query,
                limit,
                offset,
                include_internal,
            } => {
                self.handle_list_conversations(query, limit, offset, include_internal)
                    .await
            }
            ClientCommand::ChangeProfile { profile } => self.handle_change_profile(profile).await,
            ClientCommand::ListProfiles => self.handle_list_profiles().await,
            ClientCommand::SendMessage {
                conversation_id,
                content,
                attachment_ids,
                internal,
                voice_mode,
                interrupted_reply,
                phone,
            } => {
                self.handle_send_message(
                    conversation_id,
                    content,
                    attachment_ids,
                    internal,
                    VoiceTurn {
                        voice_mode: voice_mode.unwrap_or(false),
                        interrupted_reply,
                    },
                    phone,
                )
                .await
            }
            ClientCommand::ClientToolResult { call_id, content, is_error } => {
                self.ctx.client_tools.complete(self.connection_id.0, &call_id, content, is_error);
                Ok(())
            }
            ClientCommand::DeleteConversation { conversation_id } => {
                self.handle_delete_conversation(conversation_id).await
            }
            ClientCommand::TruncateConversation { conversation_id, message_id } => {
                self.handle_truncate_conversation(conversation_id, message_id).await
            }
            ClientCommand::StopStreaming { conversation_id } => {
                self.handle_stop_streaming(conversation_id).await
            }
            ClientCommand::SummarizeConversation { conversation_id } => {
                self.handle_summarize_conversation(conversation_id).await
            }
            ClientCommand::ResumeAgent { conversation_id } => {
                self.handle_resume_agent(conversation_id).await
            }
            ClientCommand::RenameConversation {
                conversation_id,
                title,
            } => self.handle_rename_conversation(conversation_id, title).await,
            ClientCommand::SetConversationInternal {
                conversation_id,
                internal,
            } => self.handle_set_conversation_internal(conversation_id, internal).await,
            ClientCommand::ListMemories {
                query,
                limit,
                offset,
            } => self.handle_list_memories(query, limit, offset).await,
            ClientCommand::UpdateMemory {
                id,
                content,
                category,
                importance,
            } => self.handle_update_memory(id, content, category, importance).await,
            ClientCommand::DeleteMemory { id } => self.handle_delete_memory(id).await,
        };

        if let Err(err) = result {
            let _ = self.send_event(ServerEvent::Error {
                message: err.to_string(),
            });
        }
    }

    fn send_event(&self, event: ServerEvent) -> Result<()> {
        self.outbound.try_send(event).map_err(|e| match e {
            tokio::sync::mpsc::error::TrySendError::Full(_) => {
                anyhow!("WebSocket outbound queue full (client too slow); event dropped")
            }
            tokio::sync::mpsc::error::TrySendError::Closed(_) => {
                anyhow!("WebSocket outbound channel closed")
            }
        })
    }

    async fn handle_health(&self) -> Result<()> {
        let timestamp = chrono::Utc::now().timestamp();
        self.send_event(ServerEvent::HealthOk {
            timestamp,
            profile: self.session.profile_name.clone(),
            static_token: self.ctx.static_token.clone(),
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{LlmProfile, ModelPreset, ToolsPolicy};
    use agentic_loop::mcp::Tool;
    use agentic_loop::mcp_config::model::MCPServerConfig;
    use agentic_loop::mcp_connection::MCPConnection;

    /// A registered (not spawned) server whose tool snapshot lists `tools`.
    fn connection_with_tools(name: &str, tools: &[&str]) -> MCPConnection {
        let cfg = MCPServerConfig { command: Some("true".into()), ..Default::default() };
        let conn = MCPConnection::new(name.into(), cfg);
        let list: Vec<Tool> = tools
            .iter()
            .map(|t| Tool::new(t.to_string(), "test", serde_json::Map::new()))
            .collect();
        *conn.tools_handle().write().unwrap() = Arc::new(list);
        conn
    }

    /// Regression: tools of a server that connects after the session was
    /// created (OAuth sign-in, retry recovery) must be allowed on the next
    /// run without a server restart; servers outside `enabled_mcp` stay out.
    #[tokio::test]
    async fn run_allow_set_includes_servers_connected_after_session_start() {
        let mut config = AppConfig { default: "p".into(), ..Default::default() };
        config.model_presets.insert("m".into(), ModelPreset::default());
        config.profiles.insert(
            "p".into(),
            LlmProfile { model_preset: "m".into(), tools_policy: "pol".into(), ..LlmProfile::default() },
        );
        config.tools_policies.insert(
            "pol".into(),
            ToolsPolicy {
                enabled_mcp: vec!["remote".into()],
                enabled_tools: vec!["*".into()],
                disabled_tools: Vec::new(),
            },
        );
        let registry = RwLock::new(MCPServerRegistry::new());
        let session = SessionState::new(&config).unwrap();

        let before = session.compute_allowed_tool_names(&config, &registry).await.unwrap();
        assert!(!before.contains("remote_search"));

        {
            let mut guard = registry.write().await;
            guard.insert_connection("remote".into(), connection_with_tools("remote", &["remote_search"]));
            guard.insert_connection("other".into(), connection_with_tools("other", &["other_tool"]));
        }

        let after = session.compute_allowed_tool_names(&config, &registry).await.unwrap();
        assert!(after.contains("remote_search"), "late-connected server's tools must be allowed");
        assert!(!after.contains("other_tool"), "server outside enabled_mcp must stay excluded");
    }
}
