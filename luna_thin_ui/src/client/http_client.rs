use crate::client::config::ServerConfig;
use reqwest::multipart;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;

/// Response from POST /api/attach-file
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadResult {
    pub uid: String,
    pub original_name: String,
    /// Full path on server (config_dir/uploads/{uid}.{ext})
    pub stored_path: String,
}

#[derive(Clone)]
pub struct FileClient {
    config: ServerConfig,
    client: reqwest::Client,
    rest_base: String,
}

impl FileClient {
    pub fn new(config: ServerConfig) -> Self {
        let rest_base = config
            .http_rest_base_uris()
            .into_iter()
            .next()
            .unwrap_or_else(|| config.http_uri_secure());
        Self::with_rest_base(config, rest_base)
    }

    pub fn with_rest_base(config: ServerConfig, rest_base: String) -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            config,
            client,
            rest_base,
        }
    }

    fn request_bases(&self) -> Vec<String> {
        let mut bases = vec![self.rest_base.clone()];
        for base in self.config.http_rest_base_uris() {
            if !bases.iter().any(|b| b == &base) {
                bases.push(base);
            }
        }
        bases
    }

    fn headers(&self) -> reqwest::header::HeaderMap {
        headers_for(&self.config)
    }

    pub async fn upload_file<P: AsRef<Path>>(
        &self,
        file_path: P,
        conversation_id: Option<&str>,
    ) -> Result<UploadResult, Box<dyn std::error::Error + Send + Sync>> {
        let path = file_path.as_ref();
        let file_name = path
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .unwrap_or("file")
            .to_string();

        let file_content = tokio::fs::read(path).await?;
        let mime_type = mime_guess::from_path(path)
            .first_or_octet_stream()
            .to_string();

        let mut last_err: Option<Box<dyn std::error::Error + Send + Sync>> = None;
        for base in self.request_bases() {
            let file_part = multipart::Part::bytes(file_content.clone())
                .file_name(file_name.clone())
                .mime_str(&mime_type)?;

            let mut form = multipart::Form::new().part("file", file_part);
            if let Some(cid) = conversation_id
                && !cid.is_empty()
            {
                form = form.text("conversation_id", cid.to_string());
            }

            let url = format!("{}/api/attach-file", base.trim_end_matches('/'));
            tracing::debug!("Uploading file to: {}", url);

            let response = match self
                .client
                .post(&url)
                .headers(self.headers())
                .multipart(form)
                .send()
                .await
            {
                Ok(resp) => resp,
                Err(e) => {
                    last_err = Some(e.into());
                    continue;
                }
            };

            if response.status().is_success() {
                let result: UploadResult = response.json().await?;
                return Ok(result);
            }

            let status = response.status();
            let body = response.text().await?;
            return Err(format!("File upload failed: {} - {}", status, body).into());
        }

        Err(last_err
            .unwrap_or_else(|| "File upload failed: no reachable REST base".into()))
    }

    pub async fn remove_file(&self, uid: &str) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let mut last_err: Option<Box<dyn std::error::Error + Send + Sync>> = None;
        for base in self.request_bases() {
            let url = format!("{}/api/attach-file/{}", base.trim_end_matches('/'), uid);
            tracing::debug!("Removing file: {}", url);

            let response = match self
                .client
                .delete(&url)
                .headers(self.headers())
                .send()
                .await
            {
                Ok(resp) => resp,
                Err(e) => {
                    last_err = Some(e.into());
                    continue;
                }
            };

            if response.status().is_success() {
                return Ok(());
            }

            let status = response.status();
            let body = response.text().await?;
            return Err(format!("File removal failed: {} - {}", status, body).into());
        }

        Err(last_err
            .unwrap_or_else(|| "File removal failed: no reachable REST base".into()))
    }

    /// Fetch an uploaded attachment's bytes via GET /api/attachment/{uid}.
    pub async fn download_attachment(
        &self,
        uid: &str,
    ) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>> {
        let mut last_err: Option<Box<dyn std::error::Error + Send + Sync>> = None;
        for base in self.request_bases() {
            let url = format!("{}/api/attachment/{}", base.trim_end_matches('/'), uid);
            let response = match self.client.get(&url).headers(self.headers()).send().await {
                Ok(resp) => resp,
                Err(e) => {
                    last_err = Some(e.into());
                    continue;
                }
            };
            if response.status().is_success() {
                return Ok(response.bytes().await?.to_vec());
            }
            last_err = Some(format!("attachment fetch failed: HTTP {}", response.status()).into());
        }
        Err(last_err.unwrap_or_else(|| "attachment fetch failed: no reachable REST base".into()))
    }

    pub async fn list_mcp_servers(
        &self,
    ) -> Result<crate::server::dto::MCPServersResponse, Box<dyn std::error::Error + Send + Sync>>
    {
        let mut last_err: Option<Box<dyn std::error::Error + Send + Sync>> = None;
        for base in self.request_bases() {
            let url = format!("{}/api/mcp-servers", base.trim_end_matches('/'));
            tracing::debug!("Fetching MCP servers from: {}", url);

            let response = match self
                .client
                .get(&url)
                .headers(self.headers())
                .send()
                .await
            {
                Ok(resp) => resp,
                Err(e) => {
                    tracing::warn!(url = %url, error = %e, "MCP servers request transport error");
                    last_err = Some(e.into());
                    continue;
                }
            };

            if response.status().is_success() {
                let servers: crate::server::dto::MCPServersResponse = response.json().await?;
                return Ok(servers);
            }

            let status = response.status();
            let body = response.text().await?;
            return Err(format!("Failed to fetch MCP servers: {} - {}", status, body).into());
        }

        Err(last_err.unwrap_or_else(|| {
            "Failed to fetch MCP servers: no reachable REST base".into()
        }))
    }
}

/// Error from the MCP management endpoints. `Api` carries the server's
/// `{"error", "code"}` body; `Display` is the human-readable message.
#[derive(Debug, Clone, thiserror::Error)]
pub enum McpApiError {
    #[error("{message}")]
    Api {
        status: u16,
        code: String,
        message: String,
    },
    #[error("{0}")]
    Transport(String),
}

impl McpApiError {
    /// Server error code (`expired`, `denied`, …); empty for transport errors.
    pub fn code(&self) -> &str {
        match self {
            McpApiError::Api { code, .. } => code,
            McpApiError::Transport(_) => "",
        }
    }

    fn from_response(status: reqwest::StatusCode, body: &str) -> Self {
        match serde_json::from_str::<crate::server::dto::ApiErrorBody>(body) {
            Ok(b) => McpApiError::Api {
                status: status.as_u16(),
                code: b.code,
                message: b.error,
            },
            Err(_) => McpApiError::Api {
                status: status.as_u16(),
                code: String::new(),
                message: if body.trim().is_empty() {
                    format!("HTTP {status}")
                } else {
                    format!("HTTP {status}: {}", body.trim())
                },
            },
        }
    }
}

/// Body of `POST /api/mcp-servers/oauth/complete`.
#[derive(Clone, Default, Serialize)]
pub struct OAuthCompleteBody {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub callback_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iss: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_description: Option<String>,
}

// Manual Debug: never print the callback URL, code or state.
impl std::fmt::Debug for OAuthCompleteBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let redact = |v: &Option<String>| v.as_ref().map(|_| "<redacted>");
        f.debug_struct("OAuthCompleteBody")
            .field("callback_url", &redact(&self.callback_url))
            .field("state", &redact(&self.state))
            .field("code", &redact(&self.code))
            .field("iss", &self.iss)
            .field("error", &self.error)
            .field("error_description", &self.error_description)
            .finish()
    }
}

impl OAuthCompleteBody {
    /// The `{callback_url}` form (paste fallback).
    pub fn from_callback_url(url: impl Into<String>) -> Self {
        Self {
            callback_url: Some(url.into()),
            ..Self::default()
        }
    }

    /// The `{state, code, iss}` / `{state, error, error_description}` form.
    pub fn from_params(p: &crate::client::oauth_loopback::CallbackParams) -> Self {
        Self {
            callback_url: None,
            state: p.state.clone(),
            code: p.code.clone(),
            iss: p.iss.clone(),
            error: p.error.clone(),
            error_description: p.error_description.clone(),
        }
    }
}

/// `{base}/api/mcp-servers/{segments…}` with each segment percent-encoded.
fn mcp_url(base: &str, segments: &[&str]) -> Option<String> {
    let mut url = url::Url::parse(base.trim_end_matches('/')).ok()?;
    {
        let mut path = url.path_segments_mut().ok()?;
        path.pop_if_empty().extend(["api", "mcp-servers"]).extend(segments);
    }
    Some(url.to_string())
}

impl FileClient {
    /// POST a JSON body to an MCP endpoint, decoding `T` or the API error.
    async fn mcp_post<T: serde::de::DeserializeOwned>(
        &self,
        segments: &[&str],
        body: &impl Serialize,
    ) -> Result<T, McpApiError> {
        let mut last_err = McpApiError::Transport("no reachable REST base".into());
        for base in self.request_bases() {
            let Some(url) = mcp_url(&base, segments) else {
                continue;
            };
            let response = match self
                .client
                .post(&url)
                .headers(self.headers())
                .json(body)
                .send()
                .await
            {
                Ok(resp) => resp,
                Err(e) => {
                    // Never log the body: it may carry an authorization code.
                    tracing::warn!(url = %url, error = %e, "MCP request transport error");
                    last_err = McpApiError::Transport(e.to_string());
                    continue;
                }
            };
            let status = response.status();
            let text = response
                .text()
                .await
                .map_err(|e| McpApiError::Transport(e.to_string()))?;
            if status.is_success() {
                return serde_json::from_str(&text)
                    .map_err(|e| McpApiError::Transport(format!("invalid server response: {e}")));
            }
            return Err(McpApiError::from_response(status, &text));
        }
        Err(last_err)
    }

    /// Start an OAuth sign-in for `name`.
    pub async fn oauth_start(
        &self,
        name: &str,
        redirect_kind: crate::server::dto::OAuthRedirectKind,
    ) -> Result<crate::server::dto::OAuthStart, McpApiError> {
        self.mcp_post(
            &[name, "oauth", "start"],
            &serde_json::json!({ "redirect_kind": redirect_kind }),
        )
        .await
    }

    /// Relay the authorization callback to the server.
    pub async fn oauth_complete(
        &self,
        body: &OAuthCompleteBody,
    ) -> Result<crate::server::dto::MCPServerInfo, McpApiError> {
        self.mcp_post(&["oauth", "complete"], body).await
    }

    /// Abandon a pending sign-in for `name`.
    pub async fn oauth_cancel(
        &self,
        name: &str,
    ) -> Result<crate::server::dto::MCPServerInfo, McpApiError> {
        self.mcp_post(&[name, "oauth", "cancel"], &serde_json::json!({}))
            .await
    }

    /// Delete stored tokens for `name` (→ `needs_auth`).
    pub async fn oauth_disconnect(
        &self,
        name: &str,
    ) -> Result<crate::server::dto::MCPServerInfo, McpApiError> {
        self.mcp_post(&[name, "oauth", "disconnect"], &serde_json::json!({}))
            .await
    }

    /// Restart a connected server or retry a failed one.
    pub async fn restart_mcp(
        &self,
        name: &str,
    ) -> Result<crate::server::dto::MCPServerInfo, McpApiError> {
        self.mcp_post(&[name, "restart"], &serde_json::json!({}))
            .await
    }
}

fn headers_for(config: &ServerConfig) -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    if let Ok(val) = reqwest::header::HeaderValue::from_str(&config.api_key) {
        headers.insert("x-api-key", val);
    }
    if let Ok(val) =
        reqwest::header::HeaderValue::from_str(&format!("Bearer {}", config.api_key))
    {
        headers.insert("authorization", val);
    }
    headers
}

pub fn merge_connection_warnings(
    ws_warning: Option<String>,
    http_warning: Option<String>,
) -> Option<String> {
    match (ws_warning, http_warning) {
        (None, None) => None,
        (Some(w), None) => Some(w),
        (None, Some(h)) => Some(h),
        (Some(w), Some(h)) => Some(format!("{w}\n\n{h}")),
    }
}

#[cfg(test)]
mod mcp_client_tests {
    use super::*;

    #[test]
    fn mcp_url_encodes_segments() {
        assert_eq!(
            mcp_url("http://127.0.0.1:8080/", &["my server", "oauth", "start"]).unwrap(),
            "http://127.0.0.1:8080/api/mcp-servers/my%20server/oauth/start"
        );
        assert_eq!(
            mcp_url("https://h:1", &["a/b", "restart"]).unwrap(),
            "https://h:1/api/mcp-servers/a%2Fb/restart"
        );
    }

    #[test]
    fn api_error_body_is_typed() {
        let e = McpApiError::from_response(
            reqwest::StatusCode::BAD_REQUEST,
            r#"{"error":"flow expired","code":"expired"}"#,
        );
        assert_eq!(e.code(), "expired");
        assert_eq!(e.to_string(), "flow expired");
        let e = McpApiError::from_response(reqwest::StatusCode::BAD_GATEWAY, "oops");
        assert_eq!(e.code(), "");
        assert!(e.to_string().contains("oops"));
    }

    #[test]
    fn complete_body_forms() {
        let v = serde_json::to_value(OAuthCompleteBody::from_callback_url("http://x/cb?a=1")).unwrap();
        assert_eq!(v, serde_json::json!({"callback_url": "http://x/cb?a=1"}));
        let p = crate::client::oauth_loopback::CallbackParams {
            state: Some("s".into()),
            error: Some("access_denied".into()),
            ..Default::default()
        };
        let v = serde_json::to_value(OAuthCompleteBody::from_params(&p)).unwrap();
        assert_eq!(v, serde_json::json!({"state": "s", "error": "access_denied"}));

        let secret = OAuthCompleteBody {
            callback_url: Some("http://127.0.0.1/callback?code=SECRETC&state=SECRETS".into()),
            code: Some("SECRETC".into()),
            state: Some("SECRETS".into()),
            ..Default::default()
        };
        let dbg = format!("{secret:?}");
        assert!(!dbg.contains("SECRETC") && !dbg.contains("SECRETS"), "{dbg}");
    }
}
