//! Public construction surface for the vendored subscription providers.
//!
//! Upstream, providers are built by private dispatch functions in
//! `ironclaw_llm/src/lib.rs` (`create_codex_chatgpt_from_registry`, the
//! Anthropic OAuth arm, `create_openai_codex_provider`,
//! `create_gemini_oauth_provider`) which are driven by the full
//! `LlmConfig`. This module re-exposes the same construction semantics with
//! minimal, per-provider parameters so LunaAI can build one provider without
//! porting the whole app-level config. The provider structs themselves stay
//! crate-private, mirroring upstream visibility.

use std::sync::Arc;

use secrecy::{ExposeSecret, SecretString};

use crate::anthropic_oauth::{self, AnthropicOAuthProvider};
use crate::codex_auth;
use crate::codex_chatgpt::CodexChatGptProvider;
use crate::config::{
    CacheRetention, GeminiOauthConfig, OAUTH_PLACEHOLDER, OpenAiCodexConfig, RegistryProviderConfig,
};
use crate::error::LlmError;
use crate::gemini_oauth::GeminiOauthProvider;
use crate::openai_codex_provider::OpenAiCodexProvider;
use crate::openai_codex_session::OpenAiCodexSessionManager;
use crate::provider::LlmProvider;
use crate::registry::ProviderProtocol;
use crate::token_refreshing::TokenRefreshingProvider;

/// Claude Pro/Max via `claude login` OAuth.
///
/// Token resolution order (same as upstream resolution, extended with an
/// explicit override for config-driven setups like LunaAI presets):
/// 1. `token_override` (e.g. preset `api_key`,
///    `claude setup-token` output,
/// 2. `ANTHROPIC_OAUTH_TOKEN` env var,
/// 3. the Claude Code credential store (macOS Keychain or
///    `~/.claude/.credentials.json`).
pub fn create_claude_oauth_provider(
    model: &str,
    cache_retention: CacheRetention,
    token_override: Option<&str>,
) -> Result<Arc<dyn LlmProvider>, LlmError> {
    let token = token_override
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            std::env::var("ANTHROPIC_OAUTH_TOKEN")
                .ok()
                .filter(|t| !t.trim().is_empty())
        })
        .or_else(anthropic_oauth::refresh_claude_oauth_token)
        .ok_or_else(|| LlmError::AuthFailed {
            provider: "anthropic_oauth".to_string(),
        })?;

    let mut config = RegistryProviderConfig::generic(
        ProviderProtocol::Anthropic,
        "anthropic_oauth",
        Some(SecretString::from(OAUTH_PLACEHOLDER.to_string())),
        String::new(),
        model,
    );
    config.oauth_token = Some(SecretString::from(token));
    config.cache_retention = cache_retention;

    tracing::info!(model = %model, "Using Anthropic OAuth provider (Claude subscription)");
    Ok(Arc::new(AnthropicOAuthProvider::new(&config)?))
}

/// True when a usable ChatGPT-mode Codex CLI login exists at the default
/// path (`~/.codex/auth.json` with `auth_mode: "chatgpt"`).
pub fn codex_cli_login_available() -> bool {
    codex_auth::load_codex_credentials(&codex_auth::default_codex_auth_path())
        .is_some_and(|c| c.is_chatgpt_mode)
}

/// ChatGPT Plus/Pro by reusing the Codex CLI login (`~/.codex/auth.json`).
///
/// Requires `auth_mode: "chatgpt"` in that file; API-key mode is rejected —
/// use LunaAI's plain `openai` backend for that. The provider refreshes the
/// OAuth token on 401 and persists it back to `auth.json`.
pub fn create_chatgpt_subscription_provider(
    model: &str,
    request_timeout_secs: u64,
) -> Result<Arc<dyn LlmProvider>, LlmError> {
    let credentials = codex_auth::load_codex_credentials(&codex_auth::default_codex_auth_path())
        .ok_or_else(|| LlmError::AuthFailed {
            provider: "codex_chatgpt".to_string(),
        })?;
    if !credentials.is_chatgpt_mode {
        return Err(LlmError::AuthFailed {
            provider: "codex_chatgpt".to_string(),
        });
    }

    tracing::info!(
        configured_model = %model,
        "Using Codex ChatGPT provider (Responses API) — model detection deferred to first call"
    );
    Ok(Arc::new(CodexChatGptProvider::with_lazy_model(
        credentials.base_url(),
        credentials.token,
        model,
        credentials.refresh_token.clone(),
        credentials.auth_path.clone(),
        request_timeout_secs,
    )?))
}

/// ChatGPT Plus/Pro with IronClaw's own OAuth sign-in (no Codex CLI needed).
///
/// First use runs the browser flow and caches the session under
/// `config.session_path` (default `~/.ironclaw/openai_codex_session.json`);
/// tokens are refreshed transparently afterwards.
pub async fn create_openai_codex_provider(
    config: OpenAiCodexConfig,
    request_timeout_secs: u64,
) -> Result<Arc<dyn LlmProvider>, LlmError> {
    let session_mgr = Arc::new(OpenAiCodexSessionManager::new(config.clone())?);
    session_mgr.ensure_authenticated().await?;
    let token = session_mgr.get_access_token().await?;

    let provider = Arc::new(OpenAiCodexProvider::new(
        &config.model,
        &config.api_base_url,
        token.expose_secret(),
        request_timeout_secs,
    )?);

    tracing::info!(
        "Using OpenAI Codex (Responses API, model: {}, base: {})",
        config.model,
        config.api_base_url,
    );
    Ok(Arc::new(TokenRefreshingProvider::new(
        provider,
        session_mgr,
    )))
}

/// Google AI Pro/Ultra via the Gemini CLI Cloud Code backend.
///
/// Reads credentials from `config.credentials_path` (default
/// `~/.gemini/oauth_creds.json`); first use opens a browser for OAuth login.
pub fn create_google_ai_pro_provider(
    config: GeminiOauthConfig,
) -> Result<Arc<dyn LlmProvider>, LlmError> {
    tracing::info!(model = %config.model, "Using Gemini OAuth provider (Google AI subscription)");
    Ok(Arc::new(GeminiOauthProvider::new(config)?))
}
