//! LunaAI `LlmClient` adapter over the vendored IronClaw subscription
//! providers (see `subscription_llm/` and its `VENDORED.md`).
//!
//! Backends handled here:
//! - `claude_pro`   — Claude Pro/Max subscription (auto-renewed from the Claude
//!   Code login on this host) or an Anthropic API key in the preset `api_key`
//! - `chatgpt_plus` — ChatGPT Plus/Pro; reuses the Codex CLI login when
//!   present, otherwise runs IronClaw's own OAuth sign-in
//! - `google_ai_pro`— Google AI Pro/Ultra via the Gemini CLI Cloud Code backend
//!
//! The provider is constructed lazily on the first message because sign-in may
//! open a browser; `build_llm_client` itself stays synchronous. A credential
//! that goes stale mid-session drops the cached provider, so the next message
//! picks up a fresh vendor login without restarting the server.

use super::{
    Result, LlmError, ToolDefinition, Message, ChatStreamEvent, LlmClient, ChatResponse, ToolCall,
};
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
    /// `build_llm_client`. `None` means not attempted yet — also how we drop a
    /// provider whose credential went stale, so the next call re-reads the
    /// vendor store (no restart needed after `claude login`).
    provider: Arc<tokio::sync::Mutex<Option<Arc<dyn sub::provider::LlmProvider>>>>,
}

impl SubscriptionClient {
    pub fn new(kind: SubscriptionBackend, preset: ModelPreset) -> Self {
        Self {
            kind,
            preset,
            provider: Arc::new(tokio::sync::Mutex::new(None)),
        }
    }

    /// Temperature to send, or `None` where the model would reject it.
    fn temperature(&self, requested: Option<f32>) -> Option<f32> {
        requested.or(self.preset.temperature).filter(|_| {
            self.kind != SubscriptionBackend::ClaudePro
                || super::anthropic::accepts_temperature(&self.preset.model)
        })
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

    /// Forget the cached provider so the next call resolves credentials again.
    async fn invalidate_provider(&self) {
        let mut guard = self.provider.lock().await;
        if guard.take().is_some() {
            tracing::info!(
                backend = self.kind.as_str(),
                "Dropped cached subscription provider after a credential error; the next call re-reads the vendor login"
            );
        }
    }

    async fn construct(&self) -> Result<Arc<dyn sub::provider::LlmProvider>, LlmError> {
        let timeout_secs = 120u64;
        match self.kind {
            SubscriptionBackend::ClaudePro => {
                // Credential precedence lives in the vendored factory: preset
                // `api_key` (Anthropic API key *or* `claude setup-token`
                // output) → `ANTHROPIC_OAUTH_TOKEN` → the Claude Code login on
                // this host (auto-renewing) → `ANTHROPIC_API_KEY` → the key in
                // Claude Code's `settings.json`.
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
        // The adapters differ in how they read `content_parts`: ChatGPT uses
        // them instead of `content`, Claude and Gemini take only images from
        // them. So text goes into `content`, and with images also first in line.
        let (text, images) = super::attachments::flatten(msg.content, m.attachments);
        if !images.is_empty() {
            msg.content_parts.push(ContentPart::Text { text: text.clone() });
            msg.content_parts.extend(images.iter().map(|image| ContentPart::ImageUrl {
                image_url: sub::provider::ImageUrl { url: image.data_url(), detail: None },
            }));
        }
        msg.content = text;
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
        request.temperature = self.temperature(temperature);
        request.max_tokens = max_tokens.or(self.preset.max_tokens);

        let response = match provider.complete_with_tools(request).await {
            Ok(response) => response,
            Err(error) => {
                if needs_credential_rebuild(&error) {
                    self.invalidate_provider().await;
                }
                return Err(map_provider_error(self.kind, error));
            }
        };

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
        request.temperature = self.temperature(temperature);
        request.max_tokens = max_tokens.or(self.preset.max_tokens);

        let (tx, rx) = mpsc::unbounded_channel();
        let sink = Arc::new(SinkBridge { tx: tx.clone() });
        let kind = self.kind;
        let provider_slot = Arc::clone(&self.provider);
        // Real token streaming: deltas flow through `SinkBridge` while the
        // provider call is in flight; tool calls / reasoning arrive once the
        // final response lands. The task owns the last `tx` clone, so ending
        // the task (any path) closes the stream.
        tokio::spawn(async move {
            let outcome = provider.complete_with_tools_streaming(request, sink).await;
            let response = match outcome {
                Ok(r) => r,
                Err(e) => {
                    // Drop the cached provider on a credential error so the
                    // next turn re-reads the vendor login (see `invalidate_provider`).
                    if needs_credential_rebuild(&e) {
                        let mut guard = provider_slot.lock().await;
                        if guard.take().is_some() {
                            tracing::info!(
                                backend = kind.as_str(),
                                "Dropped cached subscription provider after a credential error; the next call re-reads the vendor login"
                            );
                        }
                    }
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

/// Errors that mean "the credential we cached is no longer the one the vendor
/// store has", i.e. worth resolving the provider from scratch on the next call.
/// A missing login (`AuthFailed`) is excluded: rebuilding would fail the same
/// way, so that one stays a plain configuration error.
fn needs_credential_rebuild(error: &sub::error::LlmError) -> bool {
    matches!(
        error,
        sub::error::LlmError::SessionExpired { .. }
            | sub::error::LlmError::SessionRenewalFailed { .. }
    )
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
            "{backend} ({provider}): no usable credential found — sign in with the vendor CLI (claude / codex / gemini), or set the preset api_key to an Anthropic API key or a `claude setup-token` value"
        )),
        // The credential was there and went stale; the provider is rebuilt and
        // the turn retried, and a re-login on the host heals it in place.
        E::SessionExpired { provider } => LlmError::CredentialRenewal {
            retry_after: Some(Duration::from_secs(2)),
            message: format!(
                "{backend} ({provider}): sign-in expired and could not be renewed — run `claude login` (or the vendor CLI) on this host"
            ),
        },
        E::SessionRenewalFailed { provider, reason } => LlmError::CredentialRenewal {
            retry_after: Some(Duration::from_secs(2)),
            message: format!("{backend} ({provider}): token renewal failed — {reason}"),
        },
        other => LlmError::Api(format!("{backend}: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::{build_llm_client, Attachment, Role};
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
        use crate::llm::Role as LunaRole;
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

    /// The vendored adapters read either `content` or `content_parts`, so the
    /// question and the files must survive both ways.
    #[test]
    fn attachments_reach_every_login() {
        use sub::provider::ContentPart;
        let attachment = |mime: &str, content: Option<&str>, description: Option<&str>| Attachment {
            file_path: "/up/u1.png".into(),
            file_name: "cat.png".into(),
            mime_type: mime.into(),
            content: content.map(Into::into),
            description: description.map(Into::into),
            ..Attachment::default()
        };
        let convert = |a| {
            SubscriptionClient::convert_message(Message::new_with_attachments(Role::User, "look".into(), vec![a]))
        };
        for (a, expected) in [
            (attachment("image/png", None, Some("a tabby")), "a tabby"),
            (attachment("text/plain", Some("the text"), None), "the text"),
        ] {
            let m = convert(a);
            assert!(m.content.starts_with("look") && m.content.contains(expected), "{}", m.content);
            assert!(m.content_parts.is_empty());
        }
        let m = convert(attachment("image/png", Some("QUJD"), None));
        assert!(m.content.starts_with("look") && !m.content.contains("QUJD"));
        match &m.content_parts[..] {
            [ContentPart::Text { text }, ContentPart::ImageUrl { image_url }] => {
                assert_eq!(*text, m.content);
                assert_eq!(image_url.url, "data:image/png;base64,QUJD");
            }
            other => panic!("unexpected parts {other:?}"),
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
            "a missing login must stay a terminal Config error"
        );
        assert!(auth.transient_retry_after().is_none());
        assert!(
            auth.to_string().contains("claude_pro"),
            "backend should appear in the message: {auth}"
        );
        assert!(
            auth.to_string().contains("setup-token"),
            "the message must name a way out: {auth}"
        );
    }

    /// A stale token is recoverable: it retries, and the cached provider is
    /// dropped so the next call re-reads the vendor login (no restart).
    #[test]
    fn expired_and_renewal_failures_are_transient_and_rebuild_the_provider() {
        for error in [
            sub::error::LlmError::SessionExpired {
                provider: "anthropic_oauth".into(),
            },
            sub::error::LlmError::SessionRenewalFailed {
                provider: "anthropic_oauth".into(),
                reason: "the API still answered 401 after the token was renewed".into(),
            },
        ] {
            assert!(needs_credential_rebuild(&error), "provider must be rebuilt");
            let mapped = map_provider_error(SubscriptionBackend::ClaudePro, error);
            assert!(
                matches!(mapped, LlmError::CredentialRenewal { .. }),
                "expected a renewal-class error, got {mapped:?}"
            );
            assert_eq!(
                mapped.transient_retry_after(),
                Some(Some(Duration::from_secs(2))),
                "must be retried by the agentic loop: {mapped}"
            );
            assert!(mapped.to_string().contains("claude_pro"), "{mapped}");
        }
    }

    #[test]
    fn a_missing_login_does_not_rebuild_the_provider() {
        // Rebuilding would read the same empty store; keep it a config error.
        assert!(!needs_credential_rebuild(
            &sub::error::LlmError::AuthFailed {
                provider: "anthropic_oauth".into(),
            }
        ));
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
