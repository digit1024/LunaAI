//! `mcp_config.json` as a read/write store (servers added, edited and removed
//! from the apps).
//!
//! The file stays the source of truth and hand-editable:
//! - the original JSON document is kept as a `serde_json::Value`; edits are
//!   merged into it, so unknown top-level keys and unknown per-server keys
//!   survive a save;
//! - values are stored as written (`${env:VAR}` references are kept); the
//!   in-memory [`MCPConfig`] handed to the registry is the env-expanded view;
//! - saves are atomic (temp file in the same directory + rename). A new file
//!   is created with mode 0600 (it may hold header values / client secrets);
//!   an existing file keeps its permissions.

use super::{MCPConfig, MCPServerConfig};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Keys of a server entry owned by [`MCPServerConfig`]. Any other key of an
/// entry is preserved as is.
const KNOWN_SERVER_KEYS: &[&str] = &[
    "command",
    "args",
    "env",
    "url",
    "type",
    "headers",
    "auth",
    "display_name",
    "disabled",
    "serialize_calls",
    "tools_policies",
];

#[derive(Debug, thiserror::Error)]
pub enum McpStoreError {
    #[error("MCP server '{0}' is not configured")]
    NotFound(String),
    #[error("an MCP server named '{0}' already exists")]
    Exists(String),
    #[error("mcp_config.json: {0}")]
    Io(String),
    #[error("mcp_config.json is not valid: {0}")]
    Parse(String),
}

struct Inner {
    /// The document as on disk (unexpanded), with unknown keys.
    raw: Value,
    /// Env-expanded view of `raw`.
    config: MCPConfig,
}

/// Owner of `mcp_config.json`: the path plus the live (expanded) config.
pub struct McpConfigStore {
    path: PathBuf,
    inner: Mutex<Inner>,
    /// Set when the file could not be loaded: edits are refused so the
    /// broken file is never overwritten.
    read_only: Option<String>,
}

impl std::fmt::Debug for McpConfigStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpConfigStore").field("path", &self.path).finish_non_exhaustive()
    }
}

/// Read and parse `path` (a missing file is an empty config).
fn read_document(path: &Path) -> Result<Value, McpStoreError> {
    if !path.exists() {
        return Ok(serde_json::json!({ "mcpServers": {} }));
    }
    let content = std::fs::read_to_string(path).map_err(|e| McpStoreError::Io(e.to_string()))?;
    let raw: Value = serde_json::from_str(&content).map_err(|e| McpStoreError::Parse(e.to_string()))?;
    if !raw.is_object() {
        return Err(McpStoreError::Parse("the top level must be a JSON object".into()));
    }
    Ok(raw)
}

/// Env-expanded config of a raw document.
fn expanded(raw: &Value) -> Result<MCPConfig, McpStoreError> {
    let mut config: MCPConfig = serde_json::from_value(raw.clone()).map_err(|e| McpStoreError::Parse(e.to_string()))?;
    config.expand_env_vars();
    Ok(config)
}

fn servers_mut(raw: &mut Value) -> &mut Map<String, Value> {
    let root = raw.as_object_mut().expect("checked on load");
    let servers = root.entry("mcpServers").or_insert_with(|| Value::Object(Map::new()));
    if !servers.is_object() {
        *servers = Value::Object(Map::new());
    }
    servers.as_object_mut().expect("just set")
}

/// Merge `cfg` into an existing entry: known keys are replaced (or removed
/// when `cfg` omits them), unknown keys are kept.
fn merge_entry(entry: &mut Value, cfg: &MCPServerConfig) -> Result<(), McpStoreError> {
    let new = serde_json::to_value(cfg).map_err(|e| McpStoreError::Parse(e.to_string()))?;
    let Value::Object(new) = new else {
        return Err(McpStoreError::Parse("server entry is not an object".into()));
    };
    if !entry.is_object() {
        *entry = Value::Object(Map::new());
    }
    let obj = entry.as_object_mut().expect("just set");
    for key in KNOWN_SERVER_KEYS {
        match new.get(*key) {
            Some(v) => {
                obj.insert((*key).to_string(), v.clone());
            }
            None => {
                obj.remove(*key);
            }
        }
    }
    Ok(())
}

/// Atomically replace `path` with `content`: temp file in the same
/// directory, fsync, rename. Keeps an existing file's permissions; a new
/// file gets 0600.
fn write_atomic(path: &Path, content: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("mcp_config.json");
    let tmp = dir.join(format!(".{file_name}.tmp-{}", uuid::Uuid::new_v4().simple()));
    let existing = std::fs::metadata(path).ok().map(|m| m.permissions());
    let result = (|| {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(content)?;
        if let Some(perms) = existing {
            f.set_permissions(perms)?;
        }
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

impl McpConfigStore {
    /// Load `path` (missing file: empty config, created on the first save).
    pub fn load(path: impl Into<PathBuf>) -> Result<Self, McpStoreError> {
        let path = path.into();
        let raw = read_document(&path)?;
        let config = expanded(&raw)?;
        Ok(Self { path, inner: Mutex::new(Inner { raw, config }), read_only: None })
    }

    /// A store at `path` holding `config` (already expanded); the first
    /// save writes `config` plus the change.
    pub fn with_config(path: impl Into<PathBuf>, config: MCPConfig) -> Self {
        let raw = serde_json::to_value(&config).unwrap_or_else(|_| serde_json::json!({ "mcpServers": {} }));
        let raw = if raw.is_object() { raw } else { serde_json::json!({ "mcpServers": {} }) };
        Self { path: path.into(), inner: Mutex::new(Inner { raw, config }), read_only: None }
    }

    /// A store serving `config` (e.g. the `[mcp]` fallback from config.toml)
    /// that refuses every edit with `reason` (the file failed to load and
    /// must not be overwritten).
    pub fn read_only(path: impl Into<PathBuf>, config: MCPConfig, reason: impl Into<String>) -> Self {
        let mut store = Self::with_config(path, config);
        store.read_only = Some(reason.into());
        store
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The live, env-expanded config.
    pub fn snapshot(&self) -> MCPConfig {
        self.lock().config.clone()
    }

    /// Entry of `name` as written in the file (`${env:VAR}` unexpanded).
    pub fn raw_server(&self, name: &str) -> Option<MCPServerConfig> {
        let inner = self.lock();
        let entry = inner.raw.get("mcpServers")?.get(name)?.clone();
        serde_json::from_value(entry).ok()
    }

    #[cfg(test)]
    pub fn contains(&self, name: &str) -> bool {
        self.lock().config.servers.contains_key(name)
    }

    /// Configured server names.
    pub fn names(&self) -> Vec<String> {
        self.lock().config.servers.keys().cloned().collect()
    }

    /// Apply `edit` to a copy of the document, save it, then swap it in
    /// (the live config only changes once the file is written).
    fn commit(&self, edit: impl FnOnce(&mut Value) -> Result<(), McpStoreError>) -> Result<MCPConfig, McpStoreError> {
        if let Some(reason) = &self.read_only {
            return Err(McpStoreError::Io(format!("editing is disabled: {reason}")));
        }
        let mut inner = self.lock();
        let mut raw = inner.raw.clone();
        edit(&mut raw)?;
        let config = expanded(&raw)?;
        let text = serde_json::to_string_pretty(&raw).map_err(|e| McpStoreError::Parse(e.to_string()))?;
        write_atomic(&self.path, format!("{text}\n").as_bytes()).map_err(|e| McpStoreError::Io(e.to_string()))?;
        inner.raw = raw;
        inner.config = config.clone();
        Ok(config)
    }

    /// Add a server (values as given; `${env:VAR}` is expanded in the live
    /// view only). Returns the expanded entry.
    pub fn add(&self, name: &str, cfg: MCPServerConfig) -> Result<MCPServerConfig, McpStoreError> {
        let config = self.commit(|raw| {
            let servers = servers_mut(raw);
            if servers.contains_key(name) {
                return Err(McpStoreError::Exists(name.into()));
            }
            let mut entry = Value::Object(Map::new());
            merge_entry(&mut entry, &cfg)?;
            servers.insert(name.to_string(), entry);
            Ok(())
        })?;
        config.servers.get(name).cloned().ok_or_else(|| McpStoreError::NotFound(name.into()))
    }

    /// Edit a server: `edit` gets the entry as written (unexpanded); unknown
    /// keys of the entry are kept. Returns the expanded entry.
    pub fn update(
        &self,
        name: &str,
        edit: impl FnOnce(&mut MCPServerConfig),
    ) -> Result<MCPServerConfig, McpStoreError> {
        let config = self.commit(|raw| {
            let servers = servers_mut(raw);
            let entry = servers.get_mut(name).ok_or_else(|| McpStoreError::NotFound(name.into()))?;
            let mut cfg: MCPServerConfig =
                serde_json::from_value(entry.clone()).map_err(|e| McpStoreError::Parse(e.to_string()))?;
            edit(&mut cfg);
            merge_entry(entry, &cfg)
        })?;
        config.servers.get(name).cloned().ok_or_else(|| McpStoreError::NotFound(name.into()))
    }

    /// Remove a server.
    pub fn remove(&self, name: &str) -> Result<(), McpStoreError> {
        self.commit(|raw| {
            servers_mut(raw)
                .remove(name)
                .map(|_| ())
                .ok_or_else(|| McpStoreError::NotFound(name.into()))
        })
        .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("luna_mcp_store_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("mcp_config.json")
    }

    fn read(path: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    const DOC: &str = r#"{
        "comment": "kept",
        "mcpServers": {
            "fs": {"command": "npx", "args": ["-y", "pkg"], "x-note": "mine", "env": {"T": "${env:LUNA_STORE_TEST_UNSET}"}},
            "dw": {"url": "https://mcp.deepwiki.com/mcp", "display_name": "DeepWiki"}
        },
        "extra": {"nested": [1, 2]}
    }"#;

    #[test]
    fn missing_file_is_empty_and_first_save_creates_0600() {
        let path = temp_path();
        let store = McpConfigStore::load(&path).unwrap();
        assert!(store.snapshot().servers.is_empty());
        store
            .add("dw", MCPServerConfig { url: Some("https://mcp.deepwiki.com/mcp".into()), ..Default::default() })
            .unwrap();
        let v = read(&path);
        assert_eq!(v["mcpServers"]["dw"]["url"], "https://mcp.deepwiki.com/mcp");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn edits_preserve_unknown_keys_and_env_references() {
        let path = temp_path();
        std::fs::write(&path, DOC).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        }
        let store = McpConfigStore::load(&path).unwrap();
        // Live view is expanded (unset var -> ""), the file keeps the reference.
        assert_eq!(store.snapshot().servers["fs"].env["T"], "");
        assert_eq!(store.raw_server("fs").unwrap().env["T"], "${env:LUNA_STORE_TEST_UNSET}");

        store
            .add(
                "c7",
                MCPServerConfig {
                    url: Some("https://mcp.context7.com/mcp".into()),
                    headers: [("K".to_string(), "${env:LUNA_STORE_TEST_UNSET}".to_string())].into(),
                    ..Default::default()
                },
            )
            .unwrap();
        store.update("fs", |c| c.display_name = Some("Files".into())).unwrap();
        store.update("dw", |c| c.display_name = None).unwrap();

        let v = read(&path);
        assert_eq!(v["comment"], "kept");
        assert_eq!(v["extra"]["nested"], serde_json::json!([1, 2]));
        assert_eq!(v["mcpServers"]["fs"]["x-note"], "mine", "unknown per-server key kept");
        assert_eq!(v["mcpServers"]["fs"]["env"]["T"], "${env:LUNA_STORE_TEST_UNSET}");
        assert_eq!(v["mcpServers"]["fs"]["display_name"], "Files");
        assert!(v["mcpServers"]["dw"].get("display_name").is_none(), "cleared key removed");
        assert_eq!(v["mcpServers"]["c7"]["headers"]["K"], "${env:LUNA_STORE_TEST_UNSET}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o640, "perms kept");
        }

        // Round trip: a fresh load sees the same config.
        let again = McpConfigStore::load(&path).unwrap();
        let mut names = again.names();
        names.sort();
        assert_eq!(names, ["c7", "dw", "fs"]);
        assert_eq!(again.snapshot().servers["fs"].display_name.as_deref(), Some("Files"));

        store.remove("c7").unwrap();
        assert!(read(&path)["mcpServers"].get("c7").is_none());
        assert!(!store.contains("c7"));
        assert!(matches!(store.remove("c7"), Err(McpStoreError::NotFound(_))));
        assert!(matches!(store.add("fs", MCPServerConfig::default()), Err(McpStoreError::Exists(_))));
        assert!(matches!(store.update("nope", |_| {}), Err(McpStoreError::NotFound(_))));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn save_is_atomic_and_leaves_no_temp_files() {
        let path = temp_path();
        std::fs::write(&path, DOC).unwrap();
        let store = McpConfigStore::load(&path).unwrap();
        for i in 0..5 {
            store.update("dw", |c| c.display_name = Some(format!("DW {i}"))).unwrap();
        }
        let entries: Vec<String> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, ["mcp_config.json"], "no temp files left behind");
        // A failed save (directory in the way) keeps the old live config and file.
        let dir_path = path.parent().unwrap().join("blocked.json");
        std::fs::create_dir_all(dir_path.join("x")).unwrap();
        let blocked = McpConfigStore::with_config(&dir_path, MCPConfig::default());
        assert!(matches!(blocked.add("a", MCPServerConfig::default()), Err(McpStoreError::Io(_))));
        assert!(!blocked.contains("a"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn invalid_document_is_an_error() {
        let path = temp_path();
        std::fs::write(&path, "[1,2]").unwrap();
        assert!(matches!(McpConfigStore::load(&path), Err(McpStoreError::Parse(_))));
        std::fs::write(&path, "{not json").unwrap();
        assert!(matches!(McpConfigStore::load(&path), Err(McpStoreError::Parse(_))));
        // The fallback store never overwrites the broken file.
        let ro = McpConfigStore::read_only(&path, MCPConfig::default(), "broken");
        assert!(matches!(ro.add("a", MCPServerConfig::default()), Err(McpStoreError::Io(_))));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{not json");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
