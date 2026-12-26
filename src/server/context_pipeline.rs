use crate::{
    config::ResolvedProfile,
    llm::compaction::engine::BoundaryCompactor,
    llm::tokenizer::TokenCounter,
    llm::{Message as LlmMessage, Role},
    services::ContextService,
    server::dto::ServerEvent,
    server::handlers::{ServerContext, SessionState},
};
use anyhow::Result;
use std::{future::Future, sync::Arc};
use tokio::sync::mpsc::Sender;
use uuid::Uuid;

pub struct RunAgentOptions {
    pub auto_summarize: bool,
    /// Add speech-friendly guidance: the reply will be read aloud.
    pub voice_mode: bool,
    /// The user cut into the previous spoken reply after hearing this.
    pub interrupted_reply: Option<String>,
}

pub struct ContextPipeline<'a> {
    ctx: &'a Arc<ServerContext>,
    session: &'a SessionState,
    outbound: &'a Sender<ServerEvent>,
    conversation_id: Uuid,
    triggering_message_rowid: Option<i64>,
}

fn count_tokens(msgs: &[LlmMessage], counter: &TokenCounter) -> usize {
    msgs.iter()
        .map(|m| counter.count_message_tokens(m))
        .sum()
}

impl<'a> ContextPipeline<'a> {
    pub fn new(
        ctx: &'a Arc<ServerContext>,
        session: &'a SessionState,
        outbound: &'a Sender<ServerEvent>,
        conversation_id: Uuid,
        triggering_message_rowid: Option<i64>,
    ) -> Self {
        Self {
            ctx,
            session,
            outbound,
            conversation_id,
            triggering_message_rowid,
        }
    }

    pub async fn prepare_for_agent<F, Fut>(
        &self,
        mut llm_messages: Vec<LlmMessage>,
        resolved: &ResolvedProfile,
        options: RunAgentOptions,
        reload_messages: F,
    ) -> Result<Vec<LlmMessage>>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Result<Vec<LlmMessage>>>,
    {
        llm_messages = ContextService::inject_prompts(
            llm_messages,
            &self.ctx.prompt_manager,
            resolved.profile(),
        )?;

        if options.auto_summarize {
            llm_messages = self
                .maybe_summarize(llm_messages, resolved, &reload_messages)
                .await?;
        }

        self.inject_memory(&mut llm_messages).await?;

        let mut final_messages = self.enforce_token_budget(llm_messages, resolved);
        self.inject_time_context(&mut final_messages).await;
        if options.voice_mode {
            crate::services::voice_mode::apply_voice_mode(&mut final_messages);
        }
        if let Some(heard) = options.interrupted_reply.as_deref() {
            crate::services::voice_mode::apply_interruption_note(&mut final_messages, heard);
        }
        Ok(final_messages)
    }

    /// Inject an ephemeral "time since last message" system block before the current
    /// user turn. Runs *after* `enforce_token_budget` so `SmartContextManager`'s
    /// system-message hoisting cannot relocate it. Never persisted.
    async fn inject_time_context(&self, messages: &mut Vec<LlmMessage>) {
        let cfg = &self.ctx.config.time_awareness;
        if !cfg.enabled {
            return;
        }

        let last_at = {
            let storage = self.ctx.storage.clone();
            match storage.get_last_message_created_at(
                &self.conversation_id.to_string(),
                self.triggering_message_rowid,
            ) {
                Ok(ts) => ts,
                Err(e) => {
                    tracing::warn!(error = %e, "Time awareness: failed to read last message timestamp");
                    return;
                }
            }
        };

        let last_at = last_at.and_then(|ts| chrono::DateTime::from_timestamp(ts, 0));
        let now = chrono::Utc::now();
        if let Some(body) = crate::services::time_awareness::build_time_context(last_at, now, cfg) {
            // With a fresh triggering turn, place before that user turn; otherwise append.
            let at_end = self.triggering_message_rowid.is_none();
            crate::services::time_awareness::insert_time_context(messages, body, at_end);
        }
    }

    async fn maybe_summarize<F, Fut>(
        &self,
        llm_messages: Vec<LlmMessage>,
        resolved: &ResolvedProfile,
        reload_messages: &F,
    ) -> Result<Vec<LlmMessage>>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Result<Vec<LlmMessage>>>,
    {
        let preset = resolved.preset();
        let token_counter = TokenCounter::new(preset);
        let total_tokens = count_tokens(&llm_messages, &token_counter);
        let summarize_threshold =
            token_counter.get_summarize_threshold_tokens(preset, resolved.profile());
        let will_summarize = total_tokens > summarize_threshold;

        if will_summarize {
            self.ctx
                .subscriptions
                .broadcast(
                    self.conversation_id,
                    ServerEvent::Info {
                        message: "Summarizing conversation…".into(),
                    },
                )
                .await;
        }

        let storage = self.ctx.storage.clone();
        let llm_client = self.session.llm_client.clone();

        if let Err(e) = ContextService::check_and_trigger_summarization(
            &llm_messages,
            self.conversation_id,
            storage,
            &llm_client,
            resolved,
            &self.ctx.config.conversation_compact,
        )
        .await
        {
            tracing::warn!(error = %e, "Failed to check/trigger summarization, continuing anyway");
        } else if will_summarize {
            self.ctx
                .subscriptions
                .broadcast(
                    self.conversation_id,
                    ServerEvent::Info {
                        message: "Conversation summarized.".into(),
                    },
                )
                .await;
        }

        let mut llm_messages = reload_messages().await?;
        llm_messages = ContextService::inject_prompts(
            llm_messages,
            &self.ctx.prompt_manager,
            resolved.profile(),
        )?;
        Ok(llm_messages)
    }

    async fn inject_memory(&self, llm_messages: &mut Vec<LlmMessage>) -> Result<()> {
        let resolved = self.session.active_resolved(&self.ctx.config)?;
        let preset = resolved.preset();
        let token_counter = TokenCounter::new(preset);
        let outcome = crate::services::memory_rag::inject_memory_block(
            self.ctx.storage.clone(),
            self.ctx.embedding_provider.as_deref(),
            &self.ctx.config.embedding,
            &token_counter,
            llm_messages,
        )
        .await;
        if let Some(outcome) = outcome {
            let storage_guard = self.ctx.storage.clone();
            let message_rowid = if let Some(rowid) = self.triggering_message_rowid {
                rowid
            } else {
                match storage_guard.get_latest_user_message_id(&self.conversation_id.to_string()) {
                    Ok(Some(id)) => id,
                    Ok(None) => {
                        tracing::warn!("Memory RAG: no user message to attribute recalls to");
                        return Ok(());
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "Failed to resolve user message for memory recalls");
                        return Ok(());
                    }
                }
            };
            match crate::server::handlers::record_and_build_memories_recalled_event(
                &storage_guard,
                &self.conversation_id.to_string(),
                message_rowid,
                &outcome,
            ) {
                Ok(event) => {
                    if let Err(e) = self.outbound.try_send(event) {
                        tracing::debug!(error = %e, "Dropping memories-recalled event (outbound full/closed)");
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "Failed to record memory recalls");
                }
            }
        }
        Ok(())
    }

    pub fn enforce_token_budget(
        &self,
        llm_messages: Vec<LlmMessage>,
        resolved: &ResolvedProfile,
    ) -> Vec<LlmMessage> {
        let preset = resolved.preset();
        let token_counter = TokenCounter::new(preset);
        let context_limit = token_counter.get_context_limit(preset);
        let safe_limit = token_counter.get_safe_context_limit(preset);
        let hard_limit = token_counter.get_context_limit(preset);

        let total_tokens = count_tokens(&llm_messages, &token_counter);
        let usage_percent = (total_tokens as f32 / context_limit as f32 * 100.0) as u32;
        tracing::info!(
            "Context usage after summarization: {} tokens / {} limit ({}%)",
            total_tokens,
            context_limit,
            usage_percent
        );

        // Contiguous boundary compaction: keep a head and a token-budgeted tail,
        // never an importance-sorted subset. Replaces the old select_context.
        let mut agent_messages = if total_tokens > safe_limit {
            tracing::info!(
                total_tokens,
                safe_limit,
                "Context exceeds safe limit, applying boundary compaction"
            );
            let before = total_tokens;
            let selected = BoundaryCompactor::select(
                llm_messages,
                &token_counter,
                &self.ctx.config.conversation_compact,
                context_limit,
            );
            let after = count_tokens(&selected, &token_counter);
            let _ = self.outbound.try_send(ServerEvent::Info {
                message: format!(
                    "Context compacted: {} -> {} tokens ({} messages)",
                    before,
                    after,
                    selected.len()
                ),
            });
            selected
        } else {
            llm_messages
        };

        // Last-resort emergency fallback: if still over the hard limit, keep the
        // system block plus the newest messages that fit.
        let final_tokens = count_tokens(&agent_messages, &token_counter);
        if final_tokens > hard_limit {
            tracing::error!(
                total_tokens = final_tokens,
                context_limit = hard_limit,
                "FATAL: After compaction, still over limit (this should not happen)"
            );
            let system_count = agent_messages
                .iter()
                .take_while(|m| matches!(m.role, Role::System))
                .count();
            let mut emergency_messages: Vec<LlmMessage> = agent_messages[..system_count].to_vec();
            let mut emergency_tokens = count_tokens(&emergency_messages, &token_counter);

            for msg in agent_messages.iter().skip(system_count).rev() {
                let msg_tokens = token_counter.count_message_tokens(msg);
                if emergency_tokens + msg_tokens <= hard_limit {
                    emergency_messages.push(msg.clone());
                    emergency_tokens += msg_tokens;
                } else {
                    break;
                }
            }

            // Never lose the user's message, even when it alone is too long.
            if emergency_messages.len() == system_count
                && let Some(last) = agent_messages.iter().rfind(|m| m.role == Role::User)
            {
                let room = safe_limit.saturating_sub(emergency_tokens);
                emergency_messages.push(crate::llm::attachments::squeeze(last, &token_counter, room));
            }
            // Collected newest first.
            emergency_messages[system_count..].reverse();
            agent_messages = emergency_messages;
            tracing::warn!(
                message_count = agent_messages.len(),
                "Emergency fallback: Reduced messages"
            );
        }

        agent_messages
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::Message as LlmMessage;

    #[test]
    fn count_tokens_non_empty_for_user_message() {
        let preset = crate::config::ModelPreset::default();
        let counter = TokenCounter::new(&preset);
        let msgs = vec![LlmMessage::new(Role::User, "hello".into())];
        assert!(count_tokens(&msgs, &counter) > 0);
    }
}
