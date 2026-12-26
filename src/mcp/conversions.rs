

use crate::llm::{ToolCall, ToolDefinition, ToolResult};
use agentic_loop::mcp::{CallToolRequestParams, CallToolResult, Tool};


impl From<&Tool> for ToolDefinition {
    fn from(tool: &Tool) -> Self {
        // Convert the input schema (a JSON object) to serde_json::Value
        let parameters = serde_json::to_value(tool.input_schema.as_ref())
            .unwrap_or_else(|_| serde_json::json!({}));

        ToolDefinition {
            name: tool.name.to_string(),
            description: tool.description.as_deref().unwrap_or_default().to_string(),
            parameters,
        }
    }
}

impl From<Tool> for ToolDefinition {
    fn from(tool: Tool) -> Self {
        Self::from(&tool)
    }
}

impl From<&ToolDefinition> for Tool {
    fn from(def: &ToolDefinition) -> Self {
        // The input schema must be a JSON object; fall back to a minimal
        // empty-object schema if the definition's parameters are not one.
        let input_schema = match &def.parameters {
            serde_json::Value::Object(map) => map.clone(),
            _ => serde_json::json!({
                "type": "object",
                "properties": {},
                "required": []
            })
            .as_object()
            .cloned()
            .unwrap_or_default(),
        };

        Tool::new(def.name.clone(), def.description.clone(), input_schema)
    }
}

impl From<ToolDefinition> for Tool {
    fn from(def: ToolDefinition) -> Self {
        Self::from(&def)
    }
}



impl From<&CallToolResult> for ToolResult {
    fn from(result: &CallToolResult) -> Self {
        let is_error = result.is_error.unwrap_or(false);
        
        // Extract text content from Vec<ContentBlock>
        let content = result.content
            .iter()
            .find_map(|block| {
                // Try to extract text from ContentBlock
                block.as_text().map(|text_content| text_content.text.clone())
            })
            .unwrap_or_else(|| {
                // Fallback: if no text content found, collect all content as JSON
                // This handles cases with images, audio, etc.
                if result.content.is_empty() {
                    String::new()
                } else {
                    // For now, just indicate non-text content
                    format!("[{} content blocks]", result.content.len())
                }
            });

        ToolResult {
            content,
            is_error,
        }
    }
}

impl From<CallToolResult> for ToolResult {
    fn from(result: CallToolResult) -> Self {
        Self::from(&result)
    }
}



/// Convert app ToolCall to SDK CallToolRequestParams
/// 
/// Note: ToolCall.parameters is serde_json::Value, but CallToolRequestParams
/// expects Option<Map<String, Value>>. This helper handles the conversion.
pub fn tool_call_to_params(tool_call: &ToolCall) -> CallToolRequestParams {
    let arguments: Option<serde_json::Map<String, serde_json::Value>> = if tool_call.parameters.is_null() {
        None
    } else if let Some(obj) = tool_call.parameters.as_object() {
        Some(obj.clone())
    } else {
        // If parameters is not an object, wrap it
        let mut map = serde_json::Map::new();
        map.insert("value".to_string(), tool_call.parameters.clone());
        Some(map)
    };

    let params = CallToolRequestParams::new(tool_call.name.clone());
    match arguments {
        Some(arguments) => params.with_arguments(arguments),
        None => params,
    }
}



/// Convert a slice of SDK Tools to app ToolDefinitions
pub fn tools_to_definitions(tools: &[Tool]) -> Vec<ToolDefinition> {
    tools.iter().map(From::from).collect()
}
