//! Model vision-capability heuristics.
//!
//! Used to decide whether an image can be sent natively to the main model or
//! should be described by the auxiliary vision model. Conservative: unknown
//! models report `false`, so callers describe rather than risk a rejected or
//! silently-ignored image.

use crate::config::ModelPreset;

/// Whether the model accepts images: `None` when unknown.
pub fn vision_support(preset: &ModelPreset) -> Option<bool> {
    let model = preset.model.to_ascii_lowercase();
    let any = |needles: &[&str]| needles.iter().any(|n| model.contains(n));

    // Logins to the vendors' own current models.
    if matches!(preset.backend.as_str(), "claude_pro" | "chatgpt_plus" | "google_ai_pro") {
        return Some(true);
    }
    if any(&[
        "gpt-4o", "gpt-4.1", "gpt-4-turbo", "gpt-4-vision", "gpt-5", "gpt-6", "deepseek-flash", "deepseek-v4.1", "claude-", "gemini", "llava", "vision", "-vl",
        "vl-", "2.5vl", "3vl", "pixtral", "minicpm-v", "moondream", "gemma3", "gemma-3", "llama4", "llama-4",
        "mistral-small3", "mistral-medium", "mistral-large-3",
    ]) || (preset.backend == "openai" && (model.starts_with("o3") || model.starts_with("o4")))
    {
        return Some(true);
    }
    if any(&["gpt-3.5", "deepseek", "llama3", "llama-3", "codellama", "mixtral"]) || preset.backend == "deepseek" {
        return Some(false);
    }
    None
}

/// True when `preset` is known to accept image input.
pub fn supports_vision(preset: &ModelPreset) -> bool {
    vision_support(preset) == Some(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preset(backend: &str, model: &str) -> ModelPreset {
        ModelPreset {
            backend: backend.to_string(),
            model: model.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn known_vision_models_report_true() {
        assert!(supports_vision(&preset("openai", "gpt-4o-mini")));
        assert!(supports_vision(&preset("anthropic", "claude-sonnet-4-5")));
        assert!(supports_vision(&preset("gemini", "gemini-2.5-flash")));
        assert!(supports_vision(&preset("ollama", "llama3.2-vision:11b")));
        assert!(supports_vision(&preset("openrouter", "qwen/qwen2-vl-7b")));
        assert!(supports_vision(&preset("claude_pro", "default")));
        assert!(supports_vision(&preset("openai", "gpt-5.5")));
        assert!(supports_vision(&preset("openai", "gpt-6-luna")));
        assert!(supports_vision(&preset("openai", "deepseek-flash")));
    }

    #[test]
    fn text_only_models_report_false() {
        assert!(!supports_vision(&preset("openai", "gpt-3.5-turbo")));
        assert!(!supports_vision(&preset("deepseek", "deepseek-reasoner")));
        assert!(!supports_vision(&preset("openai", "deepseek-v4-pro")));
        assert!(!supports_vision(&preset("ollama", "llama3:8b")));
        // Unknown/blank model is conservative.
        assert!(!supports_vision(&preset("custom", "")));
        assert_eq!(vision_support(&preset("custom", "")), None);
        assert_eq!(vision_support(&preset("ollama", "llama3:8b")), Some(false));
    }
}
