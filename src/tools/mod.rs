//! Embedded (compiled-in) tools that used to be external MCP servers.
//!
//! Each tool implements [`EmbeddedTool`]; [`EmbeddedToolRegistry`] is built from
//! `[embedded_tools]` config and wired into the agentic loop. Names are kept
//! identical to the MCP servers they replace (`shell_execute`, `get_current_time`,
//! `convert_time`, `get_skill_*`, file tools) so existing prompts/skills keep working.

pub mod filesystem;
pub mod shell;
pub mod skills;
pub mod time;
pub mod time_format;
pub mod validator;

use crate::config::EmbeddedToolsConfig;
use crate::llm::{ToolCall, ToolDefinition, ToolResult};
use async_trait::async_trait;
use std::path::PathBuf;
use std::time::Duration;

/// Tool name exposed by the embedded shell tool.
pub const SHELL_TOOL_NAME: &str = "shell_execute";
/// Tool name exposed by the embedded time tool (current time).
pub const TIME_GET_TOOL_NAME: &str = "get_current_time";
/// Tool name exposed by the embedded time tool (timezone conversion).
pub const TIME_CONVERT_TOOL_NAME: &str = "convert_time";

/// Policy scope of the embedded file tools (id of the MCP server they replace).
pub const FILESYSTEM_SCOPE: &str = "filesystem";
/// Policy scope of the embedded skills tools (id of the MCP server they replace).
pub const SKILLS_SCOPE: &str = "skills";

/// A compiled-in tool. Implementations own their config and produce their own
/// tool definitions and execution results.
#[async_trait]
pub trait EmbeddedTool: Send + Sync {
    /// Definitions advertised to the model (only called for enabled tools).
    fn definitions(&self) -> Vec<ToolDefinition>;
    /// All tool names this implementation can execute.
    fn names(&self) -> Vec<String>;
    /// Id that a tools policy must list in `enabled_mcp` to get these tools,
    /// like the MCP server they replace. `None`: available to every policy.
    fn scope(&self) -> Option<&'static str> {
        None
    }
    /// True when the tool limits its own run time, so the per-call timeout of
    /// the agent loop must not cut it short.
    fn manages_timeout(&self) -> bool {
        false
    }
    /// Execute a tool call. Only called for names returned by [`Self::names`].
    async fn execute(&self, call: &ToolCall) -> ToolResult;
}

/// Registry of enabled embedded tools, built from `[embedded_tools]`.
pub struct EmbeddedToolRegistry {
    tools: Vec<Box<dyn EmbeddedTool>>,
}

impl EmbeddedToolRegistry {
    /// Build the registry, including only tools whose `enabled` flag is true.
    pub fn from_config(cfg: &EmbeddedToolsConfig) -> Self {
        let mut tools: Vec<Box<dyn EmbeddedTool>> = Vec::new();
        if cfg.shell.enabled {
            tools.push(Box::new(shell::ShellTool::new(cfg.shell.clone())));
        }
        if cfg.time.enabled {
            tools.push(Box::new(time::TimeTool::new(cfg.time.clone())));
        }
        if cfg.filesystem.enabled {
            tools.push(Box::new(filesystem::FilesystemTool::new(&cfg.filesystem)));
        }
        if cfg.skills.enabled {
            tools.push(Box::new(skills::SkillsTool::new(&cfg.skills)));
        }
        Self { tools }
    }

    /// Definitions for all enabled embedded tools.
    pub fn definitions(&self) -> Vec<ToolDefinition> {
        self.tools.iter().flat_map(|t| t.definitions()).collect()
    }

    /// All enabled embedded tools with their policy scope.
    pub fn scoped_names(&self) -> Vec<ScopedName> {
        self.tools
            .iter()
            .flat_map(|t| t.names().into_iter().map(|name| ScopedName { scope: t.scope(), name }))
            .collect()
    }

    /// Dispatch a call to the owning embedded tool, or `None` if not ours.
    /// `limit` bounds tools that don't manage their own timeout.
    pub async fn dispatch(&self, call: &ToolCall, limit: Duration) -> Option<ToolResult> {
        let tool = self.tools.iter().find(|t| t.names().contains(&call.name))?;
        if tool.manages_timeout() {
            return Some(tool.execute(call).await);
        }
        Some(tokio::time::timeout(limit, tool.execute(call)).await.unwrap_or_else(|_| {
            tracing::error!(tool = %call.name, timeout_secs = limit.as_secs(), "Embedded tool call timed out");
            into_tool_result(Err(format!("Tool '{}' timed out after {}s", call.name, limit.as_secs())))
        }))
    }
}

/// Name of an embedded tool plus the scope that gates it, see
/// [`EmbeddedTool::scope`].
#[derive(Debug, Clone, PartialEq)]
pub struct ScopedName {
    pub scope: Option<&'static str>,
    pub name: String,
}

/// Convenience: names of enabled embedded tools for a config (used by policy).
pub fn enabled_tool_names(cfg: &EmbeddedToolsConfig) -> Vec<ScopedName> {
    EmbeddedToolRegistry::from_config(cfg).scoped_names()
}

/// Expand a leading `~` to the home directory.
pub(crate) fn expand_home(raw: &str) -> PathBuf {
    let rest = if raw == "~" { Some("") } else { raw.strip_prefix("~/") };
    match (rest, dirs::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(raw),
    }
}

/// Success or error message as a [`ToolResult`].
fn into_tool_result(result: Result<String, String>) -> ToolResult {
    let is_error = result.is_err();
    ToolResult { content: result.unwrap_or_else(|e| e), is_error }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::llm::ToolCall;

    const LIMIT: Duration = Duration::from_secs(5);

    fn call(name: &str, params: serde_json::Value) -> ToolCall {
        ToolCall {
            id: "t".to_string(),
            name: name.to_string(),
            parameters: params,
        }
    }

    #[test]
    fn parses_embedded_tools_from_toml() {
        let dir = std::env::temp_dir().join(format!("luna_embedded_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            r#"
default = "p"
[profiles.p]
model_preset = "m"
tools_policy = "default"
[model_presets.m]
backend = "openai"
model = "x"
endpoint = "http://localhost"
api_key = "k"
[embedded_tools.shell]
enabled = true
allow_commands = ["echo"]
[embedded_tools.time]
enabled = false
"#,
        )
        .unwrap();

        let cfg = AppConfig::load_from_path(Some(&path)).unwrap();
        assert!(cfg.embedded_tools.shell.enabled);
        assert_eq!(cfg.embedded_tools.shell.allow_commands, vec!["echo".to_string()]);
        assert_eq!(cfg.embedded_tools.shell.max_timeout_secs, 300); // default fills in
        assert!(!cfg.embedded_tools.time.enabled);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn registry_dispatches_shell_and_time() {
        let mut cfg = EmbeddedToolsConfig::default();
        cfg.shell.allow_commands = vec!["echo".to_string()];

        let registry = EmbeddedToolRegistry::from_config(&cfg);
        let names: Vec<String> = registry.scoped_names().into_iter().map(|n| n.name).collect();
        assert!(names.contains(&SHELL_TOOL_NAME.to_string()));
        assert!(names.contains(&TIME_GET_TOOL_NAME.to_string()));

        let shell = registry
            .dispatch(&call(SHELL_TOOL_NAME, serde_json::json!({"command": ["echo", "hi"]})), LIMIT)
            .await
            .expect("shell tool dispatched");
        assert!(!shell.is_error, "{}", shell.content);
        assert!(shell.content.contains("hi"));

        let time = registry
            .dispatch(&call(
                TIME_GET_TOOL_NAME,
                serde_json::json!({"timezone": "UTC"}),
            ), LIMIT)
            .await
            .expect("time tool dispatched");
        assert!(!time.is_error, "{}", time.content);

        assert!(registry.dispatch(&call("nope", serde_json::json!({})), LIMIT).await.is_none());
    }

    #[tokio::test]
    async fn skills_are_scoped_and_read_on_call() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("SKILL.md");
        std::fs::write(&file, "---\nname: mail\ndescription: Reads mail\n---\nold").unwrap();
        let mut cfg = EmbeddedToolsConfig::default();
        cfg.skills.folder = Some(dir.path().display().to_string());
        let registry = EmbeddedToolRegistry::from_config(&cfg);

        let expected = ScopedName { scope: Some(SKILLS_SCOPE), name: "get_skill_mail".into() };
        assert!(registry.scoped_names().contains(&expected));
        let definitions = registry.definitions();
        assert!(definitions.iter().any(|d| d.name == "get_skill_mail" && d.description.contains("Reads mail")));

        std::fs::write(&file, "---\nname: mail\n---\nnew").unwrap();
        let skill = call("get_skill_mail", serde_json::json!({}));
        assert_eq!(registry.dispatch(&skill, LIMIT).await.unwrap().content, "new");
        std::fs::remove_file(&file).unwrap();
        assert!(registry.dispatch(&skill, LIMIT).await.unwrap().is_error);
    }

    /// Sleeps for a minute; `manages_timeout` is configurable.
    struct Slow(bool);

    #[async_trait]
    impl EmbeddedTool for Slow {
        fn definitions(&self) -> Vec<ToolDefinition> {
            Vec::new()
        }
        fn names(&self) -> Vec<String> {
            vec!["slow".to_string()]
        }
        fn manages_timeout(&self) -> bool {
            self.0
        }
        async fn execute(&self, _call: &ToolCall) -> ToolResult {
            tokio::time::sleep(Duration::from_secs(60)).await;
            into_tool_result(Ok("done".to_string()))
        }
    }

    #[tokio::test]
    async fn dispatch_times_out_unless_the_tool_manages_it() {
        tokio::time::pause();
        for (manages, expected) in [(false, "Tool 'slow' timed out after 5s"), (true, "done")] {
            let registry = EmbeddedToolRegistry { tools: vec![Box::new(Slow(manages))] };
            let result = registry.dispatch(&call("slow", serde_json::json!({})), LIMIT).await.unwrap();
            assert_eq!(result.content, expected);
            assert_eq!(result.is_error, !manages);
        }
    }
}
