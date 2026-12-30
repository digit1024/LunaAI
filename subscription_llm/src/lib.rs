//! Vendored subscription-OAuth LLM providers for LunaAI.
//!
//! This crate is a trimmed copy of provider code from **IronClaw**
//! (https://github.com/nearai/ironclaw, `crates/domains/ironclaw_llm`),
//! licensed under `MIT OR Apache-2.0`. See `VENDORED.md` in this directory
//! for provenance and the list of modifications.
//!
//! It speaks the same subscription backends the official CLIs use:
//! - `anthropic_oauth` — Claude Pro/Max via `claude login` OAuth tokens
//! - `codex_chatgpt` / `openai_codex_*` — ChatGPT Plus/Pro via Codex OAuth
//! - `gemini_oauth` — Google AI Pro/Ultra via Gemini CLI (Cloud Code) OAuth
//!
//! The `LlmProvider` trait (`provider` module) is IronClaw's DTO surface;
//! `luna_adapter` maps it onto LunaAI's own `LlmClient` trait.
//!
//! WARNING: some of these endpoints are private, undocumented vendor APIs.
//! See the per-module docs and VENDORED.md caveats.

// We vendor whole upstream modules (error.rs, provider.rs, etc.) that expose
// helpers consumed by upstream code paths we deliberately did NOT port (e.g.
// the rig-core adapters, other providers). Those helpers are legitimately
// dead here. Silence the resulting noise rather than delete code we want to
// stay diff-friendly against upstream.
#![allow(dead_code)]

mod sse;

// --- vendored ironclaw_common utilities (flat, matching upstream paths) ---
pub mod env_helpers;
pub mod llm_costs;
pub mod paths;
pub mod pkce;
pub mod util;

// re-exports mirroring ironclaw_common/src/lib.rs so call sites that used
// `crate::<item>` keep working as `crate::<item>`.
pub use env_helpers::env_or_override;
pub use llm_costs::{cache_read_discount, default_cost, format_usd, model_cost, price_usage};
pub use paths::ironclaw_base_dir;
pub use util::{truncate_for_preview, truncate_preview};

// --- vendored ironclaw_safety subset used by error.rs ---
pub mod display_redaction;
pub mod leak_detector;
pub mod secrets_stub;

/// ReDo-scan budget shared by `leak_detector` internals (upstream:
/// ironclaw_safety `lib.rs:35`).
pub(crate) const REDOS_SCAN_BUDGET_MS: u128 = 2000;

pub use display_redaction::sanitize_display_text;
pub use leak_detector::LeakDetector;

// --- vendored ironclaw_llm provider stack ---
pub mod anthropic_oauth;
pub mod anthropic_thinking;
pub mod codex_auth;
pub mod codex_chatgpt;
pub mod config;
pub mod error;
pub mod factory;
pub mod gemini_oauth;
pub mod models;
pub mod openai_codex_provider;
pub mod openai_codex_session;
pub mod provider;
pub mod reasoning_models;
pub mod registry;
pub mod responses_reasoning;
pub mod retry;
pub mod rig_adapter;
pub mod token_refreshing;
pub mod tool_schema;

#[cfg(test)]
mod codex_test_helpers;

#[cfg(test)]
pub mod testing;

// Crate-root re-exports mirroring ironclaw_llm/src/lib.rs — several vendored
// files reference `crate::LlmError` / `crate::ModelFallbackRoute` by path.
pub use error::{LlmConfigError, LlmError};
pub use provider::{
    ChatMessage, CompletionRequest, CompletionResponse, CompletionStreamSink, ContentPart,
    FinishReason, LlmProvider, ModelFallbackRoute, ModelMetadata, Role, ToolCall,
    ToolCompletionRequest, ToolCompletionResponse, ToolDefinition, ToolResult,
};
