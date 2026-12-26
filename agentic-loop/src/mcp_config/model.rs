use std::collections::HashMap;
use serde::{Deserialize, Serialize};

use crate::error::{AgenticLoopError, Result};

/// One MCP server entry from `mcp_config.json`.
///
/// Either a local stdio server (`command` + `args` + `env`) or a remote
/// Streamable HTTP server (`url` + optional `headers` / `auth`).
///
/// NOTE: this struct must stay field-for-field identical (names and serde
/// attributes) with `MCPServerConfig` in the root crate (`src/config/mod.rs`):
/// the server converts between them via a JSON round-trip.
#[derive(Deserialize, Clone, Serialize, PartialEq, Default)]
pub struct MCPServerConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>, // Per-server environment variables
    /// Remote MCP endpoint (Streamable HTTP). Wins over `command` when both are set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Optional explicit transport hint (`"stdio"` / `"http"` / `"streamable-http"`).
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    /// Static HTTP headers sent with every request (remote servers only).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub headers: HashMap<String, String>,
    /// OAuth settings (remote servers only). Not supported yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<McpAuthSettings>,
    /// Human-friendly name shown in the UI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Disabled servers are kept in config but never connected.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
    /// Run tool calls to this server one at a time (for servers that can't
    /// handle concurrent requests). Default: calls may run concurrently.
    /// Queued time doesn't count toward the agent loop's per-call timeout
    /// (the wait is bounded separately by the same timeout; a call that is
    /// still queued then fails without restarting the server). A call that
    /// times out after dispatch keeps the queue blocked until the restart
    /// decision is taken, so the next call goes to the restarted server.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub serialize_calls: bool,
    /// Tools policies (by name) that also get this server in scope, in
    /// addition to their `enabled_mcp` globs. Written when a server is added
    /// from the apps with "enable for profiles"; the host applies it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools_policies: Vec<String>,
}

/// OAuth client settings for a remote MCP server.
#[derive(Deserialize, Clone, Serialize, PartialEq, Default)]
pub struct McpAuthSettings {
    /// Pre-registered client id (skips dynamic client registration).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    /// Client secret; should come from `${env:VAR}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_metadata_url: Option<String>,
    /// Extra redirect URIs registered with the provider for a pre-registered
    /// `client_id` (e.g. `luna://oauth/callback` to sign in from the mobile
    /// app). The desktop loopback URI is always allowed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub redirect_uris: Vec<String>,
}

/// Sorted keys of a map; used by the redacting `Debug` impls so values
/// (headers, env) never reach logs.
fn sorted_keys(map: &HashMap<String, String>) -> Vec<&str> {
    let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
    keys.sort_unstable();
    keys
}

// Manual Debug: header and env values print as names only, the URL is
// redacted. Keep identical with the root crate's `MCPServerConfig`.
impl std::fmt::Debug for MCPServerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MCPServerConfig")
            .field("command", &self.command)
            .field("args", &super::redact::mask_secret_args(&self.args))
            .field("env", &sorted_keys(&self.env))
            .field("url", &self.url.as_deref().map(super::redact::redact_url))
            .field("transport", &self.transport)
            .field("headers", &sorted_keys(&self.headers))
            .field("auth", &self.auth)
            .field("display_name", &self.display_name)
            .field("disabled", &self.disabled)
            .field("serialize_calls", &self.serialize_calls)
            .field("tools_policies", &self.tools_policies)
            .finish()
    }
}

// Manual Debug: the client secret is never printed. Keep identical with the
// root crate's `McpAuthSettings`.
impl std::fmt::Debug for McpAuthSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpAuthSettings")
            .field("client_id", &self.client_id)
            .field("client_secret", &self.client_secret.as_ref().map(|_| "***"))
            .field("scope", &self.scope)
            .field("client_metadata_url", &self.client_metadata_url)
            .field("redirect_uris", &self.redirect_uris)
            .finish()
    }
}

/// Resolved transport for an MCP server entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpTransport {
    Stdio,
    StreamableHttp,
}

impl MCPServerConfig {
    fn transport_hint(&self) -> Option<String> {
        self.transport
            .as_deref()
            .map(|t| t.trim().to_ascii_lowercase())
    }

    /// Log configuration inconsistencies that don't prevent connecting
    /// (e.g. an explicit `type` contradicting the resolved transport).
    /// Call once per server when a config is loaded; `transport()` itself is
    /// side-effect free.
    pub fn validate(&self, server_name: &str) {
        let (Some(hint), Ok(resolved)) = (self.transport_hint(), self.transport()) else {
            return;
        };
        let contradicts = match resolved {
            McpTransport::StreamableHttp => hint == "stdio",
            McpTransport::Stdio => hint != "stdio",
        };
        if contradicts {
            let used = match resolved {
                McpTransport::StreamableHttp => "Streamable HTTP (url is set)",
                McpTransport::Stdio => "stdio (only command is set)",
            };
            tracing::warn!(
                server = %server_name,
                declared = %hint,
                "MCP server config: explicit \"type\" contradicts the resolved transport; using {used}"
            );
        }
    }

    /// Resolve which transport to use. `url` wins over `command`; an entry with
    /// neither (non-empty) is an error.
    pub fn transport(&self) -> Result<McpTransport> {
        let has_url = self.url.as_deref().is_some_and(|u| !u.trim().is_empty());
        let has_command = self
            .command
            .as_deref()
            .is_some_and(|c| !c.trim().is_empty());
        if has_url {
            if self.transport_hint().as_deref() == Some("sse") {
                return Err(AgenticLoopError::MCPConnectionError(
                    "MCP transport 'sse' is not supported; use Streamable HTTP".into(),
                ));
            }
            Ok(McpTransport::StreamableHttp)
        } else if has_command {
            Ok(McpTransport::Stdio)
        } else {
            Err(AgenticLoopError::MCPConnectionError(
                "MCP server config must set either \"url\" (remote) or \"command\" (stdio)".into(),
            ))
        }
    }
}

#[derive(Debug, Deserialize, Clone, Serialize)]
pub struct MCPServers {
    #[serde(rename = "mcpServers")]
    pub servers: HashMap<String, MCPServerConfig>,
}

impl Default for MCPServers {
    fn default() -> Self {
        Self::new()
    }
}

impl MCPServers {
    pub fn new() -> Self {
        Self {
            servers: HashMap::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stdio_only_parses_unchanged() {
        let c: MCPServerConfig =
            serde_json::from_str(r#"{"command":"npx","args":["-y","x"],"env":{"A":"b"}}"#).unwrap();
        assert_eq!(c.command.as_deref(), Some("npx"));
        assert_eq!(c.args, vec!["-y", "x"]);
        assert_eq!(c.env.get("A").map(String::as_str), Some("b"));
        assert!(c.url.is_none() && c.headers.is_empty() && c.auth.is_none() && !c.disabled);
        assert_eq!(c.transport().unwrap(), McpTransport::Stdio);
        // Serialization of a stdio entry does not grow new keys.
        let v = serde_json::to_value(&c).unwrap();
        let keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys.len(), 3, "{keys:?}");
    }

    #[test]
    fn remote_parses() {
        let c: MCPServerConfig = serde_json::from_str(
            r#"{"type":"http","url":"https://mcp.deepwiki.com/mcp",
                "headers":{"Authorization":"Bearer x"},
                "display_name":"DeepWiki","disabled":true,
                "auth":{"client_id":"abc","scope":"read"}}"#,
        )
        .unwrap();
        assert_eq!(c.url.as_deref(), Some("https://mcp.deepwiki.com/mcp"));
        assert_eq!(c.transport.as_deref(), Some("http"));
        assert!(c.command.is_none());
        assert!(c.args.is_empty());
        assert_eq!(c.headers.get("Authorization").map(String::as_str), Some("Bearer x"));
        assert_eq!(c.display_name.as_deref(), Some("DeepWiki"));
        assert!(c.disabled);
        let auth = c.auth.as_ref().unwrap();
        assert_eq!(auth.client_id.as_deref(), Some("abc"));
        assert_eq!(auth.scope.as_deref(), Some("read"));
        assert_eq!(c.transport().unwrap(), McpTransport::StreamableHttp);
    }

    #[test]
    fn transport_precedence_url_wins() {
        let c = MCPServerConfig {
            command: Some("npx".into()),
            url: Some("https://example.com/mcp".into()),
            ..Default::default()
        };
        assert_eq!(c.transport().unwrap(), McpTransport::StreamableHttp);
    }

    #[test]
    fn transport_neither_is_clear_error() {
        let c = MCPServerConfig::default();
        let err = c.transport().unwrap_err().to_string();
        assert!(err.contains("url") && err.contains("command"), "{err}");

        let blank = MCPServerConfig {
            command: Some("  ".into()),
            url: Some(String::new()),
            ..Default::default()
        };
        assert!(blank.transport().is_err());
    }

    #[test]
    fn transport_sse_rejected() {
        let c = MCPServerConfig {
            url: Some("https://example.com/sse".into()),
            transport: Some("sse".into()),
            ..Default::default()
        };
        assert!(c.transport().is_err());
    }

    // ---- Tester-added (PR1 verification) ----

    #[test]
    fn stdio_missing_args_ok_and_serializes_back_minimal() {
        let c: MCPServerConfig = serde_json::from_str(r#"{"command":"uvx"}"#).unwrap();
        assert_eq!(c.command.as_deref(), Some("uvx"));
        assert!(c.args.is_empty() && c.env.is_empty());
        assert_eq!(c.transport().unwrap(), McpTransport::Stdio);
        let v = serde_json::to_value(&c).unwrap();
        let mut keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, vec!["args", "command", "env"]);
    }

    #[test]
    fn streamable_http_type_value_parses_as_remote() {
        let c: MCPServerConfig = serde_json::from_str(
            r#"{"type":"streamable_http","url":"https://mcp.context7.com/mcp","headers":{"X-K":"v"}}"#,
        )
        .unwrap();
        assert_eq!(c.transport.as_deref(), Some("streamable_http"));
        assert_eq!(c.transport().unwrap(), McpTransport::StreamableHttp);
        assert_eq!(c.headers.get("X-K").map(String::as_str), Some("v"));
    }

    #[test]
    fn sse_error_message_is_clear() {
        for t in ["sse", "SSE", " sse "] {
            let c = MCPServerConfig {
                url: Some("https://example.com/sse".into()),
                transport: Some(t.into()),
                ..Default::default()
            };
            let err = c.transport().unwrap_err().to_string();
            assert!(err.contains("sse") && err.contains("not supported"), "{t}: {err}");
        }
    }

    #[test]
    fn empty_url_is_absent_falls_back_to_command() {
        let c: MCPServerConfig =
            serde_json::from_str(r#"{"command":"npx","url":""}"#).unwrap();
        assert_eq!(c.transport().unwrap(), McpTransport::Stdio);
        let c: MCPServerConfig =
            serde_json::from_str(r#"{"command":"npx","url":"   "}"#).unwrap();
        assert_eq!(c.transport().unwrap(), McpTransport::Stdio);
        let c: MCPServerConfig = serde_json::from_str(r#"{"url":""}"#).unwrap();
        assert!(c.transport().is_err());
    }

    #[test]
    fn sse_type_without_url_still_stdio_when_command_set() {
        // `type` is only consulted for remote entries.
        let c: MCPServerConfig =
            serde_json::from_str(r#"{"command":"npx","type":"sse"}"#).unwrap();
        assert_eq!(c.transport().unwrap(), McpTransport::Stdio);
    }

    #[test]
    fn debug_never_prints_secret_values() {
        let c = MCPServerConfig {
            url: Some("https://h.example/mcp?api_key=URLSECRET".into()),
            env: [("API_KEY".to_string(), "ENVSECRET".to_string())].into(),
            headers: [("Authorization".to_string(), "Bearer HDRSECRET".to_string())].into(),
            auth: Some(McpAuthSettings {
                client_id: Some("cid".into()),
                client_secret: Some("CLIENTSECRET".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let d = format!("{c:?}");
        for s in ["URLSECRET", "ENVSECRET", "HDRSECRET", "CLIENTSECRET"] {
            assert!(!d.contains(s), "leaked {s}: {d}");
        }
        assert!(d.contains("Authorization") && d.contains("API_KEY"), "{d}");
        assert!(d.contains(r#"client_secret: Some("***")"#), "{d}");
        assert!(d.contains("cid"), "{d}");
    }

    #[test]
    fn contradicting_type_still_resolves() {
        let http_with_stdio_hint = MCPServerConfig {
            url: Some("https://h/mcp".into()),
            transport: Some("stdio".into()),
            ..Default::default()
        };
        assert_eq!(http_with_stdio_hint.transport().unwrap(), McpTransport::StreamableHttp);
        let stdio_with_http_hint = MCPServerConfig {
            command: Some("npx".into()),
            transport: Some("http".into()),
            ..Default::default()
        };
        assert_eq!(stdio_with_http_hint.transport().unwrap(), McpTransport::Stdio);
    }

    #[test]
    fn tester_debug_hides_env_header_secret_values_incl_nested() {
        let raw = r#"{"mcpServers":{
            "stdio":{"command":"npx","args":["-y","pkg"],"env":{"GITHUB_TOKEN":"ENVVAL_GH_1","OTHER":"ENVVAL_2"}},
            "remote":{"url":"https://u:URLPW@h.example/s/a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6/mcp?k=URLQ#URLF",
                      "headers":{"Authorization":"Bearer HDRVAL_1","X-Api-Key":"HDRVAL_2"},
                      "auth":{"client_id":"cid","client_secret":"CSECRET_1","scope":"read"}}
        }}"#;
        let cfg: crate::mcp_config::MCPConfig = serde_json::from_str(raw).unwrap();
        for d in [format!("{cfg:?}"), format!("{cfg:#?}")] {
            for s in ["ENVVAL_GH_1", "ENVVAL_2", "HDRVAL_1", "HDRVAL_2", "CSECRET_1",
                      "URLPW", "URLQ", "URLF", "a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6"] {
                assert!(!d.contains(s), "leaked {s}: {d}");
            }
            // Keys/names remain visible for diagnostics.
            for k in ["GITHUB_TOKEN", "Authorization", "X-Api-Key", "cid", "https://h.example/s/"] {
                assert!(d.contains(k), "missing {k}: {d}");
            }
        }
        // Absent client_secret prints None, not a mask.
        let a = McpAuthSettings { client_id: Some("c".into()), ..Default::default() };
        assert!(format!("{a:?}").contains("client_secret: None"));
    }

    #[test]
    fn tester_debug_masks_secret_args_but_not_plain_ones() {
        let c: MCPServerConfig = serde_json::from_str(
            r#"{"command":"npx","args":["-y","@scope/server","--api-key=ARGKEY_1","--token","ARGTOK_2","--port","8080"]}"#,
        )
        .unwrap();
        for d in [format!("{c:?}"), format!("{c:#?}")] {
            assert!(!d.contains("ARGKEY_1") && !d.contains("ARGTOK_2"), "{d}");
            for keep in ["@scope/server", "--api-key=***", "--token", "8080"] {
                assert!(d.contains(keep), "missing {keep}: {d}");
            }
        }
        // Serialization (used for the engine round-trip) is NOT masked.
        let json = serde_json::to_string(&c).unwrap();
        assert!(json.contains("ARGKEY_1") && json.contains("ARGTOK_2"));
    }
}
