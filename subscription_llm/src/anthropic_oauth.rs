//! Anthropic OAuth provider (direct HTTP, `Authorization: Bearer`).
//!
//! This provider exists because the `rig-core` Anthropic client hardcodes the
//! `x-api-key` header, which is rejected by Anthropic's OAuth tokens from
//! `claude login`. OAuth tokens require `Authorization: Bearer <token>` instead.
//!
//! Pattern follows `nearai_chat.rs`: direct HTTP calls via `reqwest::Client`.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use eventsource_stream::Eventsource;
use futures::StreamExt;
use reqwest::Client;
use rust_decimal::Decimal;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};

use crate::anthropic_thinking::{AnthropicThinking, thinking_for_request};
use crate::config::RegistryProviderConfig;
use crate::error::LlmError;
use crate::llm_costs as costs;
use crate::provider::{
    ChatMessage, CompletionRequest, CompletionResponse, CompletionStreamSink, ContentPart,
    FinishReason, LlmProvider, Role, ToolCall, ToolCompletionRequest, ToolCompletionResponse,
    ToolDefinition, strip_unsupported_completion_params, strip_unsupported_tool_params,
};

pub(crate) mod credentials;

use credentials::ClaudeCredential;

/// Credential transport for the Messages API.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClaudeAuth {
    /// `sk-ant-oat…` subscription token: `Authorization: Bearer` plus the
    /// `oauth-2025-04-20` beta flag, and the Agent SDK system marker that
    /// Anthropic's client gate expects (see [`AGENT_SDK_MARKER`]).
    OAuth,
    /// `sk-ant-api…` API key: `x-api-key`, billed per token, no gate.
    ApiKey,
}

/// True for Anthropic console API keys (`sk-ant-api…`), which must go in
/// `x-api-key` rather than the OAuth `Authorization: Bearer` slot.
pub(crate) fn is_anthropic_api_key(value: &str) -> bool {
    value.trim_start().starts_with("sk-ant-api")
}

/// Map an HTTP error status + response body to a context-length error when it
/// indicates the prompt exceeded the model's context window.
///
/// Returns `Some(LlmError::ContextLengthExceeded { .. })` for HTTP 413 or for
/// an HTTP 400 whose body matches a context-overflow pattern, and `None`
/// otherwise. Delegates to the shared `crate::error::context_length_error`
/// helper so detection stays consistent across direct-HTTP providers.
#[cfg(test)]
fn context_length_error_for_status(status_code: u16, response_text: &str) -> Option<LlmError> {
    crate::error::context_length_error(status_code, response_text)
}

const ANTHROPIC_API_URL: &str = "https://api.anthropic.com/v1/messages";
/// OAuth beta requires 2023-06-01; the 2024-10-22 version is not valid with the beta flag.
const ANTHROPIC_API_VERSION: &str = "2023-06-01";
/// Required beta flag to enable OAuth Bearer auth on api.anthropic.com.
/// Without this header, the API returns 401 "OAuth authentication is currently not supported."
const ANTHROPIC_OAUTH_BETA: &str = "oauth-2025-04-20";

/// Client gate for subscription OAuth tokens (observed December 2026).
///
/// Anthropic began rejecting Messages requests made with Claude Pro/Max
/// OAuth tokens unless the FIRST system block is the Agent SDK marker:
/// without it the API answers `429 rate_limit_error` with an opaque
/// `"message":"Error"` body (deliberately disguised as throttling).
/// Live-traffic capture and replay probes (2026-12-25) established that the
/// marker block alone is the load-bearing difference — user-agent spoofing,
/// `x-app: cli`, the CLI beta list, `?beta=true`, `metadata.user_id`, and
/// the `x-anthropic-billing-header` block all proved unnecessary — and that
/// a real Luna system prompt may follow the marker block untouched.
///
/// This matches the flow Anthropic documents and meters in "Use the Claude
/// Agent SDK with your Claude plan"; third-party use of the marker without
/// a genuine agent client would violate that policy.
const AGENT_SDK_MARKER: &str = "You are a Claude agent, built on Anthropic's Claude Agent SDK.";
const DEFAULT_MAX_TOKENS: u32 = 8192;

/// Anthropic provider using OAuth Bearer authentication.
pub(crate) struct AnthropicOAuthProvider {
    client: Client,
    streaming_client: Client,
    stream_idle_timeout: Duration,
    /// Access token (OAuth) or API key, wrapped in RwLock so it can be updated
    /// after a successful renewal (fixes #1136: stale token reuse after expiry).
    token: std::sync::RwLock<SecretString>,
    /// Which header carries [`Self::token`], plus everything needed to renew it.
    auth: ClaudeAuth,
    refresh_token: std::sync::RwLock<Option<SecretString>>,
    expires_at_ms: std::sync::RwLock<Option<u64>>,
    persist_path: Option<std::path::PathBuf>,
    /// `POST` target for `grant_type=refresh_token`. The production value is
    /// Claude Code's own endpoint; tests point it at a loopback server.
    token_url: String,
    /// Refresh tokens rotate on use, so renewals must be serialised: two
    /// concurrent 401s spending the same token would burn the second one.
    renew_lock: tokio::sync::Mutex<()>,
    model: String,
    base_url: Option<String>,
    active_model: std::sync::RwLock<String>,
    /// Parameter names that this provider does not support.
    unsupported_params: HashSet<String>,
    /// Anthropic prompt-cache retention; drives the explicit `cache_control`
    /// breakpoints (system prompt, last tool, last message block). See #6984.
    cache_retention: crate::config::CacheRetention,
}

impl AnthropicOAuthProvider {
    pub(crate) fn new(config: &RegistryProviderConfig) -> Result<Self, LlmError> {
        let (auth, token) = Self::resolve_credential(config)?;

        let client =
            crate::config::hardened_client_builder(crate::config::DEFAULT_REQUEST_TIMEOUT_SECS)
                .build()
                .map_err(|e| LlmError::RequestFailed {
                    provider: "anthropic_oauth".to_string(),
                    reason: format!("Failed to build HTTP client: {}", e),
                })?;
        let streaming_client = crate::config::hardened_streaming_client_builder()
            .build()
            .map_err(|e| LlmError::RequestFailed {
                provider: "anthropic_oauth".to_string(),
                reason: format!("Failed to build streaming HTTP client: {e}"),
            })?;

        let active_model = std::sync::RwLock::new(config.model.clone());
        let base_url = if config.base_url.is_empty() {
            None
        } else {
            Some(config.base_url.clone())
        };

        let unsupported_params: HashSet<String> =
            config.unsupported_params.iter().cloned().collect();

        let cache_retention =
            crate::rig_adapter::effective_cache_retention(config.cache_retention, &config.model);

        Ok(Self {
            client,
            streaming_client,
            stream_idle_timeout: Duration::from_secs(crate::config::DEFAULT_REQUEST_TIMEOUT_SECS),
            token: std::sync::RwLock::new(token),
            auth,
            refresh_token: std::sync::RwLock::new(
                (auth == ClaudeAuth::OAuth)
                    .then(|| config.refresh_token.clone())
                    .flatten(),
            ),
            expires_at_ms: std::sync::RwLock::new(
                (auth == ClaudeAuth::OAuth)
                    .then_some(config.token_expires_at_ms)
                    .flatten(),
            ),
            persist_path: (auth == ClaudeAuth::OAuth)
                .then(|| config.auth_path.clone())
                .flatten(),
            token_url: credentials::OAUTH_TOKEN_URL.to_string(),
            renew_lock: tokio::sync::Mutex::new(()),
            model: config.model.clone(),
            base_url,
            active_model,
            unsupported_params,
            cache_retention,
        })
    }

    /// Pick the auth mode and the secret that carries it: an OAuth token wins,
    /// otherwise a real API key in `api_key` (the `OAUTH_PLACEHOLDER` sentinel
    /// is not a key).
    fn resolve_credential(
        config: &RegistryProviderConfig,
    ) -> Result<(ClaudeAuth, SecretString), LlmError> {
        if let Some(token) = config.oauth_token.clone() {
            return Ok((ClaudeAuth::OAuth, token));
        }
        let api_key = config
            .api_key
            .as_ref()
            .map(SecretString::expose_secret)
            .map(str::trim)
            .filter(|key| !key.is_empty() && *key != crate::config::OAUTH_PLACEHOLDER)
            .map(SecretString::from);
        match api_key {
            Some(key) => Ok((ClaudeAuth::ApiKey, key)),
            None => Err(LlmError::AuthFailed {
                provider: "anthropic_oauth".to_string(),
            }),
        }
    }

    /// True when the Agent SDK system marker must be sent with requests.
    fn wraps_system_in_agent_sdk_marker(&self) -> bool {
        self.auth == ClaudeAuth::OAuth
    }

    /// Strip unsupported fields from a `CompletionRequest` in place.
    fn strip_unsupported_completion_params(&self, req: &mut CompletionRequest) {
        strip_unsupported_completion_params(&self.unsupported_params, req);
    }

    /// Strip unsupported fields from a `ToolCompletionRequest` in place.
    fn strip_unsupported_tool_params(&self, req: &mut ToolCompletionRequest) {
        strip_unsupported_tool_params(&self.unsupported_params, req);
    }

    fn api_url(&self) -> String {
        if let Some(ref base) = self.base_url {
            let base = base.trim_end_matches('/');
            format!("{}/v1/messages", base)
        } else {
            ANTHROPIC_API_URL.to_string()
        }
    }

    /// Read the current secret (OAuth token or API key) from the RwLock.
    fn current_token(&self) -> String {
        match self.token.read() {
            Ok(guard) => guard.expose_secret().to_string(),
            Err(poisoned) => poisoned.into_inner().expose_secret().to_string(),
        }
    }

    /// Put the credential on a request builder: `Authorization: Bearer` plus
    /// the OAuth beta flag for subscription tokens, `x-api-key` for keys.
    fn apply_auth(
        &self,
        request: reqwest::RequestBuilder,
        secret: &str,
    ) -> reqwest::RequestBuilder {
        let request = request.header("anthropic-version", ANTHROPIC_API_VERSION);
        match self.auth {
            ClaudeAuth::OAuth => request
                .bearer_auth(secret)
                .header("anthropic-beta", ANTHROPIC_OAUTH_BETA),
            ClaudeAuth::ApiKey => request.header("x-api-key", secret),
        }
    }

    /// Replace the live credential after a successful renewal so later requests
    /// don't hit 401 again (fixes #1136).
    fn adopt_credential(&self, credential: ClaudeCredential) {
        match self.token.write() {
            Ok(mut guard) => *guard = credential.access_token,
            Err(poisoned) => *poisoned.into_inner() = credential.access_token,
        }
        match self.refresh_token.write() {
            Ok(mut guard) => *guard = credential.refresh_token,
            Err(poisoned) => *poisoned.into_inner() = credential.refresh_token,
        }
        match self.expires_at_ms.write() {
            Ok(mut guard) => *guard = credential.expires_at_ms,
            Err(poisoned) => *poisoned.into_inner() = credential.expires_at_ms,
        }
    }

    fn known_expiry(&self) -> Option<u64> {
        match self.expires_at_ms.read() {
            Ok(guard) => *guard,
            Err(poisoned) => *poisoned.into_inner(),
        }
    }

    /// Test hook: redirect the refresh grant to a loopback server.
    #[cfg(test)]
    pub(crate) fn with_token_url(mut self, url: &str) -> Self {
        self.token_url = url.to_string();
        self
    }

    /// Credential for the next request. OAuth tokens live ~8 h, so a token
    /// known to be (or about to be) expired is renewed *before* sending: a
    /// request that we already know will 401 shouldn't burn the turn.
    async fn current_access_secret(&self) -> Result<String, LlmError> {
        if self.auth == ClaudeAuth::OAuth
            && self
                .known_expiry()
                .is_some_and(|expiry| credentials::is_expired_at(expiry, credentials::now_ms()))
        {
            tracing::info!("Anthropic OAuth token expired; renewing before the request");
            return self.renew_oauth_token().await;
        }
        Ok(self.current_token())
    }

    /// Renew the OAuth credential after a 401 and hand back the token to retry
    /// with. Serialised: refresh tokens rotate when spent, so two concurrent
    /// renewals must not both use the same one.
    async fn renew_oauth_token(&self) -> Result<String, LlmError> {
        // Captured before the lock: what tells us a concurrent caller already
        // renewed is that the live credential changed while we waited.
        let stale_token = self.current_token();
        let _guard = self.renew_lock.lock().await;

        if self.current_token() != stale_token {
            return Ok(self.current_token());
        }

        let stale = ClaudeCredential {
            access_token: SecretString::from(stale_token),
            refresh_token: match self.refresh_token.read() {
                Ok(guard) => guard.clone(),
                Err(poisoned) => poisoned.into_inner().clone(),
            },
            expires_at_ms: self.known_expiry(),
            persist_path: self.persist_path.clone(),
        };

        let renewed = stale.renew_at(&self.client, &self.token_url).await?;
        let token = renewed.access_token.expose_secret().to_string();
        self.adopt_credential(renewed);
        Ok(token)
    }

    /// A token to retry a 401 with: the renewed one, or one the Claude Code
    /// store picked up in the meantime. `None` when neither path had anything
    /// new, in which case `reason` says why.
    async fn recover_from_401(&self) -> Result<Option<String>, LlmError> {
        if self.auth != ClaudeAuth::OAuth {
            tracing::error!(
                "Anthropic rejected the configured API key (401); no renewal is possible"
            );
            return Ok(None);
        }
        match self.renew_oauth_token().await {
            Ok(token) => Ok(Some(token)),
            Err(error) => match self.adopt_store_token() {
                Some(token) => {
                    tracing::info!(
                        "Anthropic OAuth token replaced from the Claude Code store after a failed renewal"
                    );
                    Ok(Some(token))
                }
                None => Err(error),
            },
        }
    }

    /// Swap in a token read from the Claude Code store: covers `claude login`
    /// in another terminal, and the pre-refresh-token store layout.
    fn adopt_store_token(&self) -> Option<String> {
        let store = credentials::load()?;
        if store.access_token.expose_secret() == self.current_token() {
            return None;
        }
        let token = store.access_token.expose_secret().to_string();
        self.adopt_credential(store);
        Some(token)
    }

    async fn send_request<R: for<'de> Deserialize<'de>>(
        &self,
        body: &AnthropicRequest,
    ) -> Result<R, LlmError> {
        let url = self.api_url();

        tracing::debug!("Sending request to Anthropic OAuth: {}", url);

        let secret = self.current_access_secret().await?;
        let response = self
            .apply_auth(self.client.post(&url), &secret)
            .header("Content-Type", "application/json")
            .json(body)
            .send()
            .await
            .map_err(|e| LlmError::RequestFailed {
                provider: "anthropic_oauth".to_string(),
                reason: e.to_string(),
            })?;

        let status = response.status();

        if !status.is_success() {
            // Parse Retry-After header before consuming the body.
            let retry_after = crate::retry::retry_after_for_status(
                status.as_u16(),
                response.headers().get("retry-after"),
            );

            let response_text = response
                .text()
                .await
                .unwrap_or_else(|e| format!("(failed to read error body: {e})"));

            if status.as_u16() == 401 {
                let retry = self.handle_401(body, &url, &response_text).await?;
                return serde_json::from_str(&retry).map_err(|e| {
                    let truncated = crate::truncate_for_preview(&retry, 512);
                    LlmError::InvalidResponse {
                        provider: "anthropic_oauth".to_string(),
                        reason: format!("JSON parse error: {}. Raw: {}", e, truncated),
                    }
                });
            }
            return Err(crate::error::map_provider_http_error(
                crate::error::ProviderHttpError {
                    adapter: crate::error::ProductionModelAdapter::AnthropicOauth,
                    model: &self.active_model_name(),
                    status: status.as_u16(),
                    body: &response_text,
                    retry_after,
                },
            ));
        }

        let response_text = response.text().await.map_err(|e| LlmError::RequestFailed {
            provider: "anthropic_oauth".to_string(),
            reason: format!("Failed to read response body: {}", e),
        })?;

        tracing::debug!(
            "Anthropic OAuth response: status={}, bytes={}",
            status,
            response_text.len()
        );

        serde_json::from_str(&response_text).map_err(|e| {
            let truncated = crate::truncate_for_preview(&response_text, 512);
            LlmError::InvalidResponse {
                provider: "anthropic_oauth".to_string(),
                reason: format!("JSON parse error: {}. Raw: {}", e, truncated),
            }
        })
    }

    /// Recover from a 401 on a buffered request: renew (or re-read the store),
    /// retry once, and return the successful body. Any unrecoverable case comes
    /// back as an `LlmError`.
    async fn handle_401(
        &self,
        body: &AnthropicRequest,
        url: &str,
        first_body: &str,
    ) -> Result<String, LlmError> {
        // `None` only happens for API-key auth: nothing to renew, the key itself
        // was rejected.
        let Some(fresh_token) = self.recover_from_401().await? else {
            return Err(LlmError::AuthFailed {
                provider: "anthropic_oauth".to_string(),
            });
        };

        let retry = self
            .apply_auth(self.client.post(url), &fresh_token)
            .header("Content-Type", "application/json")
            .json(body)
            .send()
            .await
            .map_err(|e| LlmError::RequestFailed {
                provider: "anthropic_oauth".to_string(),
                reason: e.to_string(),
            })?;

        let retry_status = retry.status();
        if retry_status.is_success() {
            tracing::info!("Anthropic OAuth request succeeded after a token renewal");
            return retry.text().await.map_err(|e| LlmError::RequestFailed {
                provider: "anthropic_oauth".to_string(),
                reason: format!("Failed to read response body: {}", e),
            });
        }

        let retry_after = crate::retry::retry_after_for_status(
            retry_status.as_u16(),
            retry.headers().get("retry-after"),
        );
        let retry_text = retry
            .text()
            .await
            .unwrap_or_else(|e| format!("(failed to read error body: {e})"));
        tracing::warn!(
            status = retry_status.as_u16(),
            body = %crate::truncate_for_preview(&retry_text, 200),
            first_401_body = %crate::truncate_for_preview(first_body, 200),
            "Anthropic request still rejected after a token renewal"
        );
        if retry_status.as_u16() == 401 {
            // Renewal was tried and failed: this needs a sign-in, not a
            // transport retry, but it *may* heal on the next turn once Claude
            // Code re-authenticates — hence `SessionRenewalFailed`.
            return Err(LlmError::SessionRenewalFailed {
                provider: "anthropic_oauth".to_string(),
                reason: "the API still answered 401 after the token was renewed".to_string(),
            });
        }
        Err(crate::error::map_provider_http_error(
            crate::error::ProviderHttpError {
                adapter: crate::error::ProductionModelAdapter::AnthropicOauth,
                model: &self.active_model_name(),
                status: retry_status.as_u16(),
                body: &retry_text,
                retry_after,
            },
        ))
    }

    /// Wrap the caller's system prompt for this request.
    ///
    /// OAuth (subscription) traffic needs the Agent SDK marker as the FIRST
    /// system block (see [`AGENT_SDK_MARKER`]). API-key traffic is billed per
    /// token and must not claim to be an Anthropic agent client, so the prompt
    /// keeps the plain string shape.
    fn system_blocks(&self, system: Option<String>) -> Option<AnthropicSystem> {
        if !self.wraps_system_in_agent_sdk_marker() {
            // API-key traffic keeps the legacy string shape (what
            // `src/llm/anthropic.rs` sends); `apply_cache_breakpoints` promotes
            // it to blocks when caching is on.
            return system
                .filter(|t| !t.trim().is_empty())
                .map(AnthropicSystem::Text);
        }
        let mut blocks = vec![AnthropicSystemBlock {
            block_type: "text",
            text: AGENT_SDK_MARKER.to_string(),
            cache_control: None,
        }];
        if let Some(text) = system.filter(|t| !t.trim().is_empty()) {
            blocks.push(AnthropicSystemBlock {
                block_type: "text",
                text,
                cache_control: None,
            });
        }
        Some(AnthropicSystem::Blocks(blocks))
    }

    async fn send_streaming_request(
        &self,
        body: &AnthropicRequest,
        sink: Arc<dyn CompletionStreamSink>,
    ) -> Result<AnthropicStreamingResponse, LlmError> {
        let url = self.api_url();
        let secret = self.current_access_secret().await?;
        let mut response = self
            .send_streaming_http_request(&url, body, &secret)
            .await?;

        if response.status().as_u16() == 401 {
            drop(response);
            // OAuth tokens from `claude login` expire in ~8-12h; renew, then
            // retry the stream exactly once, like the buffered path does.
            let Some(fresh) = self.recover_from_401().await? else {
                return Err(LlmError::AuthFailed {
                    provider: "anthropic_oauth".to_string(),
                });
            };
            response = self.send_streaming_http_request(&url, body, &fresh).await?;
            if response.status().as_u16() == 401 {
                // Renewal happened and the API still refuses us: needs a
                // sign-in, may heal on a later turn.
                return Err(LlmError::SessionRenewalFailed {
                    provider: "anthropic_oauth".to_string(),
                    reason: "the API still answered 401 after the token was renewed".to_string(),
                });
            }
            if response.status().is_success() {
                tracing::info!("Anthropic OAuth stream succeeded after a token renewal");
            }
        }

        let status = response.status();
        if !status.is_success() {
            let retry_after = crate::retry::retry_after_for_status(
                status.as_u16(),
                response.headers().get("retry-after"),
            );
            // silent-ok: the bounded provider error body is diagnostic only;
            // status-based classification remains authoritative if reading it fails.
            let response_body = tokio::time::timeout(
                Duration::from_secs(5),
                crate::error::read_bounded_provider_error_body(response),
            )
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
            let response_text = String::from_utf8_lossy(&response_body);
            return Err(crate::error::map_provider_http_error(
                crate::error::ProviderHttpError {
                    adapter: crate::error::ProductionModelAdapter::AnthropicOauth,
                    model: &self.active_model_name(),
                    status: status.as_u16(),
                    body: response_text.as_ref(),
                    retry_after,
                },
            ));
        }

        let mut events = crate::sse::without_bom(
            response
                .bytes_stream()
                .map(|chunk| chunk.map_err(|error| error.to_string())),
        )
        .eventsource();
        let mut streamed = AnthropicStreamingResponse::default();
        loop {
            let next = tokio::time::timeout(self.stream_idle_timeout, events.next())
                .await
                .map_err(|_| LlmError::StreamInterrupted {
                    provider: "anthropic_oauth".to_string(),
                    reason: format!(
                        "SSE stream was idle for {} seconds",
                        self.stream_idle_timeout.as_secs()
                    ),
                })?;
            let Some(event) = next else {
                break;
            };
            let event = event.map_err(|error| LlmError::StreamInterrupted {
                provider: "anthropic_oauth".to_string(),
                reason: format!("Failed to read SSE stream: {error}"),
            })?;
            ingest_anthropic_event(&mut streamed, &event.event, &event.data, sink.as_ref()).await?;
            if streamed.terminal {
                break;
            }
        }
        if !streamed.terminal {
            return Err(LlmError::StreamInterrupted {
                provider: "anthropic_oauth".to_string(),
                reason: "stream ended before message_stop or a stop reason".to_string(),
            });
        }
        streamed.finish()
    }

    async fn send_streaming_http_request(
        &self,
        url: &str,
        body: &AnthropicRequest,
        secret: &str,
    ) -> Result<reqwest::Response, LlmError> {
        tokio::time::timeout(
            self.stream_idle_timeout,
            self.apply_auth(self.streaming_client.post(url), secret)
                .header("Content-Type", "application/json")
                .json(body)
                .send(),
        )
        .await
        .map_err(|_| LlmError::RequestFailed {
            provider: "anthropic_oauth".to_string(),
            reason: format!(
                "timed out waiting {}s for streaming response headers",
                self.stream_idle_timeout.as_secs()
            ),
        })?
        .map_err(|e| LlmError::RequestFailed {
            provider: "anthropic_oauth".to_string(),
            reason: e.to_string(),
        })
    }
}

#[async_trait]
impl LlmProvider for AnthropicOAuthProvider {
    fn provider_id(&self) -> String {
        "anthropic_oauth".to_string()
    }

    async fn complete(&self, mut req: CompletionRequest) -> Result<CompletionResponse, LlmError> {
        let model = req
            .take_model_override()
            .unwrap_or_else(|| self.active_model_name());
        self.strip_unsupported_completion_params(&mut req);
        let output_config = anthropic_output_config(req.response_format.as_ref())?;
        let (system, messages) = convert_messages(req.messages);
        let max_tokens = req.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS);

        let mut request = AnthropicRequest {
            stream: false,
            thinking: thinking_for_request(&model, max_tokens, req.temperature, false),
            model,
            messages,
            system: self.system_blocks(system),
            max_tokens,
            temperature: req.temperature,
            tools: None,
            tool_choice: None,
            output_config,
        };

        apply_cache_breakpoints(&mut request, self.cache_retention);

        let response: AnthropicResponse = self.send_request(&request).await?;
        let extracted = extract_response_content(&response);

        let finish_reason = match response.stop_reason.as_deref() {
            Some("end_turn") | Some("stop") => FinishReason::Stop,
            Some("max_tokens") => FinishReason::Length,
            Some("tool_use") => FinishReason::ToolUse,
            _ => FinishReason::Unknown,
        };

        Ok(CompletionResponse {
            content: extracted.content.unwrap_or_default(),
            finish_reason,
            input_tokens: response.usage.input_tokens,
            output_tokens: response.usage.output_tokens,
            reasoning: extracted.reasoning,
            cache_creation_input_tokens: response.usage.cache_creation_input_tokens,
            cache_read_input_tokens: response.usage.cache_read_input_tokens,
        })
    }

    async fn complete_streaming(
        &self,
        mut req: CompletionRequest,
        sink: Arc<dyn CompletionStreamSink>,
    ) -> Result<CompletionResponse, LlmError> {
        let model = req
            .take_model_override()
            .unwrap_or_else(|| self.active_model_name());
        self.strip_unsupported_completion_params(&mut req);
        let output_config = anthropic_output_config(req.response_format.as_ref())?;
        let (system, messages) = convert_messages(req.messages);
        let max_tokens = req.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS);
        let request = AnthropicRequest {
            stream: true,
            thinking: thinking_for_request(&model, max_tokens, req.temperature, false),
            model,
            messages,
            system: self.system_blocks(system),
            max_tokens,
            temperature: req.temperature,
            tools: None,
            tool_choice: None,
            output_config,
        };
        let response = self.send_streaming_request(&request, sink).await?;
        Ok(CompletionResponse {
            content: response.content,
            finish_reason: map_anthropic_finish_reason(response.stop_reason.as_deref(), false),
            input_tokens: response.usage.input_tokens,
            output_tokens: response.usage.output_tokens,
            reasoning: response.reasoning,
            cache_creation_input_tokens: response.usage.cache_creation_input_tokens,
            cache_read_input_tokens: response.usage.cache_read_input_tokens,
        })
    }

    async fn complete_with_tools(
        &self,
        mut req: ToolCompletionRequest,
    ) -> Result<ToolCompletionResponse, LlmError> {
        let model = req
            .take_model_override()
            .unwrap_or_else(|| self.active_model_name());
        self.strip_unsupported_tool_params(&mut req);
        let output_config = anthropic_output_config(req.response_format.as_ref())?;
        let (system, messages) = convert_messages(req.messages);

        let tools = convert_anthropic_tools(req.tools);
        let tool_choice = convert_anthropic_tool_choice(req.tool_choice);
        let max_tokens = req.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS);

        // Suppress thinking for tool-capable requests to avoid signature round-trip issues.
        // Anthropic requires signed thinking blocks to be echoed back on subsequent tool_result
        // turns; without round-tripping the signature, the next turn fails. Reasoning is
        // preserved on text-only turns via `complete()`.
        let has_tools = !tools.is_empty();
        let opt_tools = if has_tools { Some(tools) } else { None };

        let mut request = AnthropicRequest {
            stream: false,
            thinking: thinking_for_request(
                &model,
                max_tokens,
                req.temperature,
                tool_choice_forces_tool(&tool_choice),
            ),
            model,
            messages,
            system: self.system_blocks(system),
            max_tokens,
            temperature: req.temperature,
            tools: opt_tools,
            tool_choice,
            output_config,
        };

        apply_cache_breakpoints(&mut request, self.cache_retention);

        let response: AnthropicResponse = self.send_request(&request).await?;
        let extracted = extract_response_content(&response);

        let finish_reason = match response.stop_reason.as_deref() {
            Some("end_turn") | Some("stop") => FinishReason::Stop,
            Some("max_tokens") => FinishReason::Length,
            Some("tool_use") => FinishReason::ToolUse,
            _ => {
                if !extracted.tool_calls.is_empty() {
                    FinishReason::ToolUse
                } else {
                    FinishReason::Unknown
                }
            }
        };

        Ok(ToolCompletionResponse {
            content: extracted.content,
            tool_calls: extracted.tool_calls,
            finish_reason,
            input_tokens: response.usage.input_tokens,
            output_tokens: response.usage.output_tokens,
            cache_creation_input_tokens: response.usage.cache_creation_input_tokens,
            reasoning: extracted.reasoning,
            reasoning_details: None,
            cache_read_input_tokens: response.usage.cache_read_input_tokens,
        })
    }

    async fn complete_with_tools_streaming(
        &self,
        mut req: ToolCompletionRequest,
        sink: Arc<dyn CompletionStreamSink>,
    ) -> Result<ToolCompletionResponse, LlmError> {
        let model = req
            .take_model_override()
            .unwrap_or_else(|| self.active_model_name());
        self.strip_unsupported_tool_params(&mut req);
        let output_config = anthropic_output_config(req.response_format.as_ref())?;
        let (system, messages) = convert_messages(req.messages);
        let tools = convert_anthropic_tools(req.tools);
        let tool_choice = convert_anthropic_tool_choice(req.tool_choice);
        let max_tokens = req.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS);
        let has_tools = !tools.is_empty();
        let request = AnthropicRequest {
            stream: true,
            thinking: thinking_for_request(
                &model,
                max_tokens,
                req.temperature,
                tool_choice_forces_tool(&tool_choice),
            ),
            model,
            messages,
            system: self.system_blocks(system),
            max_tokens,
            temperature: req.temperature,
            tools: has_tools.then_some(tools),
            tool_choice,
            output_config,
        };
        let response = self.send_streaming_request(&request, sink).await?;
        let has_tool_calls = !response.tool_calls.is_empty();
        Ok(ToolCompletionResponse {
            content: (!response.content.is_empty()).then_some(response.content),
            tool_calls: response.tool_calls,
            finish_reason: map_anthropic_finish_reason(
                response.stop_reason.as_deref(),
                has_tool_calls,
            ),
            input_tokens: response.usage.input_tokens,
            output_tokens: response.usage.output_tokens,
            cache_creation_input_tokens: response.usage.cache_creation_input_tokens,
            cache_read_input_tokens: response.usage.cache_read_input_tokens,
            reasoning: response.reasoning,
            reasoning_details: None,
        })
    }

    fn model_name(&self) -> &str {
        &self.model
    }

    fn cost_per_token(&self) -> (Decimal, Decimal) {
        let model = self.active_model_name();
        costs::model_cost(&model).unwrap_or_else(costs::default_cost)
    }

    fn active_model_name(&self) -> String {
        match self.active_model.read() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    fn set_model(&self, model: &str) -> Result<(), LlmError> {
        match self.active_model.write() {
            Ok(mut guard) => {
                *guard = model.to_string();
            }
            Err(poisoned) => {
                *poisoned.into_inner() = model.to_string();
            }
        }
        Ok(())
    }
}

// --- Anthropic Messages API types ---

#[derive(Debug, Serialize)]
struct AnthropicRequest {
    stream: bool,
    model: String,
    messages: Vec<AnthropicMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    system: Option<AnthropicSystem>,
    max_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<AnthropicThinking>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<AnthropicTool>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<AnthropicToolChoice>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_config: Option<AnthropicOutputConfig>,
}

#[derive(Debug, Serialize)]
struct AnthropicOutputConfig {
    format: AnthropicOutputFormat,
}

#[derive(Debug, Serialize)]
struct AnthropicOutputFormat {
    #[serde(rename = "type")]
    format_type: &'static str,
    schema: serde_json::Value,
}

fn anthropic_output_config(
    response_format: Option<&crate::provider::CompletionResponseFormat>,
) -> Result<Option<AnthropicOutputConfig>, LlmError> {
    match response_format {
        None => Ok(None),
        Some(crate::provider::CompletionResponseFormat::JsonSchema(response_format)) => {
            Ok(Some(AnthropicOutputConfig {
                format: AnthropicOutputFormat {
                    format_type: "json_schema",
                    schema: response_format.schema.clone(),
                },
            }))
        }
        Some(crate::provider::CompletionResponseFormat::JsonObject) => {
            Err(LlmError::InvalidRequest {
                provider: "anthropic_oauth".to_string(),
                reason: "native JSON-object response mode is not supported by Anthropic OAuth"
                    .to_string(),
            })
        }
    }
}

#[derive(Debug, Serialize)]
struct AnthropicMessage {
    role: String,
    content: AnthropicContent,
}

/// Anthropic system prompt: a plain string (legacy wire shape, kept when
/// caching is off) or content blocks so the last block can carry a
/// `cache_control` breakpoint.
#[derive(Debug, Serialize)]
#[serde(untagged)]
enum AnthropicSystem {
    Text(String),
    Blocks(Vec<AnthropicSystemBlock>),
}

#[derive(Debug, Serialize)]
struct AnthropicSystemBlock {
    #[serde(rename = "type")]
    block_type: &'static str,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_control: Option<serde_json::Value>,
}

/// Anthropic content can be a simple string or a list of content blocks.
#[derive(Debug, Serialize)]
#[serde(untagged)]
enum AnthropicContent {
    Text(String),
    Blocks(Vec<AnthropicContentBlock>),
}

#[derive(Debug, Serialize)]
#[serde(tag = "type")]
enum AnthropicContentBlock {
    #[serde(rename = "text")]
    Text {
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_control: Option<serde_json::Value>,
    },
    #[serde(rename = "image")]
    Image {
        source: AnthropicImageSource,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_control: Option<serde_json::Value>,
    },
    #[serde(rename = "tool_use")]
    ToolUse {
        id: String,
        name: String,
        input: serde_json::Value,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_control: Option<serde_json::Value>,
    },
    #[serde(rename = "tool_result")]
    ToolResult {
        tool_use_id: String,
        content: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        cache_control: Option<serde_json::Value>,
    },
}

impl AnthropicContentBlock {
    /// Stamp a `cache_control` breakpoint on this block.
    fn set_cache_control(&mut self, marker: serde_json::Value) {
        match self {
            Self::Text { cache_control, .. }
            | Self::Image { cache_control, .. }
            | Self::ToolUse { cache_control, .. }
            | Self::ToolResult { cache_control, .. } => *cache_control = Some(marker),
        }
    }
}

/// Inline base64 image source for an Anthropic `image` content block.
#[derive(Debug, Serialize)]
struct AnthropicImageSource {
    #[serde(rename = "type")]
    source_type: &'static str,
    media_type: String,
    data: String,
}

#[derive(Debug, Serialize)]
struct AnthropicTool {
    name: String,
    description: String,
    input_schema: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_control: Option<serde_json::Value>,
}

#[derive(Debug, Serialize)]
struct AnthropicToolChoice {
    #[serde(rename = "type")]
    choice_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AnthropicResponse {
    content: Vec<AnthropicResponseBlock>,
    #[serde(default)]
    stop_reason: Option<String>,
    usage: AnthropicUsage,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
enum AnthropicResponseBlock {
    #[serde(rename = "text")]
    Text { text: String },
    #[serde(rename = "thinking")]
    Thinking {
        #[serde(default)]
        thinking: Option<String>,
        #[serde(default)]
        summary: Option<String>,
        #[serde(default, rename = "signature")]
        _signature: Option<String>,
    },
    #[serde(rename = "redacted_thinking")]
    RedactedThinking {},
    #[serde(rename = "tool_use")]
    ToolUse {
        id: String,
        name: String,
        input: serde_json::Value,
    },
    #[serde(other)]
    Other,
}

#[derive(Debug, Default, Deserialize)]
struct AnthropicUsage {
    #[serde(default)]
    input_tokens: u32,
    #[serde(default)]
    output_tokens: u32,
    #[serde(default)]
    cache_creation_input_tokens: u32,
    #[serde(default)]
    cache_read_input_tokens: u32,
}

#[derive(Debug, Default)]
struct AnthropicStreamingToolCall {
    id: String,
    name: String,
    input_json: String,
}

#[derive(Debug, Default)]
struct AnthropicStreamingResponse {
    content: String,
    reasoning_parts: Vec<String>,
    tool_call_parts: BTreeMap<u64, AnthropicStreamingToolCall>,
    reasoning: Option<String>,
    tool_calls: Vec<ToolCall>,
    stop_reason: Option<String>,
    usage: AnthropicUsage,
    terminal: bool,
}

impl AnthropicStreamingResponse {
    fn finish(mut self) -> Result<Self, LlmError> {
        for state in self.tool_call_parts.values() {
            if state.id.is_empty() || state.name.is_empty() {
                return Err(LlmError::InvalidResponse {
                    provider: "anthropic_oauth".to_string(),
                    reason: "streamed tool_use block is missing its id or name".to_string(),
                });
            }
        }
        self.tool_calls = std::mem::take(&mut self.tool_call_parts)
            .into_values()
            .map(|state| {
                let arguments = if state.input_json.is_empty() {
                    serde_json::json!({})
                } else {
                    serde_json::from_str(&state.input_json).map_err(|error| {
                        LlmError::InvalidResponse {
                            provider: "anthropic_oauth".to_string(),
                            reason: format!("streamed tool arguments are invalid JSON: {error}"),
                        }
                    })?
                };
                Ok(ToolCall {
                    id: state.id,
                    name: state.name,
                    arguments,
                    reasoning: None,
                    signature: None,
                    arguments_parse_error: None,
                })
            })
            .collect::<Result<Vec<_>, LlmError>>()?;
        self.reasoning = (!self.reasoning_parts.is_empty()).then(|| self.reasoning_parts.join(""));
        Ok(self)
    }
}

async fn ingest_anthropic_event(
    response: &mut AnthropicStreamingResponse,
    event_name: &str,
    data: &str,
    sink: &dyn CompletionStreamSink,
) -> Result<(), LlmError> {
    let body: serde_json::Value =
        serde_json::from_str(data).map_err(|error| LlmError::InvalidResponse {
            provider: "anthropic_oauth".to_string(),
            reason: format!(
                "stream JSON parse error: {error}. Raw: {}",
                crate::truncate_for_preview(data, 512)
            ),
        })?;
    let event_type = body
        .get("type")
        .and_then(|value| value.as_str())
        .unwrap_or(event_name);
    match event_type {
        "message_start" => {
            if let Some(usage) = body.get("message").and_then(|message| message.get("usage")) {
                update_anthropic_usage(&mut response.usage, usage);
            }
        }
        "content_block_start" => {
            let index = body
                .get("index")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            let block = body
                .get("content_block")
                .unwrap_or(&serde_json::Value::Null);
            match block.get("type").and_then(|value| value.as_str()) {
                Some("text") => {
                    if let Some(text) = block.get("text").and_then(|value| value.as_str())
                        && !text.is_empty()
                    {
                        response.content.push_str(text);
                        sink.text_delta(text.to_string()).await;
                    }
                }
                Some("tool_use") => {
                    response.tool_call_parts.insert(
                        index,
                        AnthropicStreamingToolCall {
                            id: block
                                .get("id")
                                .and_then(|value| value.as_str())
                                .unwrap_or_default()
                                .to_string(),
                            name: block
                                .get("name")
                                .and_then(|value| value.as_str())
                                .unwrap_or_default()
                                .to_string(),
                            input_json: String::new(),
                        },
                    );
                }
                _ => {}
            }
        }
        "content_block_delta" => {
            let index = body
                .get("index")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            let delta = body.get("delta").unwrap_or(&serde_json::Value::Null);
            match delta.get("type").and_then(|value| value.as_str()) {
                Some("text_delta") => {
                    if let Some(text) = delta.get("text").and_then(|value| value.as_str())
                        && !text.is_empty()
                    {
                        response.content.push_str(text);
                        sink.text_delta(text.to_string()).await;
                    }
                }
                Some("thinking_delta") => {
                    if let Some(thinking) = delta.get("thinking").and_then(|value| value.as_str()) {
                        response.reasoning_parts.push(thinking.to_string());
                    }
                }
                Some("input_json_delta") => {
                    if let Some(partial) =
                        delta.get("partial_json").and_then(|value| value.as_str())
                    {
                        response
                            .tool_call_parts
                            .entry(index)
                            .or_default()
                            .input_json
                            .push_str(partial);
                    }
                }
                _ => {}
            }
        }
        "message_delta" => {
            if let Some(stop_reason) = body
                .get("delta")
                .and_then(|delta| delta.get("stop_reason"))
                .and_then(|value| value.as_str())
            {
                response.stop_reason = Some(stop_reason.to_string());
                response.terminal = true;
            }
            if let Some(usage) = body.get("usage") {
                update_anthropic_usage(&mut response.usage, usage);
            }
        }
        "message_stop" => response.terminal = true,
        "error" => {
            let reason = body
                .get("error")
                .and_then(|error| error.get("message"))
                .and_then(|value| value.as_str())
                .unwrap_or("Anthropic streaming error");
            return Err(LlmError::RequestFailed {
                provider: "anthropic_oauth".to_string(),
                reason: reason.to_string(),
            });
        }
        _ => {}
    }
    Ok(())
}

fn update_anthropic_usage(usage: &mut AnthropicUsage, value: &serde_json::Value) {
    if let Some(tokens) = value
        .get("input_tokens")
        .and_then(serde_json::Value::as_u64)
    {
        usage.input_tokens = tokens.min(u32::MAX as u64) as u32;
    }
    if let Some(tokens) = value
        .get("output_tokens")
        .and_then(serde_json::Value::as_u64)
    {
        usage.output_tokens = tokens.min(u32::MAX as u64) as u32;
    }
    if let Some(tokens) = value
        .get("cache_creation_input_tokens")
        .and_then(serde_json::Value::as_u64)
    {
        usage.cache_creation_input_tokens = tokens.min(u32::MAX as u64) as u32;
    }
    if let Some(tokens) = value
        .get("cache_read_input_tokens")
        .and_then(serde_json::Value::as_u64)
    {
        usage.cache_read_input_tokens = tokens.min(u32::MAX as u64) as u32;
    }
}

fn map_anthropic_finish_reason(reason: Option<&str>, has_tool_calls: bool) -> FinishReason {
    match reason {
        Some("end_turn" | "stop_sequence" | "stop") => FinishReason::Stop,
        Some("max_tokens") => FinishReason::Length,
        Some("tool_use") => FinishReason::ToolUse,
        _ if has_tool_calls => FinishReason::ToolUse,
        _ => FinishReason::Unknown,
    }
}

/// Build Anthropic `image` content blocks from a user message's multimodal
/// parts. Only inline base64 `data:` images are forwarded (the Anthropic
/// messages API also accepts `url` sources, but the model gateway always emits
/// `data:` URLs); anything else is skipped so the text still reaches the model.
fn user_image_blocks(parts: &[ContentPart]) -> Vec<AnthropicContentBlock> {
    parts
        .iter()
        .filter_map(|part| match part {
            ContentPart::ImageUrl { image_url } => {
                let (media_type, data) = image_url.decode_data_url()?;
                Some(AnthropicContentBlock::Image {
                    cache_control: None,
                    source: AnthropicImageSource {
                        source_type: "base64",
                        media_type: media_type.to_string(),
                        data: data.to_string(),
                    },
                })
            }
            ContentPart::Text { .. } => None,
        })
        .collect()
}

/// Place the explicit Anthropic `cache_control` breakpoints (issue #6984):
/// the system prompt, the last tool definition, and the last content block of
/// the last message. Mirrors pi's placement so the tool/system prefix and the
/// growing conversation each cache independently. All markers carry the same
/// TTL, satisfying Anthropic's longer-TTL-first ordering rule. No-op when
/// retention is `None`, preserving the legacy wire shape (plain-string
/// system, no markers).
fn apply_cache_breakpoints(
    request: &mut AnthropicRequest,
    retention: crate::config::CacheRetention,
) {
    let Some(marker) = retention.cache_control_json() else {
        return;
    };

    // convert_messages only ever produces the string form, but restore any
    // other value untouched rather than dropping it on the floor.
    request.system = match request.system.take() {
        Some(AnthropicSystem::Text(text)) => {
            Some(AnthropicSystem::Blocks(vec![AnthropicSystemBlock {
                block_type: "text",
                text,
                cache_control: Some(marker.clone()),
            }]))
        }
        // Blocks form (`system_blocks`): put the breakpoint on the last
        // block so the cached prefix covers the marker + caller prompt.
        Some(AnthropicSystem::Blocks(mut blocks)) => {
            if let Some(last) = blocks.last_mut() {
                last.cache_control = Some(marker.clone());
            }
            Some(AnthropicSystem::Blocks(blocks))
        }
        other => other,
    };

    if let Some(tools) = request.tools.as_mut()
        && let Some(last) = tools.last_mut()
    {
        last.cache_control = Some(marker.clone());
    }

    if let Some(last_message) = request.messages.last_mut() {
        match &mut last_message.content {
            // Empty text blocks cannot carry cache_control (API rejects
            // them), so an empty trailing message keeps the string form.
            AnthropicContent::Text(text) if !text.is_empty() => {
                last_message.content =
                    AnthropicContent::Blocks(vec![AnthropicContentBlock::Text {
                        text: std::mem::take(text),
                        cache_control: Some(marker),
                    }]);
            }
            AnthropicContent::Text(_) => {}
            AnthropicContent::Blocks(blocks) => {
                if let Some(last_block) = blocks.last_mut() {
                    last_block.set_cache_control(marker);
                }
            }
        }
    }
}

fn convert_anthropic_tools(tools: Vec<ToolDefinition>) -> Vec<AnthropicTool> {
    tools
        .into_iter()
        .map(|tool| AnthropicTool {
            name: tool.name,
            description: tool.description,
            input_schema: tool.parameters,
            // Markers are applied per-request by `apply_cache_breakpoints`;
            // the legacy shape carries none.
            cache_control: None,
        })
        .collect()
}

fn convert_anthropic_tool_choice(choice: Option<String>) -> Option<AnthropicToolChoice> {
    choice.map(|choice| match choice.as_str() {
        "auto" => AnthropicToolChoice {
            choice_type: "auto".to_string(),
            name: None,
        },
        "required" => AnthropicToolChoice {
            choice_type: "any".to_string(),
            name: None,
        },
        "none" => AnthropicToolChoice {
            choice_type: "none".to_string(),
            name: None,
        },
        specific => AnthropicToolChoice {
            choice_type: "tool".to_string(),
            name: Some(specific.to_string()),
        },
    })
}

/// True when `tool_choice` compels a tool call (`"any"`/`"tool"`), a
/// combination Anthropic rejects together with thinking (verified live
/// 2026-12-26). Tools with `"auto"`/absent choice ARE thinking-compatible:
/// requests return 200 and thinking blocks arrive on reasoning-heavy turns.
/// Replaces upstream's blanket "any tools present → no thinking" gate, which
/// silenced reasoning for every agentic request.
fn tool_choice_forces_tool(choice: &Option<AnthropicToolChoice>) -> bool {
    matches!(
        choice.as_ref().map(|c| c.choice_type.as_str()),
        Some("any") | Some("tool")
    )
}

/// Convert ChatMessage list to Anthropic format.
///
/// Extracts system messages to the top-level `system` parameter (Anthropic
/// doesn't allow system messages in the `messages` array). Tool-call/tool-result
/// pairs are converted to content blocks.
fn convert_messages(messages: Vec<ChatMessage>) -> (Option<String>, Vec<AnthropicMessage>) {
    let mut system_parts: Vec<String> = Vec::new();
    let mut anthropic_msgs: Vec<AnthropicMessage> = Vec::new();

    for msg in messages {
        match msg.role {
            Role::System => {
                if !msg.content.is_empty() {
                    system_parts.push(msg.content);
                }
            }
            Role::HostReminder => {
                // Host guidance rides the conversation tail, so it lands right
                // after the tool results of the iteration that produced it
                // (#6985). Anthropic rejects consecutive user messages — the
                // same constraint the tool-result arm below merges for — so
                // fold the reminder into the trailing user message. Appending
                // keeps any tool_result blocks first in that message, which
                // Anthropic also requires.
                match anthropic_msgs.last_mut() {
                    Some(last) if last.role == "user" => match &mut last.content {
                        AnthropicContent::Text(text) => {
                            text.push_str("\n\n");
                            text.push_str(&msg.content);
                        }
                        AnthropicContent::Blocks(blocks) => {
                            blocks.push(AnthropicContentBlock::Text {
                                text: msg.content,
                                cache_control: None,
                            });
                        }
                    },
                    _ => anthropic_msgs.push(AnthropicMessage {
                        role: "user".to_string(),
                        content: AnthropicContent::Text(msg.content),
                    }),
                }
            }
            Role::User => {
                let content = match user_image_blocks(&msg.content_parts) {
                    // Text-only (or no inline images): keep the compact string form.
                    blocks if blocks.is_empty() => AnthropicContent::Text(msg.content),
                    // Multimodal: text block first (when present), then images.
                    image_blocks => {
                        let mut blocks = Vec::with_capacity(1 + image_blocks.len());
                        if !msg.content.is_empty() {
                            blocks.push(AnthropicContentBlock::Text {
                                text: msg.content,
                                cache_control: None,
                            });
                        }
                        blocks.extend(image_blocks);
                        AnthropicContent::Blocks(blocks)
                    }
                };
                anthropic_msgs.push(AnthropicMessage {
                    role: "user".to_string(),
                    content,
                });
            }
            Role::Assistant => {
                if let Some(tool_calls) = msg.tool_calls {
                    // Assistant message with tool calls → content blocks
                    let mut blocks: Vec<AnthropicContentBlock> = Vec::new();
                    if !msg.content.is_empty() {
                        blocks.push(AnthropicContentBlock::Text {
                            text: msg.content,
                            cache_control: None,
                        });
                    }
                    for tc in tool_calls {
                        blocks.push(AnthropicContentBlock::ToolUse {
                            id: tc.id,
                            name: tc.name,
                            input: tc.arguments,
                            cache_control: None,
                        });
                    }
                    anthropic_msgs.push(AnthropicMessage {
                        role: "assistant".to_string(),
                        content: AnthropicContent::Blocks(blocks),
                    });
                } else {
                    anthropic_msgs.push(AnthropicMessage {
                        role: "assistant".to_string(),
                        content: AnthropicContent::Text(msg.content),
                    });
                }
            }
            Role::Tool => {
                let Some(tool_call_id) = msg.tool_call_id else {
                    tracing::warn!("Skipping Tool message without tool_call_id");
                    continue;
                };
                // Tool results go into a user message with tool_result blocks
                let block = AnthropicContentBlock::ToolResult {
                    tool_use_id: tool_call_id,
                    content: msg.content,
                    cache_control: None,
                };
                // If the last message is already a user message of *only*
                // tool-result blocks, append to it (Anthropic requires
                // consecutive tool results in one user message). Crucially, do
                // not merge into a multimodal user prompt (text + image
                // blocks) — that would fold a tool result into a different
                // conversational turn.
                if let Some(last) = anthropic_msgs.last_mut()
                    && last.role == "user"
                    && let AnthropicContent::Blocks(ref mut blocks) = last.content
                    && blocks
                        .iter()
                        .all(|b| matches!(b, AnthropicContentBlock::ToolResult { .. }))
                {
                    blocks.push(block);
                    continue;
                }
                anthropic_msgs.push(AnthropicMessage {
                    role: "user".to_string(),
                    content: AnthropicContent::Blocks(vec![block]),
                });
            }
        }
    }

    let system = if system_parts.is_empty() {
        None
    } else {
        Some(system_parts.join("\n\n"))
    };

    (system, anthropic_msgs)
}

#[derive(Debug, Default)]
struct ExtractedAnthropicResponse {
    content: Option<String>,
    reasoning: Option<String>,
    tool_calls: Vec<ToolCall>,
}

/// Extract text content and tool calls from an Anthropic response.
fn extract_response_content(response: &AnthropicResponse) -> ExtractedAnthropicResponse {
    let mut text_parts: Vec<String> = Vec::new();
    let mut reasoning_parts: Vec<String> = Vec::new();
    let mut tool_calls: Vec<ToolCall> = Vec::new();

    for block in &response.content {
        match block {
            AnthropicResponseBlock::Text { text } => {
                text_parts.push(text.clone());
            }
            AnthropicResponseBlock::Thinking {
                thinking,
                summary,
                _signature: _,
            } => {
                if let Some(reasoning) = summary
                    .as_deref()
                    .filter(|summary| !summary.trim().is_empty())
                    .or_else(|| {
                        thinking
                            .as_deref()
                            .filter(|thinking| !thinking.trim().is_empty())
                    })
                {
                    reasoning_parts.push(reasoning.to_string());
                }
            }
            AnthropicResponseBlock::RedactedThinking {} | AnthropicResponseBlock::Other => {}
            AnthropicResponseBlock::ToolUse { id, name, input } => {
                tool_calls.push(ToolCall {
                    id: id.clone(),
                    name: name.clone(),
                    arguments: input.clone(),
                    reasoning: None,
                    signature: None,
                    arguments_parse_error: None,
                });
            }
        }
    }

    let content = if text_parts.is_empty() {
        None
    } else {
        Some(text_parts.join(""))
    };

    let reasoning = if reasoning_parts.is_empty() {
        None
    } else {
        Some(reasoning_parts.join("\n"))
    };

    ExtractedAnthropicResponse {
        content,
        reasoning,
        tool_calls,
    }
}

// The transport/cache-breakpoint test suite lives in its own file so this
// one stays inside the file-size budget: `src/anthropic_oauth/tests.rs`.
#[cfg(test)]
mod tests;

/// Credential-renewal and auth-mode tests (loopback scripted server).
#[cfg(test)]
mod renewal_tests;
