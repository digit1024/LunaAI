//! Minimal shim of `ironclaw_llm::rig_adapter`.
//!
//! The vendored providers only need the cache-retention decision helper here;
//! the full upstream module is a 5.6k-line rig-core adapter we deliberately
//! do not copy. Copied verbatim from ironclaw `rig_adapter.rs` (MIT OR
//! Apache-2.0) — see VENDORED.md.

use super::config::CacheRetention;

/// Downgrade a requested cache retention to `None` for models without
/// prompt-cache support. Shared by both Anthropic transports so the
/// construction-time decision always agrees with `with_cache_retention`'s
/// validation.
pub(crate) fn effective_cache_retention(
    retention: CacheRetention,
    model_name: &str,
) -> CacheRetention {
    if retention != CacheRetention::None && !supports_prompt_cache(model_name) {
        tracing::warn!(
            model = %model_name,
            "Prompt caching requested but model does not support it; disabling"
        );
        CacheRetention::None
    } else {
        retention
    }
}

/// Returns `true` if the model supports Anthropic prompt caching.
///
/// Denylist, not allowlist: Anthropic documents only the `claude-2*` and
/// `claude-instant*` families as lacking prompt-cache support.
fn supports_prompt_cache(name: &str) -> bool {
    let lower = name.to_lowercase();
    let model = lower.strip_prefix("anthropic/").unwrap_or(&lower);
    model.starts_with("claude")
        && !model.starts_with("claude-2")
        && !model.starts_with("claude-instant")
}
