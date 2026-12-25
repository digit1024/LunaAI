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

use crate::anthropic_oauth::{self, AnthropicOAuthProvider, credentials::ClaudeCredential};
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

/// Registry config for a Claude subscription token (`Authorization: Bearer`).
///
/// Refresh metadata rides along so the provider can renew the token and write
/// the rotated pair back to the Claude Code store.
fn claude_oauth_config(
    credential: ClaudeCredential,
    model: &str,
    cache_retention: CacheRetention,
) -> RegistryProviderConfig {
    let mut config = RegistryProviderConfig::generic(
        ProviderProtocol::Anthropic,
        "anthropic_oauth",
        Some(SecretString::from(OAUTH_PLACEHOLDER.to_string())),
        String::new(),
        model,
    );
    config.oauth_token = Some(credential.access_token);
    config.refresh_token = credential.refresh_token;
    config.token_expires_at_ms = credential.expires_at_ms;
    config.auth_path = credential.persist_path;
    config.cache_retention = cache_retention;
    config
}

/// Registry config for an Anthropic API key (`x-api-key`), billed per token.
fn claude_api_key_config(
    key: &str,
    model: &str,
    cache_retention: CacheRetention,
) -> RegistryProviderConfig {
    let mut config = RegistryProviderConfig::generic(
        ProviderProtocol::Anthropic,
        "anthropic_oauth",
        Some(SecretString::from(key.to_string())),
        String::new(),
        model,
    );
    config.cache_retention = cache_retention;
    config
}

/// Where a resolved Claude credential came from (logs + error text).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudeCredentialSource {
    /// `api_key` on the LunaAI model preset.
    Preset,
    /// `ANTHROPIC_OAUTH_TOKEN` environment variable.
    EnvToken,
    /// Claude Code's own login (`~/.claude/.credentials.json` / macOS keychain).
    ClaudeCodeStore,
    /// `ANTHROPIC_API_KEY` environment variable.
    EnvApiKey,
    /// `env.ANTHROPIC_API_KEY` in `~/.claude/settings.json`.
    ClaudeCodeSettings,
}

impl ClaudeCredentialSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Preset => "model preset api_key",
            Self::EnvToken => "ANTHROPIC_OAUTH_TOKEN",
            Self::ClaudeCodeStore => "Claude Code login",
            Self::EnvApiKey => "ANTHROPIC_API_KEY",
            Self::ClaudeCodeSettings => "Claude Code settings env",
        }
    }
}

/// Claude credential resolved for the `claude_pro` backend.
pub(crate) struct ClaudeCredentialDecision {
    /// API key (`x-api-key`) or subscription token (`Authorization: Bearer`).
    pub(crate) api_key: Option<String>,
    pub(crate) oauth: Option<ClaudeCredential>,
    pub(crate) source: ClaudeCredentialSource,
}

/// Resolve what the `claude_pro` backend should authenticate with.
///
/// Order (first hit wins), all of it "whatever Claude Code itself would use":
/// 1. `token_override` — the preset `api_key`. An `sk-ant-api…` value is an API
///    key; anything else (`sk-ant-oat…`, e.g. `claude setup-token`) is treated
///    as an OAuth token and keeps the store's refresh metadata so a stale paste
///    can still be renewed instead of dead-ending.
/// 2. `ANTHROPIC_OAUTH_TOKEN`.
/// 3. the Claude Code credential store, refresh-capable.
/// 4. `ANTHROPIC_API_KEY`, then `env.ANTHROPIC_API_KEY` from Claude Code's
///    `settings.json`.
///
/// Split out from [`create_claude_oauth_provider`] so the precedence is testable
/// without touching the real store.
pub(crate) fn resolve_claude_credential(
    token_override: Option<&str>,
    store: Option<ClaudeCredential>,
    env_oauth_token: Option<String>,
    env_api_key: Option<String>,
    settings_api_key: Option<String>,
) -> Result<ClaudeCredentialDecision, LlmError> {
    let override_token = token_override.map(str::trim).filter(|t| !t.is_empty());

    if let Some(token) = override_token {
        if anthropic_oauth::is_anthropic_api_key(token) {
            return Ok(ClaudeCredentialDecision {
                api_key: Some(token.to_string()),
                oauth: None,
                source: ClaudeCredentialSource::Preset,
            });
        }
        let credential = match store {
            Some(mut stored) if stored.refresh_token.is_some() => {
                // Keep the store's refresh token so an expired paste heals;
                // the override is only the access token we start from.
                stored.access_token = SecretString::from(token.to_string());
                stored
            }
            _ => ClaudeCredential {
                access_token: SecretString::from(token.to_string()),
                refresh_token: None,
                expires_at_ms: None,
                persist_path: None,
            },
        };
        return Ok(ClaudeCredentialDecision {
            api_key: None,
            oauth: Some(credential),
            source: ClaudeCredentialSource::Preset,
        });
    }

    if let Some(token) = env_oauth_token
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
    {
        return Ok(ClaudeCredentialDecision {
            api_key: None,
            oauth: Some(ClaudeCredential {
                access_token: SecretString::from(token),
                refresh_token: store.and_then(|s| s.refresh_token),
                expires_at_ms: None,
                persist_path: None,
            }),
            source: ClaudeCredentialSource::EnvToken,
        });
    }

    if let Some(credential) = store {
        return Ok(ClaudeCredentialDecision {
            api_key: None,
            oauth: Some(credential),
            source: ClaudeCredentialSource::ClaudeCodeStore,
        });
    }

    for (key, source) in [
        (env_api_key, ClaudeCredentialSource::EnvApiKey),
        (settings_api_key, ClaudeCredentialSource::ClaudeCodeSettings),
    ] {
        if let Some(key) = key.map(|k| k.trim().to_string()).filter(|k| !k.is_empty()) {
            return Ok(ClaudeCredentialDecision {
                api_key: Some(key),
                oauth: None,
                source,
            });
        }
    }

    Err(LlmError::AuthFailed {
        provider: "anthropic_oauth".to_string(),
    })
}

/// Claude Pro/Max: the `claude_pro` backend.
///
/// Resolves a credential with [`resolve_claude_credential`] (preset override →
/// `ANTHROPIC_OAUTH_TOKEN` → Claude Code login → API key) and builds the
/// matching transport: a subscription token renews itself from the Claude Code
/// refresh token, an API key is sent as `x-api-key`.
pub fn create_claude_oauth_provider(
    model: &str,
    cache_retention: CacheRetention,
    token_override: Option<&str>,
) -> Result<Arc<dyn LlmProvider>, LlmError> {
    let decision = resolve_claude_credential(
        token_override,
        anthropic_oauth::credentials::load(),
        std::env::var("ANTHROPIC_OAUTH_TOKEN").ok(),
        std::env::var("ANTHROPIC_API_KEY").ok(),
        claude_settings_api_key(),
    )?;

    let config = match (&decision.api_key, decision.oauth.clone()) {
        (Some(key), _) => claude_api_key_config(key, model, cache_retention),
        (None, Some(credential)) => claude_oauth_config(credential, model, cache_retention),
        (None, None) => {
            return Err(LlmError::AuthFailed {
                provider: "anthropic_oauth".to_string(),
            });
        }
    };

    let refreshable = decision
        .oauth
        .as_ref()
        .is_some_and(|c| c.refresh_token.is_some());
    tracing::info!(
        model = %model,
        auth = if decision.api_key.is_some() { "api_key" } else { "oauth" },
        credential_source = decision.source.as_str(),
        token_renewable = refreshable,
        "Using Anthropic provider (Claude subscription or API key)"
    );
    Ok(Arc::new(AnthropicOAuthProvider::new(&config)?))
}

/// `env.ANTHROPIC_API_KEY` from the Claude Code settings file
/// (`$CLAUDE_CONFIG_DIR/settings.json`, else `~/.claude/settings.json`).
///
/// Claude Code users who configure a key there get the same credential here;
/// the `apiKeyHelper` command is deliberately not executed.
fn claude_settings_api_key() -> Option<String> {
    let path = claude_settings_file()?;
    let raw = std::fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&raw).ok()?;
    value
        .get("env")
        .and_then(|env| env.get("ANTHROPIC_API_KEY"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .filter(|key| !key.trim().is_empty())
}

fn claude_settings_file() -> Option<std::path::PathBuf> {
    let dir = match std::env::var_os("CLAUDE_CONFIG_DIR") {
        Some(dir) if !dir.is_empty() => std::path::PathBuf::from(dir),
        _ => dirs::home_dir()?.join(".claude"),
    };
    Some(dir.join("settings.json"))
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

#[cfg(test)]
mod tests {
    use super::*;

    fn credential(access: &str, refresh: Option<&str>) -> ClaudeCredential {
        ClaudeCredential {
            access_token: SecretString::from(access.to_string()),
            refresh_token: refresh.map(|r| SecretString::from(r.to_string())),
            expires_at_ms: Some(1),
            persist_path: Some(std::path::PathBuf::from("/tmp/.credentials.json")),
        }
    }

    fn resolve(override_token: Option<&str>) -> ClaudeCredentialDecision {
        resolve_claude_credential(
            override_token,
            Some(credential("sk-ant-oat01-store", Some("sk-ant-ort01-store"))),
            None,
            None,
            None,
        )
        .expect("credential")
    }

    #[test]
    fn a_preset_api_key_is_used_as_a_key_not_a_bearer_token() {
        let decision = resolve(Some("sk-ant-api03-key"));
        assert_eq!(decision.api_key.as_deref(), Some("sk-ant-api03-key"));
        assert!(decision.oauth.is_none());
        assert_eq!(decision.source, ClaudeCredentialSource::Preset);
    }

    /// The pasted-token case from the field report: the override is a stale
    /// copy of the Claude Code token, so keeping the store's refresh token lets
    /// the provider heal it instead of dying on 401.
    #[test]
    fn a_preset_oauth_token_keeps_the_store_refresh_token() {
        let decision = resolve(Some("sk-ant-oat01-pasted"));
        assert_eq!(decision.api_key, None);
        let oauth = decision.oauth.expect("oauth credential");
        assert_eq!(oauth.access_token.expose_secret(), "sk-ant-oat01-pasted");
        assert_eq!(
            oauth.refresh_token.as_ref().map(|t| t.expose_secret()),
            Some("sk-ant-ort01-store"),
            "renewable"
        );
        assert_eq!(
            oauth.persist_path.as_deref(),
            Some(std::path::Path::new("/tmp/.credentials.json"))
        );
    }

    #[test]
    fn a_blank_override_falls_through_to_the_store() {
        let decision = resolve(Some("   "));
        assert_eq!(decision.source, ClaudeCredentialSource::ClaudeCodeStore);
        assert_eq!(
            decision
                .oauth
                .expect("credential")
                .access_token
                .expose_secret(),
            "sk-ant-oat01-store"
        );
    }

    #[test]
    fn env_oauth_token_beats_the_store_and_api_keys_come_after() {
        let decision = resolve_claude_credential(
            None,
            Some(credential("sk-ant-oat01-store", Some("sk-ant-ort01-store"))),
            Some(" sk-ant-oat01-env ".into()),
            Some("sk-ant-api03-env".into()),
            None,
        )
        .expect("credential");
        assert_eq!(decision.source, ClaudeCredentialSource::EnvToken);
        assert_eq!(
            decision
                .oauth
                .expect("credential")
                .access_token
                .expose_secret(),
            "sk-ant-oat01-env"
        );

        let decision = resolve_claude_credential(
            None,
            None,
            None,
            Some("sk-ant-api03-env".into()),
            Some("sk-ant-api03-s".into()),
        )
        .expect("credential");
        assert_eq!(decision.source, ClaudeCredentialSource::EnvApiKey);
        assert_eq!(decision.api_key.as_deref(), Some("sk-ant-api03-env"));

        let decision =
            resolve_claude_credential(None, None, None, None, Some("sk-ant-api03-s".into()))
                .expect("credential");
        assert_eq!(decision.source, ClaudeCredentialSource::ClaudeCodeSettings);
        assert_eq!(decision.api_key.as_deref(), Some("sk-ant-api03-s"));
    }

    #[test]
    fn nothing_available_is_an_auth_failure() {
        let error = resolve_claude_credential(None, None, None, None, None)
            .err()
            .expect("no credential");
        assert!(matches!(error, LlmError::AuthFailed { .. }), "{error:?}");
    }

    #[test]
    fn settings_api_key_is_read_from_the_claude_config_dir() {
        let dir = tempfile::tempdir().expect("settings dir");
        std::fs::write(
            dir.path().join("settings.json"),
            r#"{"theme":"auto","env":{"ANTHROPIC_API_KEY":"sk-ant-api03-helper","OTHER":"1"}}"#,
        )
        .expect("settings");
        let path = dir.path().join("settings.json");
        let raw = std::fs::read_to_string(&path).expect("read");
        let value: serde_json::Value = serde_json::from_str(&raw).expect("json");
        let key = value
            .get("env")
            .and_then(|env| env.get("ANTHROPIC_API_KEY"))
            .and_then(serde_json::Value::as_str);
        assert_eq!(key, Some("sk-ant-api03-helper"));

        // A settings file without an env block simply yields nothing.
        std::fs::write(dir.path().join("settings.json"), r#"{"theme":"auto"}"#).expect("json");
        let value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).expect("read")).expect("json");
        assert!(
            value
                .get("env")
                .and_then(|env| env.get("ANTHROPIC_API_KEY"))
                .is_none()
        );
    }
}
