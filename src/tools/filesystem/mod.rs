//! Embedded filesystem tools.
//!
//! Replace `@modelcontextprotocol/server-filesystem` with the same tool names
//! and arguments, except `read_media_file` (its result never reached the
//! model). Access is limited to `allowed_directories`; with none, no tools are
//! offered.

mod access;
mod edit;
mod read;
mod write;

use super::{into_tool_result, EmbeddedTool, FILESYSTEM_SCOPE};
use crate::config::FilesystemToolConfig;
use crate::llm::{ToolCall, ToolDefinition, ToolResult};
use access::PathGuard;
use async_trait::async_trait;
use edit::Edit;
use read::{Slice, WALK_TIME_LIMIT};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

pub struct FilesystemTool {
    inner: Arc<Inner>,
}

struct Inner {
    guard: PathGuard,
    read_limit: usize,
}

#[derive(Deserialize)]
struct PathArgs {
    path: String,
}

#[derive(Deserialize)]
struct ReadArgs {
    path: String,
    head: Option<usize>,
    tail: Option<usize>,
}

#[derive(Deserialize)]
struct ReadManyArgs {
    paths: Vec<String>,
}

#[derive(Deserialize)]
struct WriteArgs {
    path: String,
    content: String,
}

#[derive(Deserialize)]
struct EditArgs {
    path: String,
    edits: Vec<Edit>,
    #[serde(default, rename = "dryRun")]
    dry_run: bool,
}

#[derive(Deserialize, Default, PartialEq)]
#[serde(rename_all = "lowercase")]
enum SortBy {
    #[default]
    Name,
    Size,
}

#[derive(Deserialize)]
struct ListSizesArgs {
    path: String,
    #[serde(default, rename = "sortBy")]
    sort_by: SortBy,
}

#[derive(Deserialize)]
struct TreeArgs {
    path: String,
    #[serde(default, rename = "excludePatterns")]
    exclude: Vec<String>,
}

#[derive(Deserialize)]
struct SearchArgs {
    path: String,
    pattern: String,
    #[serde(default, rename = "excludePatterns")]
    exclude: Vec<String>,
}

#[derive(Deserialize)]
struct MoveArgs {
    source: String,
    destination: String,
}

fn args<T: DeserializeOwned>(call: &ToolCall) -> Result<T, String> {
    T::deserialize(&call.parameters).map_err(|e| format!("Invalid arguments for {}: {e}", call.name))
}

impl FilesystemTool {
    pub fn new(config: &FilesystemToolConfig) -> Self {
        Self {
            inner: Arc::new(Inner {
                guard: PathGuard::new(&config.allowed_directories),
                read_limit: config.read_limit_bytes,
            }),
        }
    }
}

impl Inner {
    fn run(&self, call: &ToolCall) -> Result<String, String> {
        let guard = &self.guard;
        match call.name.as_str() {
            "read_file" | "read_text_file" => {
                let a: ReadArgs = args(call)?;
                let slice = match (a.head, a.tail) {
                    (Some(_), Some(_)) => return Err("Cannot specify both head and tail".to_string()),
                    (Some(n), None) => Slice::Head(n),
                    (None, Some(n)) => Slice::Tail(n),
                    (None, None) => Slice::All,
                };
                read::read_text(&guard.existing(&a.path)?, slice, self.read_limit)
            }
            "read_multiple_files" => {
                let a: ReadManyArgs = args(call)?;
                Ok(self.read_many(&a.paths))
            }
            "list_directory" => {
                let a: PathArgs = args(call)?;
                read::list(&guard.existing(&a.path)?)
            }
            "list_directory_with_sizes" => {
                let a: ListSizesArgs = args(call)?;
                read::list_with_sizes(&guard.existing(&a.path)?, a.sort_by == SortBy::Size)
            }
            "directory_tree" => {
                let a: TreeArgs = args(call)?;
                read::tree(&guard.existing(&a.path)?, &a.exclude, WALK_TIME_LIMIT)
            }
            "search_files" => {
                let a: SearchArgs = args(call)?;
                read::search(guard, &guard.existing(&a.path)?, &a.pattern, &a.exclude, WALK_TIME_LIMIT)
            }
            "get_file_info" => {
                let a: PathArgs = args(call)?;
                read::info(&guard.existing(&a.path)?)
            }
            "list_allowed_directories" => {
                Ok(format!("Allowed directories:\n{}", guard.directories().join("\n")))
            }
            "write_file" => {
                let a: WriteArgs = args(call)?;
                write::write_file(&guard.maybe_new(&a.path)?, &a.content)?;
                Ok(format!("Successfully wrote to {}", a.path))
            }
            "edit_file" => {
                let a: EditArgs = args(call)?;
                write::edit_file(&guard.existing(&a.path)?, &a.edits, a.dry_run)
            }
            "create_directory" => {
                let a: PathArgs = args(call)?;
                write::create_directory(&guard.maybe_new(&a.path)?)?;
                Ok(format!("Successfully created directory {}", a.path))
            }
            "move_file" => {
                let a: MoveArgs = args(call)?;
                write::move_entry(&guard.entry(&a.source)?, &guard.entry(&a.destination)?)?;
                Ok(format!("Successfully moved {} to {}", a.source, a.destination))
            }
            other => Err(format!("Unknown filesystem tool: {other}")),
        }
    }

    /// The files share one read limit; a failed read doesn't stop the others.
    fn read_many(&self, paths: &[String]) -> String {
        let mut left = self.read_limit;
        let mut parts = Vec::with_capacity(paths.len());
        for path in paths {
            let text = self.guard.existing(path).and_then(|p| read::read_text(&p, Slice::All, left));
            parts.push(match text {
                Ok(text) => {
                    left = left.saturating_sub(text.len());
                    format!("{path}:\n{text}\n")
                }
                Err(e) => format!("{path}: Error - {e}"),
            });
        }
        parts.join("\n---\n")
    }
}

#[async_trait]
impl EmbeddedTool for FilesystemTool {
    fn scope(&self) -> Option<&'static str> {
        Some(FILESYSTEM_SCOPE)
    }

    fn definitions(&self) -> Vec<ToolDefinition> {
        if self.inner.guard.is_empty() { Vec::new() } else { definitions() }
    }

    fn names(&self) -> Vec<String> {
        self.definitions().into_iter().map(|d| d.name).collect()
    }

    async fn execute(&self, call: &ToolCall) -> ToolResult {
        let (inner, call) = (self.inner.clone(), call.clone());
        let result = tokio::task::spawn_blocking(move || inner.run(&call)).await;
        into_tool_result(result.unwrap_or_else(|e| Err(format!("Filesystem tool failed: {e}"))))
    }
}

fn definition(name: &str, description: &str, properties: Value, required: &[&str]) -> ToolDefinition {
    ToolDefinition {
        name: name.to_string(),
        description: format!("{description} Only works within allowed directories."),
        parameters: json!({"type": "object", "properties": properties, "required": required}),
    }
}

fn definitions() -> Vec<ToolDefinition> {
    let string = || json!({"type": "string"});
    let strings = || json!({"type": "array", "items": {"type": "string"}});
    let path = || json!({"path": string()});
    let exclude = || json!({"type": "array", "items": {"type": "string"}, "description": "Glob patterns to leave out"});
    let read = || {
        json!({
            "path": string(),
            "head": {"type": "integer", "minimum": 0, "description": "Return only the first N lines of the file"},
            "tail": {"type": "integer", "minimum": 0, "description": "Return only the last N lines of the file"}
        })
    };
    vec![
        definition("read_file", "Read a file as text. DEPRECATED: use read_text_file instead.", read(), &["path"]),
        definition(
            "read_text_file",
            "Read a file as text. Use 'head' or 'tail' (not both) to read only the first or last N lines. \
             Very long files are truncated.",
            read(),
            &["path"],
        ),
        definition(
            "read_multiple_files",
            "Read several files at once. Each file's content is returned with its path; a failed read doesn't \
             stop the others.",
            json!({"paths": strings()}),
            &["paths"],
        ),
        definition(
            "write_file",
            "Create a new file or completely overwrite an existing one. Overwrites without warning.",
            json!({"path": string(), "content": string()}),
            &["path", "content"],
        ),
        definition(
            "edit_file",
            "Edit a text file by replacing exact line sequences with new content. Edits apply in order, each to \
             the first match. Returns a git-style diff of the changes.",
            json!({
                "path": string(),
                "edits": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "oldText": {"type": "string", "description": "Text to search for - must match exactly"},
                            "newText": {"type": "string", "description": "Text to replace it with"}
                        },
                        "required": ["oldText", "newText"]
                    }
                },
                "dryRun": {"type": "boolean", "description": "Preview the diff without changing the file"}
            }),
            &["path", "edits"],
        ),
        definition(
            "create_directory",
            "Create a directory, including missing parents. Succeeds if it already exists.",
            path(),
            &["path"],
        ),
        definition(
            "list_directory",
            "List the files and directories in a path, marked [FILE] and [DIR].",
            path(),
            &["path"],
        ),
        definition(
            "list_directory_with_sizes",
            "List the files and directories in a path with their sizes, marked [FILE] and [DIR].",
            json!({"path": string(), "sortBy": {"type": "string", "enum": ["name", "size"], "description": "Sort order, default 'name'"}}),
            &["path"],
        ),
        definition(
            "directory_tree",
            "Get a recursive tree of a directory as JSON. Entries have 'name', 'type' (file/directory) and, for \
             directories, 'children'.",
            json!({"path": string(), "excludePatterns": exclude()}),
            &["path"],
        ),
        definition(
            "move_file",
            "Move or rename a file or directory. Fails if the destination exists.",
            json!({"source": string(), "destination": string()}),
            &["source", "destination"],
        ),
        definition(
            "search_files",
            "Recursively find files and directories by a glob pattern relative to 'path': '*.ext' matches in that \
             directory only, '**/*.ext' in all subdirectories. Returns full paths.",
            json!({"path": string(), "pattern": string(), "excludePatterns": exclude()}),
            &["path", "pattern"],
        ),
        definition(
            "get_file_info",
            "Get size, timestamps, type and permissions of a file or directory.",
            path(),
            &["path"],
        ),
        ToolDefinition {
            name: "list_allowed_directories".to_string(),
            description: "List the directories the file tools may access, including everything below them.".to_string(),
            parameters: json!({"type": "object", "properties": {}}),
        },
    ]
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
    use std::path::PathBuf;

    fn setup() -> (tempfile::TempDir, PathBuf, FilesystemTool) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let tool = FilesystemTool::new(&FilesystemToolConfig {
            allowed_directories: vec![root.display().to_string()],
            ..FilesystemToolConfig::default()
        });
        (dir, root, tool)
    }

    async fn call(tool: &FilesystemTool, name: &str, parameters: Value) -> Result<String, String> {
        let call = ToolCall { id: "t".into(), name: name.into(), parameters };
        let r = tool.execute(&call).await;
        if r.is_error { Err(r.content) } else { Ok(r.content) }
    }

    #[tokio::test]
    async fn no_allowed_directories_means_no_tools() {
        let tool = FilesystemTool::new(&FilesystemToolConfig::default());
        assert!(tool.names().is_empty());
        assert!(call(&tool, "read_file", json!({"path": "/etc/hostname"})).await.is_err());
    }

    #[tokio::test]
    async fn every_advertised_tool_is_implemented() {
        let (_d, _root, tool) = setup();
        for name in tool.names() {
            if let Err(e) = call(&tool, &name, json!({})).await {
                assert!(e.starts_with("Invalid arguments"), "{name}: {e}");
            }
        }
    }

    #[tokio::test]
    async fn write_edit_move_round_trip() {
        let (_d, root, tool) = setup();
        call(&tool, "create_directory", json!({"path": "x/y"})).await.unwrap();
        call(&tool, "write_file", json!({"path": "x/y/f", "content": "one\ntwo\n"})).await.unwrap();
        let edit = |dry| json!({"path": "x/y/f", "edits": [{"oldText": "two", "newText": "2"}], "dryRun": dry});
        assert!(call(&tool, "edit_file", edit(true)).await.unwrap().contains("+2"));
        assert_eq!(std::fs::read_to_string(root.join("x/y/f")).unwrap(), "one\ntwo\n");
        call(&tool, "edit_file", edit(false)).await.unwrap();
        call(&tool, "move_file", json!({"source": "x/y/f", "destination": "g"})).await.unwrap();
        assert_eq!(call(&tool, "read_text_file", json!({"path": "g"})).await.unwrap(), "one\n2\n");
        assert!(!root.join("x/y/f").exists());
    }

    #[tokio::test]
    async fn overwrite_keeps_inode_and_permissions() {
        let (_d, root, tool) = setup();
        let f = root.join("f");
        std::fs::write(&f, "a longer original").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o751)).unwrap();
        let before = std::fs::metadata(&f).unwrap();
        call(&tool, "write_file", json!({"path": "f", "content": "new"})).await.unwrap();
        let after = std::fs::metadata(&f).unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "new");
        assert_eq!((before.ino(), before.mode()), (after.ino(), after.mode()));
    }

    #[tokio::test]
    async fn move_never_overwrites() {
        let (_d, root, tool) = setup();
        std::fs::write(root.join("a"), "a").unwrap();
        std::fs::write(root.join("b"), "b").unwrap();
        symlink("/nonexistent", root.join("dangling")).unwrap();
        for to in ["b", "dangling"] {
            let e = call(&tool, "move_file", json!({"source": "a", "destination": to})).await.unwrap_err();
            assert!(e.contains("already exists"), "{e}");
        }
        assert_eq!(std::fs::read_to_string(root.join("b")).unwrap(), "b");
    }

    #[tokio::test]
    async fn writes_cannot_leave_the_allowed_directory() {
        let (_d, root, tool) = setup();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("f"), "keep").unwrap();
        symlink(outside.path(), root.join("link")).unwrap();
        let edits = json!([{"oldText": "keep", "newText": "x"}]);
        for (name, params) in [
            ("write_file", json!({"path": "link/f", "content": "x"})),
            ("write_file", json!({"path": "link/new", "content": "x"})),
            ("edit_file", json!({"path": "link/f", "edits": edits})),
            ("create_directory", json!({"path": "link/d"})),
            ("move_file", json!({"source": "link/f", "destination": "f"})),
        ] {
            let e = call(&tool, name, params).await.unwrap_err();
            assert!(e.starts_with("Access denied"), "{name}: {e}");
        }
        assert_eq!(std::fs::read_to_string(outside.path().join("f")).unwrap(), "keep");
        assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn edit_refuses_binary_files() {
        let (_d, root, tool) = setup();
        std::fs::write(root.join("bin"), b"a\xff").unwrap();
        let params = json!({"path": "bin", "edits": [{"oldText": "a", "newText": "b"}]});
        assert!(call(&tool, "edit_file", params).await.unwrap_err().contains("UTF-8"));
        assert_eq!(std::fs::read(root.join("bin")).unwrap(), b"a\xff");
    }

    #[tokio::test]
    async fn read_many_reports_errors_inline() {
        let (_d, root, tool) = setup();
        std::fs::write(root.join("a"), "A").unwrap();
        let out = call(&tool, "read_multiple_files", json!({"paths": ["missing", "a"]})).await.unwrap();
        assert!(out.starts_with("missing: Error - "), "{out}");
        assert!(out.ends_with("a:\nA\n"), "{out}");
    }

    #[tokio::test]
    async fn head_and_tail_are_exclusive() {
        let (_d, root, tool) = setup();
        std::fs::write(root.join("a"), "A").unwrap();
        assert!(call(&tool, "read_file", json!({"path": "a", "head": 1, "tail": 1})).await.is_err());
        // Some models send explicit nulls for optional arguments.
        assert!(call(&tool, "read_file", json!({"path": "a", "head": null})).await.is_ok());
    }
}
