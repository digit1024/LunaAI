//! Output parity of `cosmic_llm::mcp::conversions` after the rust-mcp-sdk →
//! rmcp migration. Expected shapes mirror what the rust-mcp-sdk 2.x types
//! produced (`ToolInputSchema` = `{"type": "object", "$schema"?, ...extra}`
//! serialised verbatim; first text block wins; non-text → "[N content blocks]").

use agentic_loop::mcp::{CallToolResult, Tool};
use cosmic_llm::llm::{ToolCall, ToolDefinition, ToolResult};
use cosmic_llm::mcp::conversions::{tool_call_to_params, tools_to_definitions};
use serde_json::json;

fn result(v: serde_json::Value) -> CallToolResult {
    serde_json::from_value(v).expect("valid CallToolResult")
}

fn tool(v: serde_json::Value) -> Tool {
    serde_json::from_value(v).expect("valid Tool")
}

#[test]
fn text_block_becomes_content() {
    let r: ToolResult = result(json!({"content": [{"type": "text", "text": "hello"}]})).into();
    assert_eq!(r.content, "hello");
    assert!(!r.is_error);
}

#[test]
fn first_text_block_wins_even_after_non_text() {
    let r: ToolResult = result(json!({"content": [
        {"type": "image", "data": "AAAA", "mimeType": "image/png"},
        {"type": "text", "text": "first-text"},
        {"type": "text", "text": "second-text"}
    ]}))
    .into();
    assert_eq!(r.content, "first-text");
}

#[test]
fn non_text_only_becomes_block_count() {
    let r: ToolResult = result(json!({"content": [
        {"type": "image", "data": "AAAA", "mimeType": "image/png"},
        {"type": "audio", "data": "AAAA", "mimeType": "audio/wav"},
        {"type": "resource_link", "uri": "file:///x", "name": "x"}
    ]}))
    .into();
    assert_eq!(r.content, "[3 content blocks]");
}

#[test]
fn empty_content_becomes_empty_string() {
    let r: ToolResult = result(json!({"content": []})).into();
    assert_eq!(r.content, "");
    assert!(!r.is_error);
}

#[test]
fn is_error_mapping() {
    let t: ToolResult = result(json!({"content": [{"type": "text", "text": "x"}], "isError": true})).into();
    assert!(t.is_error);
    let f: ToolResult = result(json!({"content": [{"type": "text", "text": "x"}], "isError": false})).into();
    assert!(!f.is_error);
    let none: ToolResult = result(json!({"content": [{"type": "text", "text": "x"}]})).into();
    assert!(!none.is_error, "missing isError maps to false");
    // Owned and borrowed conversions agree.
    let owned = result(json!({"content": [{"type": "text", "text": "y"}], "isError": true}));
    let by_ref = ToolResult::from(&owned);
    let by_val = ToolResult::from(owned);
    assert_eq!((by_ref.content, by_ref.is_error), (by_val.content, by_val.is_error));
}

#[test]
fn tool_schema_conversion_preserves_json_shape() {
    let schema = json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object",
        "properties": {
            "path": {"type": "string", "description": "dir"},
            "depth": {"type": "integer", "minimum": 0}
        },
        "required": ["path"],
        "additionalProperties": false
    });
    let t = tool(json!({
        "name": "list_directory",
        "title": "List",
        "description": "Lists a directory",
        "inputSchema": schema.clone(),
        "annotations": {"readOnlyHint": true}
    }));
    let def = ToolDefinition::from(&t);
    assert_eq!(def.name, "list_directory");
    assert_eq!(def.description, "Lists a directory");
    assert_eq!(def.parameters, schema, "schema must pass through verbatim");
    // Serialized ToolDefinition shape (what the LLM layer consumes).
    assert_eq!(
        serde_json::to_value(&def).unwrap(),
        json!({"name": "list_directory", "description": "Lists a directory", "inputSchema": schema})
    );
}

#[test]
fn tool_without_description_gets_empty_string() {
    let t = tool(json!({"name": "t", "inputSchema": {"type": "object"}}));
    let defs = tools_to_definitions(&[t]);
    assert_eq!(defs.len(), 1);
    assert_eq!(defs[0].description, "");
    assert_eq!(defs[0].parameters, json!({"type": "object"}));
}

#[test]
fn definition_to_tool_round_trip_and_fallback() {
    let def = ToolDefinition {
        name: "n".into(),
        description: "d".into(),
        parameters: json!({"type": "object", "properties": {"a": {"type": "string"}}, "required": ["a"]}),
    };
    let t = Tool::from(&def);
    assert_eq!(t.name, "n");
    assert_eq!(t.description.as_deref(), Some("d"));
    assert_eq!(serde_json::to_value(t.input_schema.as_ref()).unwrap(), def.parameters);
    let back = ToolDefinition::from(t);
    assert_eq!(back.parameters, def.parameters);

    // Non-object parameters → minimal empty-object schema (as before).
    let bad = ToolDefinition { name: "b".into(), description: "".into(), parameters: json!("nope") };
    let t = Tool::from(bad);
    assert_eq!(
        serde_json::to_value(t.input_schema.as_ref()).unwrap(),
        json!({"type": "object", "properties": {}, "required": []})
    );
}

#[test]
fn tool_call_to_params_shapes() {
    let obj = tool_call_to_params(&ToolCall { id: "1".into(), name: "x".into(), parameters: json!({"a": 1}) });
    assert_eq!(obj.name, "x");
    assert_eq!(obj.arguments, Some(json!({"a": 1}).as_object().unwrap().clone()));

    let null = tool_call_to_params(&ToolCall { id: "2".into(), name: "x".into(), parameters: serde_json::Value::Null });
    assert_eq!(null.arguments, None);

    let scalar = tool_call_to_params(&ToolCall { id: "3".into(), name: "x".into(), parameters: json!(5) });
    assert_eq!(scalar.arguments, Some(json!({"value": 5}).as_object().unwrap().clone()));

    // Wire shape sent to the server.
    let wire = serde_json::to_value(&obj).unwrap();
    assert_eq!(wire["name"], "x");
    assert_eq!(wire["arguments"], json!({"a": 1}));
}
