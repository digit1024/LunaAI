//! Token counting for different LLM models
//!
//! Uses backend and model from ModelPreset. OpenAI-compatible  use cl100k_base.

use crate::config::{LlmProfile, ModelPreset};
use crate::llm::Message;

/// Tokenizer type based on model backend
#[derive(Debug, Clone)]
pub enum TokenizerType {
    /// OpenAI and OpenAI-compatible models (cl100k_base)
    Cl100kBase,
    /// Anthropic Claude (approximate - similar to cl100k_base)
    Anthropic,
    /// Google Gemini (approximate)
    Gemini,
    /// Ollama - depends on model name
    Ollama { model_name: String },
    /// Fallback: character-based estimation
    Estimation,
}

/// Token counter with model-specific tokenization
pub struct TokenCounter {
    tokenizer_type: TokenizerType,
    /// Shared by the whole process: it takes some 25 MB and 100 ms to build.
    cl100k_encoder: Option<&'static tiktoken_rs::CoreBPE>,
}

/// Typical cost of one image; providers charge about 250-1600 tokens.
const IMAGE_TOKENS: usize = 1_600;

impl TokenCounter {
    /// Create a new token counter for the given model preset
    pub fn new(preset: &ModelPreset) -> Self {
        let tokenizer_type = Self::detect_tokenizer(preset);
        let mut counter = Self {
            tokenizer_type,
            cl100k_encoder: None,
        };

        if matches!(counter.tokenizer_type, TokenizerType::Cl100kBase | TokenizerType::Anthropic) {
            counter.cl100k_encoder = Some(tiktoken_rs::cl100k_base_singleton());
        }

        counter
    }

    /// Cheap counter for observability where we don't have a preset handy.
    /// Uses cl100k_base which is a decent enough estimate for any
    /// OpenAI-compatible provider (DeepSeek, OpenRouter, etc).
    pub fn cl100k() -> Self {
        Self {
            tokenizer_type: TokenizerType::Cl100kBase,
            cl100k_encoder: Some(tiktoken_rs::cl100k_base_singleton()),
        }
    }

    /// Detect the appropriate tokenizer for a given preset
    fn detect_tokenizer(preset: &ModelPreset) -> TokenizerType {
        match preset.backend.as_str() {
            "openai" => TokenizerType::Cl100kBase,
            "anthropic" => TokenizerType::Anthropic,
            "gemini" => TokenizerType::Gemini,
            "ollama" => TokenizerType::Ollama {
                model_name: preset.model.clone(),
            },
            _ => TokenizerType::Estimation,
        }
    }

    /// Count tokens in a text string
    pub fn count_tokens(&self, text: &str) -> usize {
        match &self.tokenizer_type {
            TokenizerType::Cl100kBase => {
                if let Some(encoder) = &self.cl100k_encoder {
                    encoder.encode_with_special_tokens(text).len()
                } else {
                    // Fallback to estimation if encoder failed to load
                    tracing::warn!("tiktoken encoder failed to load, using estimation");
                    Self::estimate_tokens(text)
                }
            }
            TokenizerType::Anthropic => {
                // Anthropic uses similar tokenization to cl100k_base
                // But not exactly the same. Use cl100k as approximation
                if let Some(encoder) = &self.cl100k_encoder {
                    // Add 5% buffer for differences
                    ((encoder.encode_with_special_tokens(text).len() as f32) * 1.05) as usize
                } else {
                    Self::estimate_tokens(text)
                }
            }
            TokenizerType::Gemini => {
                // Gemini tokenization is different, use estimation with adjustment
                Self::estimate_tokens_gemini(text)
            }
            TokenizerType::Ollama { model_name } => {
                // Ollama models vary - try to detect
                Self::estimate_tokens_ollama(text, model_name)
            }
            TokenizerType::Estimation => Self::estimate_tokens(text),
        }
    }

    /// Count tokens in a complete message (including role, tool calls, attachments, etc.)
    pub fn count_message_tokens(&self, msg: &Message) -> usize {
        let mut tokens = 0;

        // Role + formatting tokens (~4-10 tokens depending on API)
        // Different APIs format messages differently, but roughly:
        tokens += 5;

        // Content
        tokens += self.count_tokens(&msg.content);

        // Reasoning content (if present) - DeepSeek thinking tokens
        if let Some(ref reasoning) = msg.reasoning_content {
            tokens += self.count_tokens(reasoning);
            // Additional overhead for reasoning content structure
            tokens += 10;
        }

        // Tool calls (if present)
        if let Some(ref tool_calls) = msg.tool_calls {
            for tool_call in tool_calls {
                // Tool call structure overhead (JSON formatting, field names, etc.)
                tokens += 15;
                tokens += self.count_tokens(&tool_call.name);
                tokens += self.count_tokens(&tool_call.parameters.to_string());
            }
        }

        // Tool result overhead (if this is a tool result message)
        if msg.tool_call_id.is_some() {
            // Additional overhead for tool result structure
            tokens += 10;
        }

        // Attachments
        if let Some(ref attachments) = msg.attachments {
            for attachment in attachments {
                // File metadata overhead
                tokens += self.count_tokens(&attachment.file_name);
                tokens += self.count_tokens(&attachment.mime_type);
                tokens += 60; // Tags, id and note

                // An image costs a fixed amount, whatever the size of its data.
                if let Some(ref description) = attachment.description {
                    tokens += self.count_tokens(description);
                } else if attachment.mime_type.starts_with("image/") {
                    tokens += if attachment.content.is_some() { IMAGE_TOKENS } else { 0 };
                } else if let Some(ref content) = attachment.content {
                    tokens += self.count_tokens(content);
                }
            }
        }

        tokens
    }

    /// Get the context window limit for a given profile
    pub fn get_context_limit(&self, preset: &ModelPreset) -> usize {
        if let Some(configured_size) = preset.context_window_size {
            return configured_size;
        }

        let model_lower = preset.model.to_lowercase();

        match preset.backend.as_str() {
            "openai" => {
                if model_lower.contains("gpt-4o") || model_lower.contains("o3") {
                    128_000
                } else if model_lower.contains("o1") {
                    200_000
                } else if model_lower.contains("gpt-4-turbo")
                    || model_lower.contains("gpt-4-1106")
                    || model_lower.contains("gpt-4-0125")
                {
                    128_000
                } else if model_lower.contains("gpt-4") && !model_lower.contains("gpt-4.") {
                    8_192
                } else if model_lower.contains("gpt-3.5-turbo") {
                    16_385
                } else if model_lower.contains("deepseek") {
                    if model_lower.contains("v1") {
                        64_000
                    } else {
                        131_072
                    }
                } else {
                    128_000 // Newer than this list
                }
            }
            "anthropic" => {
                if model_lower.contains("claude-instant") || model_lower.contains("claude-1") {
                    100_000
                } else {
                    200_000
                }
            }
            "gemini" => {
                if model_lower.contains("1.5-pro")
                    || model_lower.contains("1.5-flash")
                    || !model_lower.contains("1.0")
                {
                    1_000_000
                } else {
                    32_768 // Gemini 1.0
                }
            }
            "ollama" => {
                // Ollama models vary - check model name
                let model_lower = model_lower.as_str();
                if model_lower.contains("llama3.1") || model_lower.contains("llama3") {
                    128_000 // Llama 3.1
                } else if model_lower.contains("mistral")
                    || model_lower.contains("mixtral")
                    || model_lower.contains("qwen")
                {
                    32_768
                } else {
                    4_096 // Conservative default
                }
            }
            "claude_pro" | "chatgpt_plus" | "google_ai_pro" => 200_000,
            // Unknown: set `context_window_size` in the preset for better results.
            _ => 32_768,
        }
    }

    /// Get a safe context limit (leaving 20% headroom for response generation)
    pub fn get_safe_context_limit(&self, preset: &ModelPreset) -> usize {
        let limit = self.get_context_limit(preset);
        ((limit as f32) * 0.8) as usize
    }

    /// Get the summarization threshold (0.0 - 1.0) from profile
    /// Default: 0.7 (70% of context window)
    pub fn get_summarize_threshold(&self, profile: &LlmProfile) -> f32 {
        profile.summarize_threshold
    }

    /// Get the token count at which summarization should trigger.
    /// Pass preset for context limit and profile for threshold.
    pub fn get_summarize_threshold_tokens(&self, preset: &ModelPreset, profile: &LlmProfile) -> usize {
        let context_limit = self.get_context_limit(preset);
        let threshold = self.get_summarize_threshold(profile);
        ((context_limit as f32) * threshold) as usize
    }

    // Fallback estimation: ~4 characters per token (conservative)
    fn estimate_tokens(text: &str) -> usize {
        // Conservative: English text is ~4 chars/token, but code/markdown can be different
        // Use a heuristic that accounts for whitespace
        let char_count = text.chars().count();
        let word_count = text.split_whitespace().count();

        // Average: take the higher estimate
        let char_based = char_count / 4;
        let word_based = ((word_count as f32) * 1.3) as usize; // ~1.3 tokens per word

        char_based.max(word_based)
    }

    fn estimate_tokens_gemini(text: &str) -> usize {
        // Gemini tends to tokenize more aggressively (smaller tokens)
        // Estimate ~3.5 chars per token
        ((text.chars().count() as f32) / 3.5) as usize
    }

    fn estimate_tokens_ollama(text: &str, model_name: &str) -> usize {
        // Ollama models vary:
        // - Llama: SentencePiece, ~3-4 chars/token
        // - Mistral: Similar
        // - Code models: Can be very different

        let model_lower = model_name.to_lowercase();
        if model_lower.contains("code") {
            // Code models tokenize differently
            text.chars().count() / 5 // More tokens for code
        } else {
            // Default for most Ollama models
            text.chars().count() / 3
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_estimate_tokens() {
        let text = "Hello, world! This is a test.";
        let tokens = TokenCounter::estimate_tokens(text);
        // Should be roughly 7-10 tokens
        assert!((5..=15).contains(&tokens));
    }

    #[test]
    fn test_count_tokens_openai() {
        let preset = ModelPreset {
            backend: "openai".to_string(),
            model: "gpt-4".to_string(),
            endpoint: String::new(),
            api_key: String::new(),
            ..Default::default()
        };
        let counter = TokenCounter::new(&preset);
        let text = "Hello, world!";
        let tokens = counter.count_tokens(text);
        assert!(tokens > 0 && tokens < 10);
    }

    #[test]
    fn test_context_limits() {
        let preset = ModelPreset {
            backend: "openai".to_string(),
            model: "gpt-4o".to_string(),
            endpoint: String::new(),
            api_key: String::new(),
            ..Default::default()
        };
        let counter = TokenCounter::new(&preset);
        let limit = counter.get_context_limit(&preset);
        assert_eq!(limit, 128_000);
        let safe_limit = counter.get_safe_context_limit(&preset);
        assert_eq!(safe_limit, 102_400);
    }

    /// Building it for every count left hundreds of MB behind on a Raspberry Pi.
    #[test]
    fn counters_share_one_encoder() {
        let a = TokenCounter::cl100k().cl100k_encoder.unwrap();
        let b = std::thread::spawn(|| TokenCounter::cl100k().cl100k_encoder.unwrap())
            .join()
            .unwrap();
        assert!(std::ptr::eq(a, b));
    }
}
