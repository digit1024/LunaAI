//! LLM configuration types.
//!
//! These types define the configuration for LLM providers. They are defined
//! here (in the `llm` module) so that the module is self-contained and can be
//! extracted into a standalone crate. Resolution logic (reading env vars,
//! settings) lives in `crate::config::llm`.

use std::path::PathBuf;

use secrecy::SecretString;

use crate::error::LlmConfigError;
use crate::paths::ironclaw_base_dir;
use crate::registry::ProviderProtocol;

/// Sentinel value used as `api_key` when only an OAuth token is present.
///
/// When we only have an OAuth token the provider factory in `llm/mod.rs`
/// checks for this value and routes to `AnthropicOAuthProvider`, so this
/// placeholder is never sent over the wire.
pub const OAUTH_PLACEHOLDER: &str = "oauth-placeholder";

/// Prompt cache retention policy for Anthropic.
///
/// Controls Anthropic prompt caching — both the explicit per-block
/// `cache_control` breakpoints (system prompt, last tool definition, last
/// message block) and the top-level automatic-caching marker.
/// - `None` — caching disabled, no `cache_control` emitted anywhere.
/// - `Short` — 5-minute TTL (default), `{"type": "ephemeral"}`, 1.25× write surcharge.
/// - `Long` — 1-hour TTL, `{"type": "ephemeral", "ttl": "1h"}`, 2× write surcharge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CacheRetention {
    /// No prompt caching.
    None,
    /// 5-minute TTL (default). Write cost: 1.25× base input.
    #[default]
    Short,
    /// 1-hour TTL. Write cost: 2× base input.
    Long,
}

impl CacheRetention {
    /// The Anthropic `cache_control` marker for this retention, usable both
    /// as a per-block breakpoint and as the request-level automatic-caching
    /// field. `None` when caching is disabled.
    pub(crate) fn cache_control_json(&self) -> Option<serde_json::Value> {
        match self {
            Self::None => Option::None,
            Self::Short => Some(serde_json::json!({"type": "ephemeral"})),
            Self::Long => Some(serde_json::json!({"type": "ephemeral", "ttl": "1h"})),
        }
    }
}

impl std::str::FromStr for CacheRetention {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "none" | "off" | "disabled" => Ok(Self::None),
            "short" | "5m" | "ephemeral" => Ok(Self::Short),
            "long" | "1h" => Ok(Self::Long),
            _ => Err(format!(
                "invalid cache retention '{}', expected one of: none, short, long",
                s
            )),
        }
    }
}

impl std::fmt::Display for CacheRetention {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::None => write!(f, "none"),
            Self::Short => write!(f, "short"),
            Self::Long => write!(f, "long"),
        }
    }
}

/// Resolved configuration for a registry-based provider.
///
/// This single struct replaces what used to be five separate config types
/// (`OpenAiDirectConfig`, `AnthropicDirectConfig`, `OllamaConfig`,
/// `OpenAiCompatibleConfig`, `TinfoilConfig`). The `protocol` field
/// determines which rig-core client constructor to use.
#[derive(Debug, Clone)]
pub struct RegistryProviderConfig {
    /// Which API protocol to use (determines the rig-core client).
    pub protocol: ProviderProtocol,
    /// Provider identifier (e.g., "groq", "openai", "tinfoil").
    pub provider_id: String,
    /// API key (optional for some providers like Ollama).
    /// For Anthropic OAuth, this is set to `OAUTH_PLACEHOLDER`.
    pub api_key: Option<SecretString>,
    /// Base URL for the API endpoint.
    pub base_url: String,
    /// Model identifier.
    pub model: String,
    /// Extra HTTP headers injected into every request.
    pub extra_headers: Vec<(String, String)>,
    /// OAuth token for providers that support Bearer auth (e.g. Anthropic via `claude login`).
    /// When set, the provider factory routes to the OAuth-specific provider implementation.
    pub oauth_token: Option<SecretString>,
    /// When true, route OpenAI-compatible traffic to the Codex ChatGPT
    /// Responses API provider instead of rig-core's Chat Completions path.
    pub is_codex_chatgpt: bool,
    /// OAuth refresh token for Codex ChatGPT token refresh.
    pub refresh_token: Option<SecretString>,
    /// Unix milliseconds at which `oauth_token` stops being valid, when known
    /// (Anthropic: the Claude Code store's `expiresAt`). `None` = unknown, and
    /// the token is used until the API rejects it.
    pub token_expires_at_ms: Option<u64>,
    /// Path to Codex auth.json for persisting refreshed tokens.
    pub auth_path: Option<PathBuf>,
    /// Prompt cache retention (Anthropic-specific).
    pub cache_retention: CacheRetention,
    /// Parameter names that this provider does not support (e.g., `["temperature"]`).
    /// Supported keys: `"temperature"`, `"max_tokens"`, `"stop_sequences"`, `"prompt_cache_key"`.
    /// Listed parameters are stripped from requests before sending to avoid 400 errors.
    pub unsupported_params: Vec<String>,
}

impl RegistryProviderConfig {
    /// Build a generic registry provider config with provider-specific
    /// optional knobs left at their neutral defaults.
    pub fn generic(
        protocol: ProviderProtocol,
        provider_id: impl Into<String>,
        api_key: Option<SecretString>,
        base_url: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            protocol,
            provider_id: provider_id.into(),
            api_key,
            base_url: base_url.into(),
            model: model.into(),
            extra_headers: Vec::new(),
            oauth_token: None,
            is_codex_chatgpt: false,
            refresh_token: None,
            token_expires_at_ms: None,
            auth_path: None,
            cache_retention: CacheRetention::None,
            unsupported_params: Vec::new(),
        }
    }

    pub fn with_extra_headers(mut self, extra_headers: Vec<(String, String)>) -> Self {
        self.extra_headers = extra_headers;
        self
    }

    pub fn with_unsupported_params(mut self, unsupported_params: Vec<String>) -> Self {
        self.unsupported_params = unsupported_params;
        self
    }
}

/// Configuration for OpenAI Codex (ChatGPT subscription OAuth).
#[derive(Debug, Clone)]
pub struct OpenAiCodexConfig {
    /// Model to use (default: "gpt-5.5"). Must be a model the ChatGPT account
    /// is entitled to: codex-only slugs like `gpt-5.3-codex` work with an
    /// API-key Codex account but the subscription backend rejects them with
    /// HTTP 400, and this provider is subscription-only.
    pub model: String,
    /// OAuth authorization server (default: "https://auth.openai.com").
    pub auth_endpoint: String,
    /// Responses API base URL (default: "https://chatgpt.com/backend-api/codex").
    pub api_base_url: String,
    /// OAuth client ID (default: OpenAI's public Codex client).
    pub client_id: String,
    /// Path to session file (default: ~/.ironclaw/openai_codex_session.json).
    pub session_path: PathBuf,
    /// Seconds before expiry to proactively refresh (default: 300).
    pub token_refresh_margin_secs: u64,
    /// Parameter names suppressed from outbound Responses API requests.
    pub unsupported_params: Vec<String>,
}

impl Default for OpenAiCodexConfig {
    fn default() -> Self {
        Self {
            model: "gpt-5.5".to_string(),
            auth_endpoint: "https://auth.openai.com".to_string(),
            api_base_url: "https://chatgpt.com/backend-api/codex".to_string(),
            client_id: "app_EMoamEEZ73f0CkXaXp7hrann".to_string(),
            session_path: ironclaw_base_dir().join("openai_codex_session.json"),
            token_refresh_margin_secs: 300,
            unsupported_params: Vec::new(),
        }
    }
}

impl OpenAiCodexConfig {
    /// Build a Codex config from already-resolved overrides, falling back to
    /// crate defaults for any field the caller leaves as `None`. Callers
    /// (the binary) own env / settings precedence and SSRF validation; this
    /// helper centralises the default values inside the crate.
    pub fn build(
        model: Option<String>,
        auth_endpoint: Option<String>,
        api_base_url: Option<String>,
        client_id: Option<String>,
        session_path: Option<PathBuf>,
        token_refresh_margin_secs: Option<u64>,
    ) -> Self {
        let defaults = Self::default();
        Self {
            model: model.unwrap_or(defaults.model),
            auth_endpoint: auth_endpoint.unwrap_or(defaults.auth_endpoint),
            api_base_url: api_base_url.unwrap_or(defaults.api_base_url),
            client_id: client_id.unwrap_or(defaults.client_id),
            session_path: session_path.unwrap_or(defaults.session_path),
            token_refresh_margin_secs: token_refresh_margin_secs
                .unwrap_or(defaults.token_refresh_margin_secs),
            unsupported_params: defaults.unsupported_params,
        }
    }
}

/// Configuration for AWS Bedrock (native Converse API).
#[derive(Debug, Clone)]
pub struct BedrockConfig {
    /// AWS region (e.g. "us-east-1").
    pub region: String,
    /// Bedrock model ID (e.g. "anthropic.claude-opus-4-6-v1").
    pub model: String,
    /// Cross-region inference prefix: "us", "eu", "apac", "global", or None.
    pub cross_region: Option<String>,
    /// AWS named profile (for SSO / assume-role workflows).
    pub profile: Option<String>,
}

impl BedrockConfig {
    /// Default region used when none is configured.
    pub const DEFAULT_REGION: &'static str = "us-east-1";

    /// Valid cross-region inference prefixes accepted by Bedrock.
    pub const VALID_CROSS_REGION_PREFIXES: &'static [&'static str] =
        &["us", "eu", "apac", "global"];

    /// Build a Bedrock config from already-resolved overrides.
    ///
    /// - `region` falls back to [`Self::DEFAULT_REGION`] when `None`.
    /// - `model` is required (returns [`LlmConfigError::MissingRequired`] when `None`).
    /// - `cross_region`, when set, is validated against
    ///   [`Self::VALID_CROSS_REGION_PREFIXES`].
    pub fn build(
        region: Option<String>,
        model: Option<String>,
        cross_region: Option<String>,
        profile: Option<String>,
    ) -> Result<Self, LlmConfigError> {
        let region = region.unwrap_or_else(|| Self::DEFAULT_REGION.to_string());
        let model = model.ok_or_else(|| LlmConfigError::MissingRequired {
            key: "BEDROCK_MODEL".to_string(),
            hint: "Set BEDROCK_MODEL or selected_model when LLM_BACKEND=bedrock".to_string(),
        })?;
        if let Some(ref cr) = cross_region
            && !Self::VALID_CROSS_REGION_PREFIXES.contains(&cr.as_str())
        {
            return Err(LlmConfigError::InvalidValue {
                key: "BEDROCK_CROSS_REGION".to_string(),
                message: format!(
                    "'{}' is not valid, expected one of: {}",
                    cr,
                    Self::VALID_CROSS_REGION_PREFIXES.join(", ")
                ),
            });
        }
        Ok(Self {
            region,
            model,
            cross_region,
            profile,
        })
    }
}

/// Default per-request LLM HTTP timeout in seconds.
///
/// This is the total timeout for one-shot requests and the headers-to-first-
/// semantic-progress / idle-progress timeout for streaming requests. Streaming
/// clients do not impose this as a total wall-clock cap: healthy model output
/// can continue beyond one timeout while semantic progress keeps arriving.
pub const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 60;

/// Cap on the TCP/TLS handshake for an LLM HTTP request. A cold or black-holed
/// socket fails fast here instead of hanging until the total request timeout.
pub const CONNECT_TIMEOUT_SECS: u64 = 10;

/// TCP keepalive probe interval. Surfaces a peer that died while a pooled socket
/// sat idle, rather than hanging on the next use of a half-open connection.
pub const TCP_KEEPALIVE_SECS: u64 = 30;

/// Max idle time a pooled connection is kept before being dropped. This exceeds
/// the keepalive interval so a pooled socket can be probed before eviction.
pub const POOL_IDLE_TIMEOUT_SECS: u64 = 90;

/// Request timeout for short auxiliary HTTP calls (OAuth token exchange,
/// session/credential refresh) that are not turn-model streams. These are quick
/// request/response round-trips, so they use a tighter budget than a model call.
pub const AUXILIARY_REQUEST_TIMEOUT_SECS: u64 = 30;

/// Request timeout for audio transcription calls. Transcription has a longer
/// budget than the short auxiliary calls because large audio uploads need more
/// time to complete.
pub const TRANSCRIPTION_REQUEST_TIMEOUT_SECS: u64 = 120;

/// Base reqwest builder carrying the transport hygiene every LLM HTTP client
/// shares: a connect-handshake cap, TCP keepalive, and a bounded idle
/// connection pool.
///
/// This is the single source of truth for those settings — providers must
/// build their client from this rather than re-applying the values inline, so
/// the policy can only ever change in one place. Callers chain any site-specific
/// options (`.redirect`, `.resolve_to_addrs`, `.default_headers`, …) onto the
/// returned builder.
fn hardened_client_builder_base() -> reqwest::ClientBuilder {
    use std::time::Duration;
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(CONNECT_TIMEOUT_SECS))
        .tcp_keepalive(Duration::from_secs(TCP_KEEPALIVE_SECS))
        .pool_idle_timeout(Duration::from_secs(POOL_IDLE_TIMEOUT_SECS))
}

/// Hardened client builder for one-shot requests with a total wall-clock
/// timeout in addition to the shared transport bounds.
pub fn hardened_client_builder(request_timeout_secs: u64) -> reqwest::ClientBuilder {
    use std::time::Duration;
    hardened_client_builder_base().timeout(Duration::from_secs(request_timeout_secs))
}

/// Hardened client builder for streaming responses whose health is measured by
/// time-to-first-response and inter-event idle time rather than total wall time.
/// The caller must apply those two bounds explicitly; a total request timeout
/// would abort a healthy model that keeps producing output for a long answer.
pub(crate) fn hardened_streaming_client_builder() -> reqwest::ClientBuilder {
    hardened_client_builder_base()
}
#[derive(Debug, Clone)]
pub struct NearAiConfig {
    /// Model to use (e.g., "claude-3-5-sonnet-20241022", "gpt-4o")
    pub model: String,
    /// Cheap/fast model for lightweight tasks (heartbeat, routing, evaluation).
    pub cheap_model: Option<String>,
    /// Base URL for the NEAR AI API.
    pub base_url: String,
    /// API key for NEAR AI Cloud.
    pub api_key: Option<SecretString>,
    /// Optional fallback model for failover.
    pub fallback_model: Option<String>,
    /// Maximum number of retries for transient errors (default: 3).
    pub max_retries: u32,
    /// Consecutive failures before circuit breaker opens. None = disabled.
    pub circuit_breaker_threshold: Option<u32>,
    /// Seconds the circuit stays open before probing (default: 30).
    pub circuit_breaker_recovery_secs: u64,
    /// Enable in-memory response caching. Default: false.
    pub response_cache_enabled: bool,
    /// TTL in seconds for cached responses (default: 3600).
    pub response_cache_ttl_secs: u64,
    /// Max cached responses before LRU eviction (default: 1000).
    pub response_cache_max_entries: usize,
    /// Cooldown duration in seconds for failover (default: 300).
    pub failover_cooldown_secs: u64,
    /// Consecutive failures before failover cooldown (default: 3).
    pub failover_cooldown_threshold: u32,
    /// Enable cascade mode for smart routing. Default: true.
    pub smart_routing_cascade: bool,
    /// Parameter names that NEAR AI does not support (currently only
    /// `"prompt_cache_key"` is honored here — see `nearai_chat.rs`).
    /// Listed parameters are stripped from requests before sending.
    pub unsupported_params: Vec<String>,
}

impl NearAiConfig {
    /// Create a minimal config suitable for listing available models.
    ///
    /// Reads `NEARAI_API_KEY` from the environment and selects the
    /// appropriate base URL (cloud-api when API key is present,
    /// private.near.ai for session-token auth).
    pub(crate) fn for_model_discovery() -> Self {
        let api_key = crate::env_helpers::env_or_override("NEARAI_API_KEY")
            .filter(|k| !k.is_empty())
            .map(SecretString::from);

        let default_base = if api_key.is_some() {
            "https://cloud-api.near.ai"
        } else {
            "https://private.near.ai"
        };
        let base_url = crate::env_helpers::env_or_override("NEARAI_BASE_URL")
            .unwrap_or_else(|| default_base.to_string());

        Self {
            model: String::new(),
            cheap_model: None,
            base_url,
            api_key,
            fallback_model: None,
            max_retries: 3,
            circuit_breaker_threshold: None,
            circuit_breaker_recovery_secs: 30,
            response_cache_enabled: false,
            response_cache_ttl_secs: 3600,
            response_cache_max_entries: 1000,
            failover_cooldown_secs: 300,
            failover_cooldown_threshold: 3,
            smart_routing_cascade: true,
            unsupported_params: Vec::new(),
        }
    }
}

/// Configuration for Gemini OAuth integration.
///
/// Extended generation config parameters (topP, topK, seed, etc.) are read from
/// environment variables at request time:
/// - `GEMINI_TOP_P` — nucleus sampling (0.0–1.0)
/// - `GEMINI_TOP_K` — top-k sampling (integer)
/// - `GEMINI_SEED` — deterministic generation seed
/// - `GEMINI_PRESENCE_PENALTY` — presence penalty (-2.0–2.0)
/// - `GEMINI_FREQUENCY_PENALTY` — frequency penalty (-2.0–2.0)
/// - `GEMINI_RESPONSE_MIME_TYPE` — e.g. "application/json"
/// - `GEMINI_RESPONSE_JSON_SCHEMA` — JSON schema string for structured output
/// - `GEMINI_CACHED_CONTENT` — cached content resource name
/// - `GEMINI_CLI_CUSTOM_HEADERS` — custom headers (key:value,key:value)
/// - `GOOGLE_GENAI_API_VERSION` — API version (default: v1beta)
/// - `GEMINI_API_KEY` — optional API key for non-OAuth auth mode
/// - `GEMINI_API_KEY_AUTH_MECHANISM` — "x-goog-api-key" (default) or "bearer"
#[derive(Debug, Clone)]
pub struct GeminiOauthConfig {
    pub model: String,
    pub credentials_path: PathBuf,
}

impl GeminiOauthConfig {
    /// Default model used when none is configured.
    pub const DEFAULT_MODEL: &'static str = "gemini-2.5-flash";

    pub fn default_credentials_path() -> PathBuf {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".gemini")
            .join("oauth_creds.json")
    }

    /// Build a Gemini OAuth config from already-resolved overrides.
    ///
    /// Falls back to [`Self::DEFAULT_MODEL`] and
    /// [`Self::default_credentials_path`] when their respective overrides
    /// are absent.
    pub fn build(model: Option<String>, credentials_path: Option<PathBuf>) -> Self {
        Self {
            model: model.unwrap_or_else(|| Self::DEFAULT_MODEL.to_string()),
            credentials_path: credentials_path.unwrap_or_else(Self::default_credentials_path),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Transport budgets must leave room for connection setup and keep pooled
    /// sockets alive long enough to receive their keepalive probe.
    #[test]
    fn client_timeout_consts_preserve_transport_ordering() {
        const {
            assert!(CONNECT_TIMEOUT_SECS < DEFAULT_REQUEST_TIMEOUT_SECS);
            assert!(CONNECT_TIMEOUT_SECS < AUXILIARY_REQUEST_TIMEOUT_SECS);
            assert!(CONNECT_TIMEOUT_SECS < TRANSCRIPTION_REQUEST_TIMEOUT_SECS);
            assert!(TCP_KEEPALIVE_SECS < POOL_IDLE_TIMEOUT_SECS);
        }
    }

    /// The shared hardened builder must construct a client successfully with the
    /// default request timeout. reqwest exposes no builder-field readback, so
    /// this asserts a successful build (the four settings are applied
    /// unconditionally by construction in `hardened_client_builder`).
    #[test]
    fn hardened_client_builder_builds_successfully() {
        let result = hardened_client_builder(DEFAULT_REQUEST_TIMEOUT_SECS).build();
        assert!(
            result.is_ok(),
            "hardened_client_builder must build a client: {:?}",
            result.err()
        );
    }

    #[test]
    fn bedrock_build_applies_default_region() {
        let cfg = BedrockConfig::build(None, Some("model-x".to_string()), None, None)
            .expect("model is set");
        assert_eq!(cfg.region, BedrockConfig::DEFAULT_REGION);
        assert_eq!(cfg.model, "model-x");
        assert!(cfg.cross_region.is_none());
        assert!(cfg.profile.is_none());
    }

    #[test]
    fn bedrock_build_requires_model() {
        let err = BedrockConfig::build(Some("us-west-2".into()), None, None, None)
            .expect_err("model is required");
        assert!(matches!(
            err,
            LlmConfigError::MissingRequired { ref key, .. } if key == "BEDROCK_MODEL"
        ));
    }

    #[test]
    fn bedrock_build_validates_cross_region() {
        for ok in BedrockConfig::VALID_CROSS_REGION_PREFIXES {
            let cfg =
                BedrockConfig::build(None, Some("model".into()), Some((*ok).to_string()), None)
                    .expect("valid prefix");
            assert_eq!(cfg.cross_region.as_deref(), Some(*ok));
        }

        let err = BedrockConfig::build(None, Some("model".into()), Some("ap".to_string()), None)
            .expect_err("'ap' is not a valid prefix");
        assert!(matches!(
            err,
            LlmConfigError::InvalidValue { ref key, .. } if key == "BEDROCK_CROSS_REGION"
        ));
    }

    #[test]
    fn gemini_oauth_build_applies_defaults() {
        let cfg = GeminiOauthConfig::build(None, None);
        assert_eq!(cfg.model, GeminiOauthConfig::DEFAULT_MODEL);
        assert_eq!(
            cfg.credentials_path,
            GeminiOauthConfig::default_credentials_path()
        );

        let cfg = GeminiOauthConfig::build(
            Some("gemini-foo".into()),
            Some(PathBuf::from("/tmp/creds.json")),
        );
        assert_eq!(cfg.model, "gemini-foo");
        assert_eq!(cfg.credentials_path, PathBuf::from("/tmp/creds.json"));
    }

    #[test]
    fn openai_codex_build_applies_defaults() {
        let cfg = OpenAiCodexConfig::build(None, None, None, None, None, None);
        let defaults = OpenAiCodexConfig::default();
        assert_eq!(cfg.model, defaults.model);
        assert_eq!(cfg.auth_endpoint, defaults.auth_endpoint);
        assert_eq!(cfg.api_base_url, defaults.api_base_url);
        assert_eq!(cfg.client_id, defaults.client_id);
        assert_eq!(cfg.session_path, defaults.session_path);
        assert_eq!(
            cfg.token_refresh_margin_secs,
            defaults.token_refresh_margin_secs
        );
    }

    #[test]
    fn openai_codex_build_overrides_take_precedence() {
        let cfg = OpenAiCodexConfig::build(
            Some("gpt-overridden".into()),
            Some("https://auth.example".into()),
            Some("https://api.example".into()),
            Some("client-z".into()),
            Some(PathBuf::from("/tmp/sess.json")),
            Some(60),
        );
        assert_eq!(cfg.model, "gpt-overridden");
        assert_eq!(cfg.auth_endpoint, "https://auth.example");
        assert_eq!(cfg.api_base_url, "https://api.example");
        assert_eq!(cfg.client_id, "client-z");
        assert_eq!(cfg.session_path, PathBuf::from("/tmp/sess.json"));
        assert_eq!(cfg.token_refresh_margin_secs, 60);
    }
}
