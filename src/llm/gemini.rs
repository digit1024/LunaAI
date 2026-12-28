use super::{
    async_trait, Message, Role, LlmClient, ToolDefinition, Result, ChatResponse, LlmError, ToolCall,
    Stream, ChatStreamEvent,
};
use crate::config::ModelPreset;
use crate::llm::observability::{classify_reqwest_error, CallOutcome, LlmCallSpan};
use crate::llm::tokenizer::TokenCounter;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::pin::Pin;
use tokio::sync::mpsc;
use tokio_stream::wrappers::UnboundedReceiverStream;
use tracing;

/// Gemini 3 and later reject function calls sent back without their thought
/// signature. We don't store signatures, so send Google's documented placeholder.
const PLACEHOLDER_THOUGHT_SIGNATURE: &str = "skip_thought_signature_validator";

#[derive(Debug, Serialize)]
struct GeminiRequest {
    contents: Vec<GeminiContent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    generation_config: Option<GeminiGenerationConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<GeminiTool>>,
}

#[derive(Debug, Serialize, Deserialize)]
struct GeminiContent {
    role: String,
    parts: Vec<GeminiPart>,
}

#[derive(Debug, Serialize, Deserialize)]
struct GeminiInlineBlob {
    #[serde(rename = "mimeType")]
    mime_type: String,
    data: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
enum GeminiPart {
    Text {
        text: String,
    },
    InlineData {
        #[serde(rename = "inlineData")]
        inline_data: GeminiInlineBlob,
    },
    FunctionCall {
        #[serde(rename = "functionCall")]
        function_call: GeminiFunctionCall,
        #[serde(rename = "thoughtSignature", default, skip_serializing_if = "Option::is_none")]
        thought_signature: Option<String>,
    },
    FunctionResponse {
        #[serde(rename = "functionResponse")]
        function_response: GeminiFunctionResponse,
    },
}

#[derive(Debug, Serialize, Deserialize)]
struct GeminiFunctionCall {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    name: String,
    args: serde_json::Value,
}

#[derive(Debug, Serialize, Deserialize)]
struct GeminiFunctionResponse {
    id: String,
    name: String,
    response: serde_json::Value,
}

#[derive(Debug, Serialize)]
struct GeminiGenerationConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_output_tokens: Option<u32>,
}

#[derive(Debug, Serialize)]
struct GeminiTool {
    #[serde(rename = "functionDeclarations")]
    function_declarations: Vec<GeminiFunctionDeclaration>,
}

#[derive(Debug, Serialize)]
struct GeminiFunctionDeclaration {
    name: String,
    description: String,
    parameters: serde_json::Value,
}

#[derive(Debug, Deserialize)]
struct GeminiResponse {
    #[serde(default)]
    candidates: Vec<GeminiCandidate>,
    #[serde(rename = "usageMetadata", default)]
    usage_metadata: Option<GeminiUsageMetadata>,
}

#[derive(Debug, Deserialize)]
struct GeminiCandidate {
    content: GeminiContent,
    #[serde(rename = "finishReason", default)]
    finish_reason: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
struct GeminiUsageMetadata {
    #[serde(rename = "promptTokenCount", default)]
    prompt_token_count: Option<u32>,
    #[serde(rename = "candidatesTokenCount", default)]
    candidates_token_count: Option<u32>,
    #[serde(rename = "totalTokenCount", default)]
    total_token_count: Option<u32>,
}

pub struct GeminiClient {
    client: Client,
    preset: ModelPreset,
}

impl GeminiClient {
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
            .or_else(|| resp.headers().get("x-goog-request-id"))
            .and_then(|v| v.to_str().ok())
            .map(std::string::ToString::to_string)
    }

    /// Build the Gemini API endpoint URL for a given method
    /// Handles endpoints that already include the path or just the base URL
    fn build_endpoint(&self, method: &str) -> String {
        let base = self.preset.endpoint.trim_end_matches('/');
        let model = &self.preset.model;

        // Check if endpoint already includes the models path
        if base.ends_with("/v1beta/models") || base.ends_with("/v1beta/models/") {
            format!("{}/{}:{}", base.trim_end_matches('/'), model, method)
        } else {
            format!("{}/v1beta/models/{}:{}", base, model, method)
        }
    }

    /// Sanitize JSON Schema to only include fields supported by Gemini API
    /// Gemini only supports: type, nullable, required, format, description, properties, items, enum
    fn sanitize_schema(&self, schema: serde_json::Value) -> serde_json::Value {
        match schema {
            serde_json::Value::Object(mut map) => {
                // Remove unsupported fields
                map.remove("additionalProperties");
                map.remove("$schema"); // JSON Schema draft identifier - not supported by Gemini
                map.remove("$ref");
                map.remove("$defs");
                map.remove("default");
                map.remove("optional");
                map.remove("maximum");
                map.remove("minimum");
                map.remove("exclusiveMaximum");
                map.remove("exclusiveMinimum");
                map.remove("oneOf");
                map.remove("anyOf");
                map.remove("allOf");
                map.remove("not");
                map.remove("pattern");
                map.remove("minLength");
                map.remove("maxLength");
                map.remove("minItems");
                map.remove("maxItems");

                // Recursively sanitize "properties" (object with schema values)
                if let Some(serde_json::Value::Object(properties)) = map.get_mut("properties") {
                    for (_key, value) in properties.iter_mut() {
                        *value = self.sanitize_schema(value.clone());
                    }
                }

                // Recursively sanitize "items" (array element schema)
                if let Some(items) = map.get_mut("items") {
                    *items = self.sanitize_schema(items.clone());
                }

                serde_json::Value::Object(map)
            }
            serde_json::Value::Array(arr) => {
                serde_json::Value::Array(arr.into_iter().map(|v| self.sanitize_schema(v)).collect())
            }
            other => other,
        }
    }

    fn convert_messages_to_gemini(&self, messages: Vec<Message>) -> Vec<GeminiContent> {
        let mut gemini_contents = Vec::new();
        let mut current_role: Option<String> = None;
        let mut current_parts: Vec<GeminiPart> = Vec::new();
        // Results carry only the call id, but Gemini also wants the function name.
        let mut call_names: HashMap<String, String> = HashMap::new();

        for msg in messages {
            tracing::debug!(
                role = ?msg.role,
                content_length = msg.content.len(),
                attachment_count = msg.attachments.as_ref().map(std::vec::Vec::len).unwrap_or(0),
                "Converting message to Gemini format"
            );

            let role = match msg.role {
                Role::User => "user",
                Role::Assistant => "model",
                Role::System => "user", // Gemini doesn't have system role, treat as user
                Role::Tool => "user", // Tool results
            };

            // If role changes, push accumulated content
            if let Some(prev_role) = &current_role
                && prev_role != role
                && !current_parts.is_empty()
            {
                gemini_contents.push(GeminiContent {
                    role: prev_role.clone(),
                    parts: std::mem::take(&mut current_parts),
                });
            }

            // Add message parts
            if msg.role == Role::Tool {
                // Tool result
                if let Some(tool_call_id) = msg.tool_call_id {
                    current_parts.push(GeminiPart::FunctionResponse {
                        function_response: GeminiFunctionResponse {
                            name: call_names.get(&tool_call_id).cloned().unwrap_or_else(|| tool_call_id.clone()),
                            id: tool_call_id,
                            response: serde_json::json!({ "result": msg.content }),
                        },
                    });
                }
            } else if let Some(tool_calls) = msg.tool_calls {
                // Tool calls from assistant
                for tc in tool_calls {
                    call_names.insert(tc.id.clone(), tc.name.clone());
                    current_parts.push(GeminiPart::FunctionCall {
                        function_call: GeminiFunctionCall {
                            id: Some(tc.id),
                            name: tc.name,
                            args: tc.parameters,
                        },
                        thought_signature: Some(PLACEHOLDER_THOUGHT_SIGNATURE.to_string()),
                    });
                }
            } else {
                // Text first, then images.
                let (text_content, images) = super::attachments::flatten(msg.content, msg.attachments);
                let image_parts = images.into_iter().map(|image| GeminiPart::InlineData {
                    inline_data: GeminiInlineBlob { mime_type: image.mime, data: image.data },
                });

                if !text_content.is_empty() {
                    current_parts.push(GeminiPart::Text { text: text_content });
                }
                current_parts.extend(image_parts);
            }

            current_role = Some(role.to_string());
        }

        // Push remaining content
        if !current_parts.is_empty()
            && let Some(role) = current_role
        {
            gemini_contents.push(GeminiContent {
                role,
                parts: current_parts,
            });
        }

        gemini_contents
    }
}

#[async_trait]
impl LlmClient for GeminiClient {
    async fn send_message_with_tools(
        &self,
        messages: Vec<Message>,
        available_tools: Vec<ToolDefinition>,
        temperature: Option<f32>,
        max_tokens: Option<u32>,
    ) -> Result<ChatResponse, LlmError> {
        let mut span = LlmCallSpan::start("gemini", self.preset.model.clone(), false);
        let context_tokens = Self::estimate_context_tokens(&messages);
        span.set_input_shape(messages.len(), available_tools.len(), context_tokens);

        let contents = self.convert_messages_to_gemini(messages);

        let generation_config = GeminiGenerationConfig {
            temperature: temperature.or(self.preset.temperature),
            max_output_tokens: max_tokens.or(self.preset.max_tokens),
        };

        let tools = if available_tools.is_empty() {
            None
        } else {
            Some(vec![GeminiTool {
                function_declarations: available_tools
                    .into_iter()
                    .map(|tool| {
                        let sanitized_params = self.sanitize_schema(tool.parameters);
                        tracing::debug!(tool_name = %tool.name, "Gemini tool sanitized schema");
                        GeminiFunctionDeclaration {
                            name: tool.name,
                            description: tool.description,
                            parameters: sanitized_params,
                        }
                    })
                    .collect(),
            }])
        };

        let request = GeminiRequest {
            contents,
            generation_config: Some(generation_config),
            tools,
        };

        tracing::debug!(
            "📤 Sending Gemini request with {} tools",
            request.tools.as_ref().map(std::vec::Vec::len).unwrap_or(0)
        );

        // Build endpoint with model
        let endpoint = self.build_endpoint("generateContent");

        let response = match self
            .client
            .post(&endpoint)
            .header("Content-Type", "application/json")
            .header("x-goog-api-key", &self.preset.api_key)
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
            let msg = if error_text.is_empty() {
                format!(
                    "Gemini API error: HTTP {} {}",
                    status.as_u16(),
                    status.canonical_reason().unwrap_or("Unknown")
                )
            } else {
                format!("Gemini API error (HTTP {}): {}", status.as_u16(), error_text)
            };
            span.finish_error(CallOutcome::HttpError, format!("http_{}", status.as_u16()), msg.clone());
            return Err(LlmError::Api(msg));
        }

        let response_data: GeminiResponse = match response.json().await {
            Ok(r) => r,
            Err(e) => {
                let (outcome, kind) = classify_reqwest_error(&e);
                span.finish_error(outcome, kind, e.to_string());
                return Err(LlmError::Http(e));
            }
        };

        if let Some(u) = response_data.usage_metadata.as_ref() {
            span.set_usage(u.prompt_token_count, u.candidates_token_count, u.total_token_count);
        }

        let candidate = match response_data.candidates.first() {
            Some(c) => c,
            None => {
                let msg = "No response from Gemini".to_string();
                span.finish_error(CallOutcome::Parse, "empty_candidates", msg.clone());
                return Err(LlmError::Api(msg));
            }
        };

        if let Some(reason) = candidate.finish_reason.clone() {
            span.set_finish_reason(reason);
        }

        let mut content = String::new();
        let mut tool_calls = Vec::new();

        for part in &candidate.content.parts {
            match part {
                GeminiPart::Text { text } => {
                    content.push_str(text);
                }
                GeminiPart::FunctionCall { function_call, .. } => {
                    span.observe_tool_call();
                    tool_calls.push(ToolCall {
                        id: function_call.id.clone().unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
                        name: function_call.name.clone(),
                        parameters: function_call.args.clone(),
                    });
                }
                _ => {}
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
    fn tool_round_trip_keeps_name_id_and_signature() {
        let client = GeminiClient::new(ModelPreset::default());
        let mut call = Message::new(Role::Assistant, String::new());
        call.tool_calls = Some(vec![ToolCall {
            id: "call-1".to_string(),
            name: "get_time".to_string(),
            parameters: serde_json::json!({}),
        }]);
        let mut result = Message::new(Role::Tool, "12:00".to_string());
        result.tool_call_id = Some("call-1".to_string());

        let contents = client.convert_messages_to_gemini(vec![
            Message::new(Role::User, "time?".to_string()),
            call,
            result,
        ]);
        let json = serde_json::to_value(contents).unwrap();
        assert_eq!(json[1]["role"], "model");
        assert_eq!(json[1]["parts"][0]["functionCall"]["id"], "call-1");
        assert_eq!(json[1]["parts"][0]["thoughtSignature"], PLACEHOLDER_THOUGHT_SIGNATURE);
        assert_eq!(json[2]["role"], "user");
        assert_eq!(json[2]["parts"][0]["functionResponse"]["name"], "get_time");
        assert_eq!(json[2]["parts"][0]["functionResponse"]["id"], "call-1");
    }

    #[test]
    fn response_with_signed_call_parses() {
        let part: GeminiPart = serde_json::from_value(serde_json::json!({
            "functionCall": {"id": "x", "name": "get_time", "args": {}},
            "thoughtSignature": "sig",
        }))
        .unwrap();
        assert!(matches!(part, GeminiPart::FunctionCall { function_call, .. } if function_call.id.as_deref() == Some("x")));
    }
}
