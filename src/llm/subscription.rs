//! LunaAI `LlmClient` adapter over the vendored IronClaw subscription
//! providers (see `subscription_llm/` and its `VENDORED.md`).
//!
//! Backends handled here:
//! - `claude_pro`   — Claude Pro/Max via `claude login` OAuth
//! - `chatgpt_plus` — ChatGPT Plus/Pro; reuses the Codex CLI login when
//!   present, otherwise runs IronClaw's own OAuth sign-in
//! - `google_ai_pro`— Google AI Pro/Ultra via the Gemini CLI Cloud Code backend
//!
//! The provider is constructed lazily on the first message because sign-in may
//! open a browser; `build_llm_client` itself stays synchronous.

use super::*;
use crate::config::ModelPreset;
use async_trait::async_trait;
use futures::Stream;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use subscription_llm as sub;
use tokio::sync::mpsc;
use tokio_stream::wrappers::UnboundedReceiverStream;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubscriptionBackend {
    ClaudePro,
    ChatGptPlus,
    GoogleAiPro,
}

impl SubscriptionBackend {
    pub fn from_backend(s: &str) -> Option<Self> {
        match s {
            "claude_pro" => Some(Self::ClaudePro),
            "chatgpt_plus" => Some(Self::ChatGptPlus),
            "google_ai_pro" => Some(Self::GoogleAiPro),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ClaudePro => "claude_pro",
            Self::ChatGptPlus => "chatgpt_plus",
            Self::GoogleAiPro => "google_ai_pro",
        }
    }
}

pub struct SubscriptionClient {
    kind: SubscriptionBackend,
    preset: ModelPreset,
    /// Built on first use: OAuth sign-in (browser flow) must not happen in
    /// `build_llm_client`. `None` means not attempted yet.
    provider: tokio::sync::Mutex<Option<Arc<dyn sub::provider::LlmProvider>>>,
}

impl SubscriptionClient {
    pub fn new(kind: SubscriptionBackend, preset: ModelPreset) -> Self {
        Self {
            kind,
            preset,
            provider: tokio::sync::Mutex::new(None),
        }
    }

    async fn ensure_provider(&self) -> Result<Arc<dyn sub::provider::LlmProvider>, LlmError> {
        let mut guard = self.provider.lock().await;
        if let Some(provider) = guard.as_ref() {
            return Ok(Arc::clone(provider));
        }
        let provider = self.construct().await?;
        tracing::info!(
            backend = self.kind.as_str(),
            model = %self.preset.model,
            "subscription LLM provider ready"
        );
        *guard = Some(Arc::clone(&provider));
        Ok(provider)
    }

    async fn construct(&self) -> Result<Arc<dyn sub::provider::LlmProvider>, LlmError> {
        let timeout_secs = 120u64;
        match self.kind {
            SubscriptionBackend::ClaudePro => {
                // Preset api_key holds a `claude setup-token` value when the
                // wizard/user supplied one; otherwise the env var / Claude
                // Code credential store are consulted.
                let override_token =
                    (!self.preset.api_key.is_empty()).then_some(self.preset.api_key.as_str());
                sub::factory::create_claude_oauth_provider(
                    &self.preset.model,
                    Default::default(),
                    override_token,
                )
                .map_err(|e| map_provider_error(self.kind, e))
            }
            SubscriptionBackend::ChatGptPlus => {
                // Prefer the Codex CLI's existing login (`~/.codex/auth.json`)
                // so no second sign-in is needed; fall back to our own OAuth
                // session flow (credentials cached under the IronClaw base dir).
                if sub::factory::codex_cli_login_available() {
                    sub::factory::create_chatgpt_subscription_provider(
                        &self.preset.model,
                        timeout_secs,
                    )
                    .map_err(|e| map_provider_error(self.kind, e))
                } else {
                    let mut config = sub::config::OpenAiCodexConfig::default();
                    if !self.preset.model.is_empty() {
                        config.model = self.preset.model.clone();
                    }
                    sub::factory::create_openai_codex_provider(config, timeout_secs)
                        .await
                        .map_err(|e| map_provider_error(self.kind, e))
                }
            }
            SubscriptionBackend::GoogleAiPro => {
                let model = (!self.preset.model.is_empty()).then(|| self.preset.model.clone());
                let config = sub::config::GeminiOauthConfig::build(model, None);
                sub::factory::create_google_ai_pro_provider(config)
                    .map_err(|e| map_provider_error(self.kind, e))
            }
        }
    }

    fn convert_tools(tools: Vec<ToolDefinition>) -> Vec<sub::provider::ToolDefinition> {
        tools
            .into_iter()
            .map(|t| sub::provider::ToolDefinition {
                name: t.name,
                description: t.description,
                parameters: t.parameters,
            })
            .collect()
    }

    fn convert_messages(messages: Vec<Message>) -> Vec<sub::provider::ChatMessage> {
        messages.into_iter().map(Self::convert_message).collect()
    }

    fn convert_message(m: Message) -> sub::provider::ChatMessage {
        use sub::provider::{ChatMessage, ContentPart};
        // `m.role` is LunaAI's `super::Role`; the vendor `ChatMessage::role` is
        // `sub::provider::Role`. Keep them explicit to avoid shadowing.
        let mut msg = match m.role {
            super::Role::System => ChatMessage::system(m.content),
            super::Role::User => ChatMessage::user(m.content),
            super::Role::Assistant => ChatMessage::assistant(m.content),
            super::Role::Tool => {
                let mut tool_msg = ChatMessage::user(String::new());
                tool_msg.role = sub::provider::Role::Tool;
                tool_msg.content = m.content;
                tool_msg
            }
        };
        // LunaAI roles map 1:1; `HostReminder` has no LunaAI counterpart.
        msg.tool_call_id = m.tool_call_id;
        msg.reasoning = m.reasoning_content;
        msg.tool_calls = m.tool_calls.map(|calls| {
            calls
                .into_iter()
                .map(|c| sub::provider::ToolCall {
                    id: c.id,
                    name: c.name,
                    arguments: c.parameters,
                    ..Default::default()
                })
                .collect()
        });
        // Attachments: mirror `anthropic.rs` — the vision service pre-describes
        // images, text files carry `content`; both travel as extra text parts.
        if let Some(attachments) = m.attachments {
            for attachment in attachments {
                if let Some(description) = &attachment.description {
                    msg.content_parts.push(ContentPart::Text {
                        text: format!("[Image: {}]\n{}", attachment.file_name, description),
                    });
                } else if let Some(text) = &attachment.content {
                    msg.content_parts.push(ContentPart::Text {
                        text: format!("[File: {}]\n{}", attachment.file_name, text),
                    });
                }
            }
        }
        msg
    }
}

/// Bridges the vendored callback sink into LunaAI's `Stream` contract.
struct SinkBridge {
    tx: mpsc::UnboundedSender<Result<ChatStreamEvent, LlmError>>,
}

#[async_trait]
impl sub::provider::CompletionStreamSink for SinkBridge {
    async fn text_delta(&self, delta: String) {
        if !delta.is_empty() {
            let _ = self.tx.send(Ok(ChatStreamEvent::Content(delta)));
        }
    }
}

#[async_trait]
impl LlmClient for SubscriptionClient {
    async fn send_message_with_tools(
        &self,
        messages: Vec<Message>,
        available_tools: Vec<ToolDefinition>,
        temperature: Option<f32>,
        max_tokens: Option<u32>,
    ) -> Result<ChatResponse, LlmError> {
        let provider = self.ensure_provider().await?;
        let mut request = sub::provider::ToolCompletionRequest::new(
            Self::convert_messages(messages),
            Self::convert_tools(available_tools),
        );
        request.temperature = temperature.or(self.preset.temperature);
        request.max_tokens = max_tokens.or(self.preset.max_tokens);

        let response = provider
            .complete_with_tools(request)
            .await
            .map_err(|e| map_provider_error(self.kind, e))?;

        Ok(ChatResponse {
            content: response.content.unwrap_or_default(),
            tool_calls: response
                .tool_calls
                .into_iter()
                .map(|c| ToolCall {
                    id: c.id,
                    name: c.name,
                    parameters: c.arguments,
                })
                .collect(),
            reasoning_content: response.reasoning,
        })
    }

    async fn send_message_stream_with_tools(
        &self,
        messages: Vec<Message>,
        available_tools: Vec<ToolDefinition>,
        temperature: Option<f32>,
        max_tokens: Option<u32>,
    ) -> Result<Pin<Box<dyn Stream<Item = Result<ChatStreamEvent, LlmError>> + Send>>, LlmError>
    {
        let provider = self.ensure_provider().await?;
        let mut request = sub::provider::ToolCompletionRequest::new(
            Self::convert_messages(messages),
            Self::convert_tools(available_tools),
        );
        request.temperature = temperature.or(self.preset.temperature);
        request.max_tokens = max_tokens.or(self.preset.max_tokens);

        let (tx, rx) = mpsc::unbounded_channel();
        let sink = Arc::new(SinkBridge { tx: tx.clone() });
        let kind = self.kind;
        // Real token streaming: deltas flow through `SinkBridge` while the
        // provider call is in flight; tool calls / reasoning arrive once the
        // final response lands. The task owns the last `tx` clone, so ending
        // the task (any path) closes the stream.
        tokio::spawn(async move {
            let outcome = provider.complete_with_tools_streaming(request, sink).await;
            let response = match outcome {
                Ok(r) => r,
                Err(e) => {
                    let _ = tx.send(Err(map_provider_error(kind, e)));
                    return;
                }
            };
            if let Some(reasoning) = response.reasoning {
                let _ = tx.send(Ok(ChatStreamEvent::Reasoning(reasoning)));
            }
            for call in response.tool_calls {
                let _ = tx.send(Ok(ChatStreamEvent::ToolCall(ToolCall {
                    id: call.id,
                    name: call.name,
                    parameters: call.arguments,
                })));
            }
        });

        Ok(Box::pin(UnboundedReceiverStream::new(rx)))
    }
}

/// Map the vendored error taxonomy onto LunaAI's transient/terminal split so
/// the agentic loop's backoff logic keeps working.
fn map_provider_error(kind: SubscriptionBackend, error: sub::error::LlmError) -> LlmError {
    use sub::error::LlmError as E;
    let backend = kind.as_str();
    match error {
        E::RateLimited { retry_after, .. } => LlmError::RateLimited {
            retry_after: retry_after.or(Some(Duration::from_secs(5))),
            message: format!("{backend}: provider rate limited (subscription quota window)"),
        },
        E::QuotaExceeded { provider, .. } => LlmError::RateLimited {
            retry_after: Some(Duration::from_secs(30)),
            message: format!("{backend} ({provider}): subscription quota exhausted"),
        },
        E::BadGateway {
            status,
            retry_after,
            ..
        } => LlmError::ServerBusy {
            status,
            retry_after,
            message: format!("{backend}: provider unavailable"),
        },
        E::StreamInterrupted { reason, .. } => LlmError::StreamTruncated {
            bytes_read: 0,
            last_event_age_ms: 0,
            reason,
        },
        E::ContextLengthExceeded { used, limit } => LlmError::Api(format!(
            "context length exceeded: {used} tokens used, limit {limit}"
        )),
        E::AuthFailed { provider } => LlmError::Config(format!(
            "{backend} ({provider}): no subscription login found — sign in with the vendor CLI (claude / codex / gemini) or restart to trigger OAuth"
        )),
        E::SessionExpired { provider } | E::SessionRenewalFailed { provider, .. } => {
            LlmError::Config(format!(
                "{backend} ({provider}): sign-in expired, please re-authenticate"
            ))
        }
        other => LlmError::Api(format!("{backend}: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use subscription_llm::provider::Role as ProviderRole;

    fn preset(model: &str) -> ModelPreset {
        serde_json::from_value(serde_json::json!({
            "backend": "claude_pro",
            "model": model,
            "endpoint": "",
            "api_key": ""
        }))
        .expect("minimal preset")
    }

    #[test]
    fn backend_round_trips_through_factory_strings() {
        for b in [
            SubscriptionBackend::ClaudePro,
            SubscriptionBackend::ChatGptPlus,
            SubscriptionBackend::GoogleAiPro,
        ] {
            assert_eq!(SubscriptionBackend::from_backend(b.as_str()), Some(b));
        }
        assert_eq!(SubscriptionBackend::from_backend("openai"), None);
    }

    #[test]
    fn converts_roles_one_to_one() {
        use super::Role as LunaRole;
        let cases = [
            (LunaRole::System, ProviderRole::System),
            (LunaRole::User, ProviderRole::User),
            (LunaRole::Assistant, ProviderRole::Assistant),
            (LunaRole::Tool, ProviderRole::Tool),
        ];
        for (input, expected) in cases {
            let msg = Message::new(input, "hi".into());
            assert_eq!(
                SubscriptionClient::convert_message(msg).role,
                expected,
                "role mapping mismatch"
            );
        }
    }

    #[test]
    fn carries_tool_calls_and_reasoning_across() {
        let mut msg = Message::new_with_tool_calls(
            Role::Assistant,
            "calling".into(),
            vec![ToolCall {
                id: "call_1".into(),
                name: "shell".into(),
                parameters: serde_json::json!({"command": "ls"}),
            }],
        );
        msg.reasoning_content = Some("thinking...".into());
        let converted = SubscriptionClient::convert_message(msg);
        let calls = converted.tool_calls.expect("tool calls preserved");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "call_1");
        assert_eq!(calls[0].arguments["command"], "ls");
        assert_eq!(converted.reasoning.as_deref(), Some("thinking..."));
    }

    #[test]
    fn attachment_descriptions_become_text_parts() {
        let msg = Message::new_with_attachments(
            Role::User,
            "look".into(),
            vec![Attachment {
                file_path: "/tmp/cat.png".into(),
                file_name: "cat.png".into(),
                mime_type: "image/png".into(),
                file_size: 10,
                content: None,
                description: Some("a cat".into()),
            }],
        );
        let converted = SubscriptionClient::convert_message(msg);
        assert_eq!(converted.content_parts.len(), 1);
        match &converted.content_parts[0] {
            sub::provider::ContentPart::Text { text } => {
                assert!(text.contains("[Image: cat.png]"));
                assert!(text.contains("a cat"));
            }
            other => panic!("expected text part, got {other:?}"),
        }
    }

    #[test]
    fn rate_limit_and_auth_map_to_transient_and_terminal() {
        let rate = map_provider_error(
            SubscriptionBackend::ChatGptPlus,
            sub::error::LlmError::RateLimited {
                provider: "codex_chatgpt".into(),
                retry_after: Some(Duration::from_secs(9)),
            },
        );
        assert!(rate.transient_retry_after() == Some(Some(Duration::from_secs(9))));

        let auth = map_provider_error(
            SubscriptionBackend::ClaudePro,
            sub::error::LlmError::AuthFailed {
                provider: "anthropic_oauth".into(),
            },
        );
        assert!(
            matches!(auth, LlmError::Config(_)),
            "auth failure must be terminal Config error"
        );
        assert!(auth.transient_retry_after().is_none());
        assert!(
            auth.to_string().contains("claude_pro"),
            "backend should appear in the message: {auth}"
        );
    }

    #[test]
    fn preset_constructs_for_each_subscription_backend() {
        for backend in ["claude_pro", "chatgpt_plus", "google_ai_pro"] {
            let mut p = preset("m");
            p.backend = backend.into();
            // Building the client must not attempt any network/OAuth work.
            let client = build_llm_client(&p);
            let _ = client;
        }
    }
}
