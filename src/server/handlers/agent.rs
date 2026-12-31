use super::{
    helpers::{
        message_uuid_to_rowid, recalls_map_for_conversation, resolve_attachment_upload_path,
        to_conversation_view, truncate_preview,
    },
    spawn::spawn_agent_task,
    RunAgentOptions, ServerHandler, VoiceTurn,
};
use crate::{
    llm::{Message as LlmMessage, Role},
    services::{client_tools::{ClientTools, PhoneOffer}, context_refs, conversation_tail, ContextService, MessageConverter},
    server::dto::ServerEvent,
    storage::sqlite_storage_simple::{Message as StorageMessage, MessageMetadata},
};
use anyhow::{anyhow, Context, Result};
use std::sync::Arc;
use uuid::Uuid;

impl ServerHandler {
    pub(super) async fn handle_summarize_conversation(&mut self, conversation_id: String) -> Result<()> {
        let uuid = Uuid::parse_str(&conversation_id).context("invalid conversation id format")?;

        // Resolve profile & LLM client for this session
        let resolved = self.session.active_resolved(&self.ctx.config)?;
        let llm_client = self.session.llm_client.clone();
        let storage = self.ctx.storage.clone();

        let summary = ContextService::perform_manual_summarization(
            uuid,
            storage,
            &llm_client,
            &resolved,
            &self.ctx.config.conversation_compact,
        )
        .await?;

        tracing::info!(
            conversation_id = %uuid,
            summary_length = summary.len(),
            "Manual summarization completed"
        );

        // Notify this client that summarization finished
        self.send_event(ServerEvent::Info {
            message: "Conversation summarized.".into(),
        })?;

        // Reload updated conversation view for this connection
        self.handle_load_conversation(conversation_id).await
    }

    /// Resume the agentic loop from persisted history without a new user message.
    pub(super) async fn handle_resume_agent(&mut self, conversation_id: String) -> Result<()> {
        let uuid = Uuid::parse_str(&conversation_id).context("invalid conversation id format")?;

        {
            let storage = self.ctx.storage.clone();
            if storage
                .get_conversation(&uuid)
                .context("failed to get conversation")?
                .is_none()
            {
                return Err(anyhow!("Conversation not found"));
            }
        }

        self.session.active_conversation_id = Some(uuid);
        self.ctx
            .subscriptions
            .set_viewing(
                self.connection_id,
                Some(uuid),
                self.outbound.clone(),
            )
            .await;

        if self.repair_incomplete_tool_tail(uuid).await? {
            self.ctx
                .subscriptions
                .broadcast(
                    uuid,
                    ServerEvent::Info {
                        message: "Removed incomplete tool turn; resuming agent.".into(),
                    },
                )
                .await;
            self.broadcast_conversation_loaded(uuid).await?;
        }

        {
            let storage = self.ctx.storage.clone();
            let db_messages = storage
                .load_conversation_messages(&uuid.to_string())
                .context("failed to load conversation messages")?;
            let context = MessageConverter::llm_context_messages(&db_messages);
            if context.is_empty() {
                return Err(anyhow!("Nothing to resume: conversation has no messages"));
            }
        }

        self.run_agent_for_conversation(
            uuid,
            RunAgentOptions {
                auto_summarize: true,
                triggering_message_rowid: None,
                voice_mode: false,
                interrupted_reply: None,
                phone: None,
            },
        )
            .await
    }
    pub(super) async fn repair_incomplete_tool_tail(&self, conv_uuid: Uuid) -> Result<bool> {
        let ids = {
            let storage = self.ctx.storage.clone();
            let db_messages = storage
                .load_conversation_messages(&conv_uuid.to_string())
                .context("failed to load conversation messages")?;
            conversation_tail::ids_to_repair_incomplete_tool_tail(&db_messages)
        };
        if ids.is_empty() {
            return Ok(false);
        }
        let storage = self.ctx.storage.clone();
        storage
            .delete_messages(&ids)
            .context("failed to delete incomplete tool tail")?;
        tracing::info!(
            conversation_id = %conv_uuid,
            deleted = ids.len(),
            "Repaired incomplete tool tail before resume"
        );
        Ok(true)
    }
    pub(super) async fn broadcast_conversation_loaded(&self, uuid: Uuid) -> Result<()> {
        let storage = self.ctx.storage.clone();
        let conv = storage
            .get_conversation(&uuid)
            .context("failed to load conversation")?
            .ok_or_else(|| anyhow!("Conversation not found"))?;
        let recalls = recalls_map_for_conversation(&storage, &conv)?;
        let view = to_conversation_view(&conv, &recalls);
        drop(storage);
        self.ctx
            .subscriptions
            .broadcast(
                uuid,
                ServerEvent::ConversationLoaded {
                    conversation: view,
                },
            )
            .await;
        Ok(())
    }
    pub(super) async fn try_spawn_tracked_agent(
        &mut self,
        conversation_uuid: Uuid,
        agent_messages: Vec<LlmMessage>,
        phone: Option<PhoneOffer>,
    ) -> Result<()> {
        // Clone the handles we need up front so we can hold ONE write lock
        // across check + spawn + insert. Doing the existence check and the
        // insert under separate lock acquisitions is a TOCTOU race: two
        // concurrent SendMessage commands could both pass the check and both
        // spawn an agent for the same conversation.
        let runs = self.ctx.active_agent_runs.clone();
        let ctx = self.ctx.clone();
        let profile_name = self.session.profile_name.clone();
        let llm_client = self.session.llm_client.clone();
        // Fresh per run (before taking the runs lock): tools of servers that
        // connected since the session started must be allowed.
        let allowed_tool_names = self
            .session
            .compute_allowed_tool_names(&self.ctx.config, &self.ctx.mcp_registry)
            .await?;

        let client_tools = match &phone {
            Some(offer) => {
                let outbound = self.outbound.clone();
                let send = move |message| {
                    outbound.try_send(ServerEvent::from_client_tool(conversation_uuid, message)).is_ok()
                };
                let resolved = self.session.active_resolved(&self.ctx.config)?;
                let policy = self
                    .ctx
                    .config
                    .tools_policies
                    .get(&resolved.profile().tools_policy)
                    .cloned()
                    .unwrap_or_default();
                ClientTools::new(
                    self.ctx.client_tools.clone(),
                    self.connection_id.0,
                    Box::new(send),
                    offer,
                    &policy,
                )
                .map(Arc::new)
            }
            None => None,
        };

        let mut map = runs.write().await;
        if map.contains_key(&conversation_uuid) {
            return Err(anyhow!("Agent already running for this conversation"));
        }
        let handle = spawn_agent_task(
            ctx,
            conversation_uuid,
            agent_messages,
            profile_name,
            llm_client,
            allowed_tool_names,
            client_tools,
        );
        map.insert(conversation_uuid, handle.abort_handle());
        Ok(())
    }
    pub(super) async fn run_agent_for_conversation(
        &mut self,
        conversation_uuid: Uuid,
        options: RunAgentOptions,
    ) -> Result<()> {
        use crate::server::context_pipeline::{ContextPipeline, RunAgentOptions as PipelineOptions};

        let resolved = self.session.active_resolved(&self.ctx.config)?.clone();
        let llm_messages = self.build_llm_messages(conversation_uuid).await?;
        let pipeline = ContextPipeline::new(
            &self.ctx,
            &self.session,
            &self.outbound,
            conversation_uuid,
            options.triggering_message_rowid,
        );
        let agent_messages = pipeline
            .prepare_for_agent(
                llm_messages,
                &resolved,
                PipelineOptions {
                    auto_summarize: options.auto_summarize,
                    voice_mode: options.voice_mode,
                    interrupted_reply: options.interrupted_reply,
                },
                || self.build_llm_messages(conversation_uuid),
            )
            .await?;

        self.try_spawn_tracked_agent(conversation_uuid, agent_messages, options.phone)
            .await
    }
    pub(super) async fn handle_send_message(
        &mut self,
        conversation_id: Option<String>,
        content: String,
        attachment_ids: Option<Vec<String>>,
        internal: Option<bool>,
        voice: VoiceTurn,
        phone: Option<PhoneOffer>,
    ) -> Result<()> {
        let has_attachments = attachment_ids
            .as_ref()
            .map(|v| !v.is_empty())
            .unwrap_or(false);
        if content.trim().is_empty() && !has_attachments {
            return Err(anyhow!("Cannot send an empty message"));
        }

        let storage = self.ctx.storage.clone();
        let mut pending_profile_switch: Option<String> = None;
        let conversation_uuid = if let Some(existing) = conversation_id {
            let uuid = Uuid::parse_str(&existing).context("invalid conversation id")?;

            // The conversation is the source of truth for its profile. If it
            // differs from this session, adopt it into the session (same
            // semantics as LoadConversation) instead of silently rewriting the
            // conversation — two devices on different profiles used to flip the
            // conversation's profile back and forth on every send.
            if let Some(conv) = storage.get_conversation(&uuid).context("failed to get conversation")? {
                match &conv.profile_name {
                    Some(conv_profile) if conv_profile != &self.session.profile_name => {
                        pending_profile_switch = Some(conv_profile.clone());
                    }
                    None => {
                        // Legacy conversation with no stored profile: adopt the session's.
                        let _ = storage.update_conversation_profile(&uuid, Some(self.session.profile_name.as_str()))
                            .context("failed to update conversation profile");
                    }
                    _ => {}
                }
            }

            uuid
        } else {
            // Store current profile when creating new conversation
            let profile_name = Some(self.session.profile_name.clone());
            let create_internal = internal.unwrap_or(false);
            let conv_id = storage
                .create_conversation_with_profile(
                    "Generating title...".to_string(),
                    profile_name.as_deref(),
                    create_internal,
                )
                .context("failed to create conversation")?;
            let preview = truncate_preview(&content);
            let _ = storage.update_conversation_title(&conv_id, preview);
            self.send_event(ServerEvent::ConversationCreated {
                conversation_id: conv_id.to_string(),
            })?;
            conv_id
        };
        // Release the storage guard: attachment materialization, vision
        // describing and RAG indexing below take their own locks / do I/O.
        drop(storage);

        // Adopt the conversation's profile into this session if it differed
        // (the run's tools policy is computed from it at spawn time).
        if let Some(profile) = pending_profile_switch {
            self.session
                .update_profile(&profile, &self.ctx.config)
                .with_context(|| format!("switch to conversation profile '{profile}'"))?;
            self.send_event(ServerEvent::ProfileChanged { profile })?;
        }

        let uploads_base = self.ctx.config.uploads_dir();
        let rag_cfg = self.ctx.config.attachment_rag.clone();
        let emb = self.ctx.embedding_provider.as_deref();

        // 1) Resolve + validate attachments (local I/O only — no network yet).
        let mut resolved_attachments: Vec<crate::llm::Attachment> = Vec::new();
        let mut resolved_uids: Vec<String> = Vec::new();
        if let Some(ids) = attachment_ids.as_ref() {
            for uid in ids {
                let uid = uid.trim();
                if uid.is_empty() {
                    return Err(anyhow!("Invalid empty attachment id"));
                }
                let path = resolve_attachment_upload_path(&uploads_base, &conversation_uuid, uid)
                    .await
                    .with_context(|| format!("resolve attachment {}", uid))?;
                let stem_uid = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or(uid)
                    .to_string();
                let mut att = crate::llm::file_utils::load_attachment(&path).await.context("read attachment")?;
                crate::llm::file_utils::validate_file_for_llm(&att)?;
                if let Ok(Some(name)) = self.ctx.storage.upload_name(&stem_uid) {
                    att.file_name = name;
                }
                crate::services::attachment_rag::trim_for_inline(&mut att, rag_cfg.inline_max_chars);
                resolved_uids.push(stem_uid);
                resolved_attachments.push(att);
            }
        }

        // 2) Persist the user message and ack IMMEDIATELY. The slow network
        //    work (vision describe, RAG embedding) happens after the ack so
        //    clients are never left waiting for it before their message is
        //    durably stored and acknowledged.
        let to_store =
            crate::llm::file_utils::strip_attachments_for_storage(resolved_attachments.clone());
        let metadata = MessageMetadata {
            attachments: if to_store.is_empty() {
                None
            } else {
                Some(to_store.as_slice())
            },
            ..MessageMetadata::default()
        };

        let message_id = {
            let storage = self.ctx.storage.clone();
            storage
                .add_message_with_metadata(
                    &conversation_uuid,
                    "user".to_string(),
                    content.clone(),
                    None,
                    metadata,
                )
                .context("failed to persist user message")?
        };

        self.send_event(ServerEvent::MessageAccepted {
            conversation_id: conversation_uuid.to_string(),
            message_id: message_id.to_string(),
        })?;

        // Subscribe this connection so it (and any other viewer) receives broadcast events
        self.ctx
            .subscriptions
            .set_viewing(
                self.connection_id,
                Some(conversation_uuid),
                self.outbound.clone(),
            )
            .await;

        // 3) Vision pass (network): route images through the auxiliary vision
        //    model (describe-once) so base64 bytes never reach the main model.
        //    Descriptions are patched into the persisted message metadata.
        let main_preset = self.session.active_resolved(&self.ctx.config)?.preset().clone();
        let vision_client = self.ctx.config.vision_client();
        let mut described_any = false;
        if let Some(client) = &vision_client {
            for (att, stem_uid) in resolved_attachments.iter_mut().zip(resolved_uids.iter()) {
                if !crate::services::vision::should_describe(
                    &self.ctx.config,
                    &main_preset,
                    &att.mime_type,
                ) {
                    continue;
                }
                match crate::services::vision::describe_cached(
                    &self.ctx.storage,
                    client,
                    &self.ctx.config,
                    att,
                    None,
                )
                .await
                {
                    Ok(description) => {
                        att.description = Some(description);
                        att.content = None;
                        described_any = true;
                    }
                    Err(e) => tracing::warn!(
                        error = %e,
                        uid = %stem_uid,
                        "Vision describe failed; embedding image instead"
                    ),
                }
            }
        }
        if described_any {
            let updated = crate::llm::file_utils::strip_attachments_for_storage(
                resolved_attachments.clone(),
            );
            if let Some(rowid) = message_uuid_to_rowid(&message_id) {
                let storage = self.ctx.storage.clone();
                if let Err(e) = storage.update_message_attachments(rowid, &updated) {
                    tracing::warn!(
                        error = %e,
                        "Failed to persist vision descriptions on message; images will be embedded instead"
                    );
                }
            }
        }

        // 4) RAG indexing (network): auxiliary, failures are non-fatal.
        let storage_arc = self.ctx.storage.clone();
        for (att, uid) in resolved_attachments.iter().zip(resolved_uids.iter()) {
            if att.total_chars.is_none() {
                continue; // stored whole
            }
            if let Err(e) = crate::services::attachment_rag::index_large_attachment_if_needed(
                storage_arc.clone(),
                emb,
                &rag_cfg,
                &conversation_uuid.to_string(),
                uid,
                &att.file_name,
                &att.file_path,
            )
            .await
            {
                tracing::warn!(error = %e, attachment_uid = %uid, "Attachment RAG indexing failed");
            }
        }

        // 5) Run the agent.
        self.run_agent_for_conversation(
            conversation_uuid,
            RunAgentOptions {
                auto_summarize: true,
                triggering_message_rowid: message_uuid_to_rowid(&message_id),
                voice_mode: voice.voice_mode,
                interrupted_reply: voice.interrupted_reply,
                phone,
            },
        )
        .await
    }
    pub(super) async fn handle_stop_streaming(&mut self, conversation_id: Option<String>) -> Result<()> {
        // None means "stop whatever this session is currently working on".
        let conv_id_str = match conversation_id {
            Some(s) => s,
            None => self
                .session
                .active_conversation_id
                .map(|u| u.to_string())
                .ok_or_else(|| {
                    anyhow!("No conversation specified and this session has no active conversation to stop")
                })?,
        };
        let uuid = Uuid::parse_str(&conv_id_str).context("invalid conversation id format")?;

        if let Some(abort) = self.ctx.active_agent_runs.write().await.remove(&uuid) {
            abort.abort();
        }

        let event = ServerEvent::StreamingStopped {
            conversation_id: conv_id_str,
        };
        self.send_event(event.clone())?;
        self.ctx
            .subscriptions
            .broadcast_excluding(uuid, event, self.connection_id)
            .await;

        Ok(())
    }
    pub(super) async fn build_llm_messages(&self, conversation_id: Uuid) -> Result<Vec<LlmMessage>> {
        let storage = self.ctx.storage.clone();
        // Load messages directly from storage (more efficient than loading full conversation)
        let db_messages = storage
            .load_conversation_messages(&conversation_id.to_string())
            .context("failed to load conversation messages")?;

        let context: Vec<StorageMessage> = MessageConverter::llm_context_messages(&db_messages)
            .into_iter()
            .cloned()
            .collect();
        let mut messages = MessageConverter::db_to_llm(&context, true);
        drop(storage);

        // Expand `@file:` / `@folder:` references transiently for user turns.
        // Never persisted: the transcript keeps the token the user typed.
        let policy = context_refs::RefPolicy::new(
            self.ctx.config.files_root(),
            self.ctx.config.files.max_refs,
            self.ctx.config.files.max_bytes,
        );
        for message in messages.iter_mut() {
            if message.role == Role::User
                && (message.content.contains("@file:") || message.content.contains("@folder:"))
            {
                message.content = context_refs::expand(&message.content, &policy);
            }
        }

        // Expand `@attach:<uid>` tokens that name a file which is not attached
        // to the message (the converter removed the others).
        let uploads_base = self.ctx.config.uploads_dir();
        let max_inline = self.ctx.config.attachment_rag.inline_max_chars;
        let mut expansions: Vec<(usize, String)> = Vec::new();
        for (index, message) in messages.iter().enumerate() {
            if message.role == Role::User && message.content.contains("@attach:") {
                let content = super::helpers::expand_attach_tokens(
                    &message.content,
                    &uploads_base,
                    &conversation_id,
                    max_inline,
                )
                .await;
                expansions.push((index, content));
            }
        }
        for (index, content) in expansions {
            messages[index].content = content;
        }

        let resolved = self.session.active_resolved(&self.ctx.config)?;
        crate::llm::attachments::fit(&mut messages, resolved.preset());

        Ok(messages)
    }
}

