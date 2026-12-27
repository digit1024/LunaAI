//! Embedded agent skills: one `get_skill_<name>` tool per `SKILL.md`.
//!
//! Replaces the `agent-skills-mcp` server (tool mode) with the same tool names.
//! The folder is scanned whenever a registry is built (every agent run), so new
//! skills need no restart.

mod catalog;

use super::{EmbeddedTool, SKILLS_SCOPE};
use crate::config::SkillsToolConfig;
use crate::llm::{ToolCall, ToolDefinition, ToolResult};
use async_trait::async_trait;
use catalog::Skill;

pub struct SkillsTool {
    skills: Vec<Skill>,
}

impl SkillsTool {
    pub fn new(config: &SkillsToolConfig) -> Self {
        Self { skills: catalog::scan(&config.resolved_folder()) }
    }
}

#[async_trait]
impl EmbeddedTool for SkillsTool {
    fn scope(&self) -> Option<&'static str> {
        Some(SKILLS_SCOPE)
    }

    fn definitions(&self) -> Vec<ToolDefinition> {
        self.skills
            .iter()
            .map(|s| ToolDefinition {
                name: s.tool_name.clone(),
                description: format!(
                    "Returns the content of the skill file at: {}\n\n## Skill Description\n{}\n",
                    s.path.display(),
                    s.description
                ),
                parameters: serde_json::json!({"type": "object", "properties": {}}),
            })
            .collect()
    }

    fn names(&self) -> Vec<String> {
        self.skills.iter().map(|s| s.tool_name.clone()).collect()
    }

    async fn execute(&self, call: &ToolCall) -> ToolResult {
        let result = match self.skills.iter().find(|s| s.tool_name == call.name) {
            Some(skill) => catalog::read_body(&skill.path),
            None => Err(format!("Unknown skill tool: {}", call.name)),
        };
        super::into_tool_result(result)
    }
}
