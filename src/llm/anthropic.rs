use super::attachments::flatten;
use super::{
    async_trait, Message, Attachment, Role, LlmClient, ToolDefinition, Result, ChatResponse,
    LlmError, ToolCall, ChatStreamEvent,
};
use crate::config::ModelPreset;
use crate::llm::observability::{classify_reqwest_error, CallOutcome, LlmCallSpan};
use crate::llm::tokenizer::TokenCounter;
use futures::Stream;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::pin::Pin;
use tokio::sync::mpsc;
use tokio_stream::wrappers::UnboundedReceiverStream;
use tracing;

#[derive(Debug, Serialize)]
struct AnthropicRequest {
    model: String,
    messages: Vec<AnthropicMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    system: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<AnthropicToolDefinition>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<serde_json::Value>,
    stream: bool,
}

/// Anthropic prompt-cache breakpoint marker (`{"type":"ephemeral"}`).
#[derive(Debug, Serialize, Deserialize, Clone)]
struct CacheControl {
    #[serde(rename = "type")]
    kind: String,
}

impl CacheControl {
    fn ephemeral() -> Self {
        Self { kind: "ephemeral".to_string() }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct AnthropicMessage {
    role: String,
    content: Vec<AnthropicContentBlock>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct AnthropicImageSource {
    #[serde(rename = "type")]
    source_type: String,
    media_type: String,
    data: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type")]
enum AnthropicContentBlock {
    #[serde(rename = "text")]
    Text {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
    },
    #[serde(rename = "image")]
    Image {
        source: AnthropicImageSource,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
    },
    #[serde(rename = "tool_use")]
    ToolUse {
        id: String,
        name: String,
        input: serde_json::Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
    },
    #[serde(rename = "tool_result")]
    ToolResult {
        tool_use_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        content: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        is_error: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
    },
}

impl AnthropicContentBlock {
    fn set_cache_control(&mut self, cc: CacheControl) {
        match self {
            AnthropicContentBlock::Text { cache_control, .. }
            | AnthropicContentBlock::Image { cache_control, .. }
            | AnthropicContentBlock::ToolUse { cache_control, .. }
            | AnthropicContentBlock::ToolResult { cache_control, .. } => *cache_control = Some(cc),
        }
    }
}

#[derive(Debug, Deserialize)]
struct AnthropicResponse {
    content: Vec<AnthropicResponseBlock>,
    #[serde(default)]
    usage: Option<AnthropicUsage>,
    #[serde(default)]
    stop_reason: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
struct AnthropicUsage {
    #[serde(default)]
    input_tokens: Option<u32>,
    #[serde(default)]
    output_tokens: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
enum AnthropicResponseBlock {
    #[serde(rename = "text")]
    Text { text: String },
    #[serde(rename = "tool_use")]
    ToolUse {
        id: String,
        name: String,
        input: serde_json::Value,
    },
    /// `thinking`, `redacted_thinking` and future block types. Current models think
    /// by default; not sending the blocks back is allowed when all are dropped.
    #[serde(other)]
    Other,
}

/// Claude 4.7 and later reject any `temperature` except 1.
pub(super) fn accepts_temperature(model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    model.contains("claude-3")
        || ["-4-0", "-4-1", "-4-5", "-4-6", "-4-2025"].iter().any(|version| model.contains(version))
}

#[derive(Debug, Serialize)]
struct AnthropicToolDefinition {
    name: String,
    description: String,
    input_schema: serde_json::Value,
}

pub struct AnthropicClient {
    client: Client,
    preset: ModelPreset,
}

impl AnthropicClient {
    pub fn new(preset: ModelPreset) -> Self {
        Self {
            client: super::observability::shared_http_client(),
            preset,
        }
    }

    fn estimate_context_tokens(messages: &[Message]) -> Option<usize> {
        let counter = TokenCounter::cl100k();
        let mut total = 0usize;
        for m in messages {
            total = total.saturating_add(counter.count_message_tokens(m));
        }
        Some(total)
    }

    fn extract_request_id(resp: &reqwest::Response) -> Option<String> {
        resp.headers()
            .get("x-request-id")
            .or_else(|| resp.headers().get("request-id"))
            .and_then(|v| v.to_str().ok())
            .map(std::string::ToString::to_string)
    }

    /// Text (including attached text) and images of a user message.
    fn user_blocks(content: String, attachments: Option<Vec<Attachment>>) -> Vec<AnthropicContentBlock> {
        let (text, images) = flatten(content, attachments);
        let mut blocks = Vec::with_capacity(1 + images.len());
        if !text.is_empty() {
            blocks.push(AnthropicContentBlock::Text { text, cache_control: None });
        }
        blocks.extend(images.into_iter().map(|image| AnthropicContentBlock::Image {
            source: AnthropicImageSource {
                source_type: "base64".to_string(),
                media_type: image.mime,
                data: image.data,
            },
            cache_control: None,
        }));
        blocks
    }
}

/// Split messages into the Anthropic `system` slot and the turn list.
///
/// Anthropic has one system prompt and no per-message system role:
/// - the leading run of `System` messages (base prompt, profile prompts,
///   memory block, voice-mode guidance) becomes the system prompt, one text
///   block per message;
/// - a `System` message *inside* the transcript (e.g. the time-awareness note
///   placed before the current user turn) is kept in place as a user-turn
///   note, so its position — and the cached prefix before it — is unchanged.
///
/// Nothing is dropped. Compaction summaries are still stored as assistant
/// turns, not `system`, so they never move into the system prompt.
fn split_system_and_turns(messages: Vec<Message>) -> (Vec<String>, Vec<Message>) {
    let mut system_parts: Vec<String> = Vec::new();
    let mut turns: Vec<Message> = Vec::new();
    for msg in messages {
        match msg.role {
            Role::System if msg.content.trim().is_empty() => {}
            Role::System if turns.is_empty() => system_parts.push(msg.content),
            Role::System => turns.push(Message::new(
                Role::User,
                format!("<system-note>\n{}\n</system-note>", msg.content),
            )),
            _ => turns.push(msg),
        }
    }
    (system_parts, turns)
}

/// Anthropic allows up to 4 cache breakpoints. "system_and_3": one on the system
/// prompt plus one on the last block of each of the last 3 messages, so a rolling
/// window re-establishes cache hits every turn (~75% input-cost savings on
/// multi-turn conversations).
const CACHE_BREAKPOINT_MESSAGES: usize = 3;

fn apply_prompt_caching(messages: &mut [AnthropicMessage]) {
    let start = messages.len().saturating_sub(CACHE_BREAKPOINT_MESSAGES);
    for msg in messages.iter_mut().skip(start) {
        if let Some(last) = msg.content.last_mut() {
            last.set_cache_control(CacheControl::ephemeral());
        }
    }
}

/// The system prompt as a single cached text block array.
/// The system prompt as text blocks. The cache breakpoint sits on the first
/// block — the stable base prompt — so later blocks that change per turn (the
/// memory block) do not invalidate it; the rolling message breakpoints cover
/// the full prefix whenever nothing changed.
fn cached_system_prompt(parts: Vec<String>) -> Option<serde_json::Value> {
    if parts.is_empty() {
        return None;
    }
    let blocks: Vec<serde_json::Value> = parts
        .into_iter()
        .enumerate()
        .map(|(i, text)| {
            if i == 0 {
                json!({
                    "type": "text",
                    "text": text,
                    "cache_control": CacheControl::ephemeral(),
                })
            } else {
                json!({"type": "text", "text": text})
            }
        })
        .collect();
    Some(serde_json::Value::Array(blocks))
}

#[async_trait]
impl LlmClient for AnthropicClient {
    async fn send_message_with_tools(
        &self,
        messages: Vec<Message>,
        available_tools: Vec<ToolDefinition>,
        temperature: Option<f32>,
        max_tokens: Option<u32>,
    ) -> Result<ChatResponse, LlmError> {
        let mut span = LlmCallSpan::start("anthropic", self.preset.model.clone(), false);
        let context_tokens = Self::estimate_context_tokens(&messages);
        span.set_input_shape(messages.len(), available_tools.len(), context_tokens);

        // Extract first system prompt if present
        let (system_prompt, user_assistant) = split_system_and_turns(messages);

        let mut anthropic_messages: Vec<AnthropicMessage> = Vec::new();
        for m in user_assistant.into_iter() {
            match m.role {
                Role::User => {
                    tracing::debug!(
                        role = ?m.role,
                        content_length = m.content.len(),
                        attachment_count = m.attachments.as_ref().map(std::vec::Vec::len).unwrap_or(0),
                        "Converting message to Anthropic format (tools)"
                    );

                    let mut content_blocks = Self::user_blocks(m.content, m.attachments);
                    if content_blocks.is_empty() {
                        content_blocks.push(AnthropicContentBlock::Text {
                            text: String::new(),
                            cache_control: None,
                        });
                    }

                    anthropic_messages.push(AnthropicMessage {
                        role: "user".to_string(),
                        content: content_blocks,
                    });
                }
                Role::Assistant => {
                    let mut content_blocks: Vec<AnthropicContentBlock> = Vec::new();
                    if !m.content.is_empty() {
                        content_blocks.push(AnthropicContentBlock::Text {
                            text: m.content,
                            cache_control: None,
                        });
                    }
                    if let Some(tool_calls) = m.tool_calls.clone() {
                        for tc in tool_calls.into_iter() {
                            content_blocks.push(AnthropicContentBlock::ToolUse {
                                id: tc.id,
                                name: tc.name,
                                input: tc.parameters,
                                cache_control: None,
                            });
                        }
                    }
                    if content_blocks.is_empty() {
                        content_blocks.push(AnthropicContentBlock::Text {
                            text: String::new(),
                            cache_control: None,
                        });
                    }
                    anthropic_messages.push(AnthropicMessage {
                        role: "assistant".to_string(),
                        content: content_blocks,
                    });
                }
                Role::Tool => {
                    // Convert tool result message into a user message with a tool_result block
                    let is_error = m.content.starts_with("Error: ");
                    let content_text = if is_error {
                        Some(m.content.trim_start_matches("Error: ").to_string())
                    } else {
                        Some(m.content.clone())
                    };
                    let tool_use_id = m
                        .tool_call_id
                        .unwrap_or_else(|| "unknown_tool_use".to_string());
                    anthropic_messages.push(AnthropicMessage {
                        role: "user".to_string(),
                        content: vec![AnthropicContentBlock::ToolResult {
                            tool_use_id,
                            content: content_text,
                            is_error: Some(is_error),
                            cache_control: None,
                        }],
                    });
                }
                Role::System => {
                    // already extracted above; ignore
                }
            }
        }

        // Rolling cache breakpoints on the tail of the transcript.
        apply_prompt_caching(&mut anthropic_messages);

        let has_tools = !available_tools.is_empty();
        let tools = if !has_tools {
            None
        } else {
            Some(
                available_tools
                    .into_iter()
                    .map(|t| {
                        let mut schema = t.parameters;
                        if !schema.is_object() {
                            schema = serde_json::json!({"type":"object","properties":{}});
                        }
                        AnthropicToolDefinition {
                            name: t.name,
                            description: t.description,
                            input_schema: schema,
                        }
                    })
                    .collect(),
            )
        };

        let request = AnthropicRequest {
            model: self.preset.model.clone(),
            messages: anthropic_messages,
            max_tokens: max_tokens.or(self.preset.max_tokens),
            temperature: temperature
                .or(self.preset.temperature)
                .filter(|_| accepts_temperature(&self.preset.model)),
            system: cached_system_prompt(system_prompt),
            tools,
            tool_choice: if has_tools {
                Some(json!({"type": "auto"}))
            } else {
                None
            },
            stream: false,
        };

        let response = match self
            .client
            .post(&self.preset.endpoint)
            .header("x-api-key", &self.preset.api_key)
            .header("anthropic-version", "2023-06-01")
            .header("Content-Type", "application/json")
            .json(&request)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                let (outcome, kind) = classify_reqwest_error(&e);
                span.finish_error(outcome, kind, e.to_string());
                return Err(LlmError::Http(e));
            }
        };

        let status = response.status();
        let request_id = Self::extract_request_id(&response);
        span.set_response_headers(status.as_u16(), request_id);

        if !status.is_success() {
            let error_text = response.text().await.unwrap_or_default();
            let msg = format!("Anthropic API error (HTTP {}): {}", status.as_u16(), error_text);
            span.finish_error(CallOutcome::HttpError, format!("http_{}", status.as_u16()), msg.clone());
            return Err(LlmError::Api(msg));
        }

        let response_data: AnthropicResponse = match response.json().await {
            Ok(r) => r,
            Err(e) => {
                let (outcome, kind) = classify_reqwest_error(&e);
                span.finish_error(outcome, kind, e.to_string());
                return Err(LlmError::Http(e));
            }
        };

        if let Some(u) = response_data.usage.as_ref() {
            let total = match (u.input_tokens, u.output_tokens) {
                (Some(a), Some(b)) => Some(a + b),
                _ => None,
            };
            span.set_usage(u.input_tokens, u.output_tokens, total);
        }
        if let Some(reason) = response_data.stop_reason {
            span.set_finish_reason(reason);
        }

        let mut content = String::new();
        let mut tool_calls: Vec<ToolCall> = Vec::new();
        for block in response_data.content.into_iter() {
            match block {
                AnthropicResponseBlock::Text { text } => content.push_str(&text),
                AnthropicResponseBlock::ToolUse { id, name, input } => {
                    span.observe_tool_call();
                    tool_calls.push(ToolCall {
                        id,
                        name,
                        parameters: input,
                    });
                }
                AnthropicResponseBlock::Other => {}
            }
        }

        span.finish_success();
        Ok(ChatResponse {
            content,
            tool_calls,
            reasoning_content: None,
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
        // Use non-streaming execution for now and map to stream events
        let response = self
            .send_message_with_tools(messages, available_tools, temperature, max_tokens)
            .await?;

        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            if !response.content.is_empty() {
                let _ = tx.send(Ok(ChatStreamEvent::Content(response.content)));
            }
            for tool_call in response.tool_calls {
                let _ = tx.send(Ok(ChatStreamEvent::ToolCall(tool_call)));
            }
        });

        Ok(Box::pin(UnboundedReceiverStream::new(rx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_with_thinking_blocks_parses() {
        let response: AnthropicResponse = serde_json::from_value(json!({
            "content": [
                {"type": "thinking", "thinking": "", "signature": "abc"},
                {"type": "text", "text": "Hi"},
            ],
            "stop_reason": "end_turn",
        }))
        .unwrap();
        assert!(matches!(response.content[0], AnthropicResponseBlock::Other));
        assert!(matches!(&response.content[1], AnthropicResponseBlock::Text { text } if text == "Hi"));
    }

    #[test]
    fn temperature_only_for_models_that_take_it() {
        for model in ["claude-3-7-sonnet-latest", "claude-sonnet-4-20250514", "claude-haiku-4-5", "claude-opus-4-6"] {
            assert!(accepts_temperature(model), "{model}");
        }
        for model in ["claude-opus-4-7", "claude-opus-4-8", "claude-sonnet-5-6", "claude-haiku-5-5", "claude-fable-5-2"] {
            assert!(!accepts_temperature(model), "{model}");
        }
    }
    use crate::llm::compaction::SUMMARY_MARKER;

    #[test]
    fn summary_survives_as_assistant_turn_not_dropped() {
        // Real system prompt first, then a compaction summary (assistant) and a
        // user turn. Only ONE system slot exists; the summary must land in the
        // turn list, not be discarded with the "extra" system messages.
        let messages = vec![
            Message::new(Role::System, "You are helpful.".into()),
            Message::new(
                Role::Assistant,
                format!("{}\n\n## Goal\nFix the bug", SUMMARY_MARKER),
            ),
            Message::new(Role::User, "continue".into()),
        ];

        let (system, turns) = split_system_and_turns(messages);

        assert_eq!(system, vec!["You are helpful.".to_string()]);
        assert_eq!(turns.len(), 2, "summary + user must both survive");
        assert_eq!(turns[0].role, Role::Assistant);
        assert!(turns[0].content.contains(SUMMARY_MARKER));
        assert_eq!(turns[1].role, Role::User);
    }

    #[test]
    fn every_leading_system_message_reaches_the_system_prompt() {
        // Base prompt, profile prompt and memory block used to be dropped
        // after the first one.
        let messages = vec![
            Message::new(Role::System, "You are helpful.".into()),
            Message::new(Role::System, "Profile prompt".into()),
            Message::new(Role::System, "Memory block".into()),
            Message::new(Role::User, "continue".into()),
        ];

        let (system, turns) = split_system_and_turns(messages);

        assert_eq!(system, vec!["You are helpful.", "Profile prompt", "Memory block"]);
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].role, Role::User);
    }

    #[test]
    fn mid_transcript_system_note_stays_in_place_as_user_note() {
        let messages = vec![
            Message::new(Role::System, "You are helpful.".into()),
            Message::new(Role::User, "hi".into()),
            Message::new(Role::Assistant, "hello".into()),
            Message::new(Role::System, "3 hours since the last message".into()),
            Message::new(Role::User, "back".into()),
        ];

        let (system, turns) = split_system_and_turns(messages);

        assert_eq!(system, vec!["You are helpful."]);
        assert_eq!(turns.len(), 4);
        assert_eq!(turns[2].role, Role::User);
        assert!(turns[2].content.contains("3 hours since the last message"));
        assert!(turns[2].content.starts_with("<system-note>"));
        assert_eq!(turns[3].content, "back");
    }

    #[test]
    fn system_prompt_caches_only_the_first_block() {
        let v = cached_system_prompt(vec!["base".into(), "memory".into()]).unwrap();
        assert_eq!(v[0]["cache_control"]["type"], "ephemeral");
        assert!(v[1].get("cache_control").is_none());
        assert_eq!(v[1]["text"], "memory");
        assert!(cached_system_prompt(Vec::new()).is_none());
    }

    #[test]
    fn prompt_caching_marks_only_the_last_three_messages() {
        let mut msgs: Vec<AnthropicMessage> = (0..5)
            .map(|i| AnthropicMessage {
                role: if i % 2 == 0 { "user".into() } else { "assistant".into() },
                content: vec![AnthropicContentBlock::Text {
                    text: format!("m{i}"),
                    cache_control: None,
                }],
            })
            .collect();

        apply_prompt_caching(&mut msgs);

        for m in &msgs[..2] {
            assert!(matches!(
                &m.content[0],
                AnthropicContentBlock::Text { cache_control: None, .. }
            ));
        }
        for m in &msgs[2..] {
            assert!(matches!(
                &m.content[0],
                AnthropicContentBlock::Text { cache_control: Some(_), .. }
            ));
        }
    }

    #[test]
    fn cached_system_prompt_is_a_marked_text_block() {
        let v = cached_system_prompt(vec!["system text".into()]).unwrap();
        assert_eq!(v[0]["type"], "text");
        assert_eq!(v[0]["text"], "system text");
        assert_eq!(v[0]["cache_control"]["type"], "ephemeral");
    }

    #[test]
    fn image_with_description_renders_as_text_not_image() {
        let attachment = Attachment {
            file_path: "/tmp/x.png".to_string(),
            file_name: "x.png".to_string(),
            mime_type: "image/png".to_string(),
            file_size: 10,
            content: Some("QkFTRTY0".to_string()),
            description: Some("A red square with the word STOP".to_string()),
            ..Attachment::default()
        };
        let blocks = AnthropicClient::user_blocks(String::new(), Some(vec![attachment]));
        assert_eq!(blocks.len(), 1);
        match &blocks[0] {
            AnthropicContentBlock::Text { text, .. } => {
                assert!(text.contains("A red square"), "{text}");
            }
            other => panic!("expected a text block, got {other:?}"),
        }
    }
}
