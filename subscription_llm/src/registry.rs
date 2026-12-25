//! Trimmed copy of `ironclaw_llm::registry` (ProviderProtocol only).
//! Vendored from ironclaw (MIT OR Apache-2.0) — see VENDORED.md.

use serde::{Deserialize, Serialize};

/// Determines which provider constructor to use. Most variants identify
/// a rig-core client; the trailing four (`Bedrock`, `OpenAiCodex`,
/// `GeminiOauth`, `NearAi`) identify dedicated provider implementations
/// that don't fit the OpenAI-compat shape and have their own typed
/// config struct on [`crate::config`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderProtocol {
    /// OpenAI Chat Completions API (`/v1/chat/completions`).
    /// Used by: OpenAI, Tinfoil, Groq, NVIDIA NIM, OpenRouter, etc.
    OpenAiCompletions,
    /// Anthropic Messages API.
    Anthropic,
    /// Ollama API (OpenAI-ish, no API key required).
    Ollama,
    /// GitHub Copilot API (OpenAI-compatible with token exchange).
    GithubCopilot,
    /// DeepSeek API. Routes through rig-core's dedicated DeepSeek client,
    /// which round-trips `reasoning_content` for thinking-mode models —
    /// the generic OpenAI client strips it. (#3201)
    DeepSeek,
    /// Google Gemini native API. Routes through rig-core's dedicated Gemini
    /// client, which round-trips `thought_signature` on tool calls —
    /// the OpenAI-compat shim strips it. (#3225)
    Gemini,
    /// OpenRouter (multi-model gateway). Routes through rig-core's dedicated
    /// OpenRouter client, which round-trips `reasoning`, `reasoning_details`
    /// (Summary / Encrypted / Text), and per-tool-call signatures —
    /// the generic OpenAI client strips all of them, breaking thinking-mode
    /// tool calling on every reasoning model OpenRouter exposes (Claude with
    /// thinking, OpenAI o-series, DeepSeek-R1, Gemini 2.5+, Qwen QwQ, …).
    OpenRouter,
    /// AWS Bedrock native Converse API (via `aws-sdk-bedrockruntime`).
    /// Reads its config from [`crate::config::LlmConfig::bedrock`].
    /// Feature-gated behind `--features bedrock`.
    Bedrock,
    /// OpenAI Codex Responses API (ChatGPT subscription OAuth).
    /// Reads its config from [`crate::config::LlmConfig::openai_codex`].
    ///
    /// Wire name is `"openai_codex"` (matches the backend identifier
    /// used by `LlmConfig::backend` and the gateway adapter field) —
    /// the snake_case derivation `"open_ai_codex"` is also accepted as
    /// an alias for forward compatibility.
    #[serde(rename = "openai_codex", alias = "open_ai_codex")]
    OpenAiCodex,
    /// Gemini OAuth via Cloud Code API (`generativelanguage.googleapis.com`
    /// or `cloudcode-pa.googleapis.com` depending on model).
    /// Reads its config from [`crate::config::LlmConfig::gemini_oauth`].
    GeminiOauth,
    /// NEAR AI Chat Completions with session-token or API-key auth.
    /// Reads its config from [`crate::config::LlmConfig::nearai`].
    ///
    /// Wire name is `"nearai"` (matches the historical backend
    /// identifier and gateway adapter string) — the snake_case
    /// derivation `"near_ai"` is also accepted as an alias.
    #[serde(rename = "nearai", alias = "near_ai")]
    NearAi,
}

impl ProviderProtocol {
    /// Returns true for protocols whose runtime configuration lives in a
    /// dedicated `LlmConfig` field rather than `LlmConfig::provider`
    /// (`RegistryProviderConfig`).
    ///
    /// Used by the resolver to decide which sub-config to populate, and by
    /// the wizard to recognise non-OpenAI-shape backends without matching
    /// on backend strings.
    pub fn has_dedicated_config(self) -> bool {
        matches!(
            self,
            Self::Bedrock | Self::OpenAiCodex | Self::GeminiOauth | Self::NearAi
        )
    }
}
