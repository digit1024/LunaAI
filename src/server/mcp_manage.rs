//! Adding, editing and removing MCP servers from the apps, plus the probe
//! and the connector gallery. All routes are behind the api_key layer.
//!
//! - `POST /api/mcp-servers/probe {url, headers?}`: what is at this URL
//!   (no-auth MCP, OAuth, needs headers, not MCP, unreachable)? Nothing is
//!   saved.
//! - `POST /api/mcp-servers {name, url, ...}`: write the entry to
//!   `mcp_config.json`, connect it (→ connected / needs_auth / failed) and
//!   optionally grant it to profiles' tools policies.
//! - `PATCH /api/mcp-servers/{name}`: display name, disabled, url, headers.
//! - `DELETE /api/mcp-servers/{name}`: disconnect, clear OAuth tokens,
//!   remove from the config.
//! - `GET /api/mcp-gallery`: curated presets (`res/mcp_gallery.json`).
//!
//! URLs pass the SSRF guard ([`super::mcp_url_guard`]). Responses never echo
//! header values or client secrets (the entry builder masks them).

// Helpers return the ready error response (`Err(Response)`) so handlers can
// early-return it; one per request, the size doesn't matter.
#![allow(clippy::result_large_err)]

use super::dto::MCPServerInfo;
use super::handlers::ServerContext;
use super::mcp_api::{api_error, mcp_server_info};
use super::mcp_url_guard::{self, UrlGuardError};
use crate::config::mcp_store::McpStoreError;
use crate::config::{AppConfig, McpAuthSettings, MCPServerConfig, ToolsPolicy};
use agentic_loop::mcp_probe::{probe_remote, ProbeOutcome};
use agentic_loop::mcp_servers_registry::MCPServerRegistry;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Json, Response},
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

/// Bound of each probe step (connect + list, OAuth discovery).
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum length of a server name.
const MAX_NAME_LEN: usize = 48;
/// Header names a client may not set (transport-managed).
const FORBIDDEN_HEADERS: &[&str] = &["host", "content-length", "transfer-encoding", "connection", "upgrade"];

// ---------------------------------------------------------------------------
// Helpers

/// `[a-z0-9_-]{1,48}`.
pub(super) fn valid_server_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_LEN
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Labels that say nothing about the service (`mcp.notion.com`).
const GENERIC_LABELS: &[&str] = &["mcp", "api", "www", "docs", "app", "server", "remote"];
/// Second-level labels of country-code domains (`foo.co.uk`).
const SLD_LABELS: &[&str] = &["co", "com", "org", "net", "gov", "ac", "edu"];

/// Server name suggested for `url`: the service's domain label
/// (`mcp.notion.com` → `notion`, `api.githubcopilot.com` → `githubcopilot`),
/// lowercase `[a-z0-9_-]`, made unique against `existing` with `_2`, `_3`, …
pub(super) fn suggest_name(url: &str, existing: &[String]) -> String {
    let host = url::Url::parse(url.trim())
        .ok()
        .and_then(|u| u.host_str().map(|h| h.trim_matches(['[', ']']).to_ascii_lowercase()));
    let base = match host.as_deref() {
        None => "server".to_string(),
        Some(h) if h.parse::<std::net::IpAddr>().is_ok() => "local".to_string(),
        Some(h) => {
            let mut labels: Vec<&str> = h.split('.').filter(|l| !l.is_empty()).collect();
            if labels.len() > 1 {
                labels.pop(); // TLD
            }
            if labels.len() > 1 && labels.last().is_some_and(|l| SLD_LABELS.contains(l)) {
                labels.pop();
            }
            let meaningful: Vec<&str> = labels.iter().copied().filter(|l| !GENERIC_LABELS.contains(l)).collect();
            meaningful.last().or(labels.last()).copied().unwrap_or("server").to_string()
        }
    };
    let mut clean: String = base
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c.to_ascii_lowercase() } else { '-' })
        .collect();
    clean = clean.trim_matches('-').to_string();
    clean.truncate(MAX_NAME_LEN - 4);
    if clean.is_empty() {
        clean = "server".into();
    }
    if !existing.contains(&clean) {
        return clean;
    }
    (2..)
        .map(|i| format!("{clean}_{i}"))
        .find(|candidate| !existing.iter().any(|n| n == candidate))
        .expect("unbounded")
}

/// `notion` → `Notion`.
fn suggest_display_name(name: &str) -> String {
    let base = name.split('_').next().unwrap_or(name);
    let mut chars = base.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// All server names known to the config or the registry.
async fn existing_names(ctx: &ServerContext) -> Vec<String> {
    let mut names: BTreeSet<String> = ctx.mcp_config_store.names().into_iter().collect();
    names.extend(ctx.mcp_registry.read().await.server_configs.keys().cloned());
    names.into_iter().collect()
}

fn guard_error(e: UrlGuardError) -> Response {
    match e {
        UrlGuardError::Invalid(m) | UrlGuardError::Unresolvable(m) => api_error(StatusCode::BAD_REQUEST, "invalid_url", m),
        UrlGuardError::NotAllowed(m) => api_error(StatusCode::BAD_REQUEST, "url_not_allowed", m),
    }
}

fn store_error(e: McpStoreError) -> Response {
    match e {
        McpStoreError::NotFound(n) => api_error(StatusCode::NOT_FOUND, "not_found", format!("unknown MCP server '{n}'")),
        McpStoreError::Exists(n) => {
            api_error(StatusCode::CONFLICT, "name_taken", format!("an MCP server named '{n}' already exists"))
        }
        e => {
            tracing::warn!(error = %e, "Writing mcp_config.json failed");
            api_error(StatusCode::INTERNAL_SERVER_ERROR, "config_write_failed", e.to_string())
        }
    }
}

/// Percent-decode `s` once (invalid escapes are kept as is).
fn percent_decode_once(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = ((b[i + 1] as char).to_digit(16), (b[i + 2] as char).to_digit(16))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether `s` contains an `${env:` reference, case-insensitively, also
/// percent-encoded (up to three levels, e.g. `%24%7Benv:`, `%2524%257Benv:`).
pub(super) fn has_env_reference(s: &str) -> bool {
    let mut cur = s.to_string();
    for _ in 0..4 {
        if cur.to_ascii_lowercase().contains("${env:") {
            return true;
        }
        let next = percent_decode_once(&cur);
        if next == cur {
            return false;
        }
        cur = next;
    }
    cur.to_ascii_lowercase().contains("${env:")
}

/// Values from the API are stored verbatim but the config is env-expanded
/// when loaded: an `${env:VAR}` from a client would send the server's
/// environment to a host the client chose. Reject them (hand-written
/// entries in mcp_config.json keep expansion).
fn reject_env_references<'a>(fields: impl IntoIterator<Item = (&'static str, &'a str)>) -> Result<(), Response> {
    for (field, value) in fields {
        if has_env_reference(value) {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "env_reference_not_allowed",
                format!("{field} must not contain an ${{env:...}} reference; edit mcp_config.json by hand to use environment variables"),
            ));
        }
    }
    Ok(())
}

/// Header names and values as `(field, value)` pairs for
/// [`reject_env_references`].
fn header_fields<'a>(headers: impl Iterator<Item = (&'a String, Option<&'a String>)>) -> Vec<(&'static str, &'a str)> {
    headers
        .flat_map(|(k, v)| [Some(("header name", k.as_str())), v.map(|v| ("header value", v.as_str()))])
        .flatten()
        .collect()
}

/// `scheme://host:port` of a URL (`None` if unparseable).
fn url_origin(url: &str) -> Option<String> {
    let u = url::Url::parse(url.trim()).ok()?;
    Some(format!(
        "{}://{}:{}",
        u.scheme(),
        u.host_str()?.to_ascii_lowercase(),
        u.port_or_known_default().unwrap_or(0)
    ))
}

/// Header names / values usable on an HTTP request; never echoes values.
fn check_headers<'a>(headers: impl Iterator<Item = (&'a String, Option<&'a String>)>) -> Result<(), Response> {
    for (name, value) in headers {
        let bad = |msg: String| Err(api_error(StatusCode::BAD_REQUEST, "invalid_headers", msg));
        if axum::http::HeaderName::from_bytes(name.as_bytes()).is_err() {
            return bad(format!("'{name}' is not a valid header name"));
        }
        if FORBIDDEN_HEADERS.contains(&name.to_ascii_lowercase().as_str()) {
            return bad(format!("header '{name}' can't be set"));
        }
        if value.is_some_and(|v| axum::http::HeaderValue::from_str(v).is_err()) {
            return bad(format!("the value of header '{name}' is not valid"));
        }
    }
    Ok(())
}

async fn check_url(ctx: &ServerContext, url: &str) -> Result<String, Response> {
    let allow = ctx.config.mcp_oauth.allow_private_mcp_urls;
    mcp_url_guard::check_mcp_url(url, allow).await.map(|_| url.trim().to_string()).map_err(guard_error)
}

/// Apply the expanded entry of `name` from the store to the registry
/// (connect / reconnect / disconnect as needed).
async fn apply_to_registry(ctx: &ServerContext, name: &str, cfg: &MCPServerConfig) -> Result<(), Response> {
    let Some(engine) = super::convert_mcp_server_config(cfg) else {
        return Err(api_error(StatusCode::INTERNAL_SERVER_ERROR, "internal", "config conversion failed"));
    };
    MCPServerRegistry::upsert_server_shared(&ctx.mcp_registry, name, engine).await;
    Ok(())
}

/// Profiles (sorted) whose tools policy has / hasn't `server` in scope with
/// tools allowed at all (`enabled_tools` not empty).
fn profile_access(config: &AppConfig, server: &str, grants: &[String]) -> (Vec<String>, Vec<String>) {
    let mut with = Vec::new();
    let mut without = Vec::new();
    let mut names: Vec<&String> = config.profiles.keys().collect();
    names.sort();
    for name in names {
        let policy_name = &config.profiles[name].tools_policy;
        let policy = config.tools_policies.get(policy_name).cloned().unwrap_or_else(ToolsPolicy::default);
        let ok = crate::tools_policy::server_in_policy_scope(server, grants, policy_name, &policy)
            && !policy.enabled_tools.is_empty();
        if ok { with.push(name.clone()) } else { without.push(name.clone()) }
    }
    (with, without)
}

async fn entry_or_404(ctx: &ServerContext, name: &str) -> Result<MCPServerInfo, Response> {
    mcp_server_info(ctx, name)
        .await
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "not_found", format!("unknown MCP server '{name}'")))
}

/// `Err(404 / 409)` unless `name` is an entry of `mcp_config.json`.
async fn require_editable(ctx: &ServerContext, name: &str) -> Result<MCPServerConfig, Response> {
    if let Some(raw) = ctx.mcp_config_store.raw_server(name) {
        return Ok(raw);
    }
    if ctx.mcp_registry.read().await.server_config(name).is_some() {
        return Err(api_error(
            StatusCode::CONFLICT,
            "not_editable",
            format!("MCP server '{name}' is not defined in mcp_config.json and can't be changed from the apps"),
        ));
    }
    Err(api_error(StatusCode::NOT_FOUND, "not_found", format!("unknown MCP server '{name}'")))
}

fn is_http(cfg: &MCPServerConfig) -> bool {
    cfg.url.as_deref().is_some_and(|u| !u.trim().is_empty())
}

// ---------------------------------------------------------------------------
// Probe

#[derive(Debug, Deserialize)]
pub struct ProbeRequest {
    pub url: String,
    #[serde(default)]
    pub headers: HashMap<String, String>,
}

#[derive(Debug, Serialize, Default)]
pub struct ProbeResponse {
    /// `no_auth` | `oauth` | `needs_headers` | `not_mcp` | `unreachable`
    pub result: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_count: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scopes: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dcr_supported: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs_client_id: Option<bool>,
    pub suggested_name: String,
    pub suggested_display_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `POST /api/mcp-servers/probe`.
pub async fn probe_handler(State(ctx): State<Arc<ServerContext>>, Json(req): Json<ProbeRequest>) -> Response {
    let mut fields = vec![("url", req.url.as_str())];
    fields.extend(header_fields(req.headers.iter().map(|(k, v)| (k, Some(v)))));
    if let Err(resp) = reject_env_references(fields) {
        return resp;
    }
    if let Err(resp) = check_headers(req.headers.iter().map(|(k, v)| (k, Some(v)))) {
        return resp;
    }
    let suggested_name = suggest_name(&req.url, &existing_names(&ctx).await);
    let suggested_display_name = suggest_display_name(&suggested_name);
    let base = ProbeResponse { suggested_name, suggested_display_name, ..Default::default() };
    let allow = ctx.config.mcp_oauth.allow_private_mcp_urls;
    let url = match mcp_url_guard::check_mcp_url(&req.url, allow).await {
        Ok(_) => req.url.trim().to_string(),
        Err(UrlGuardError::Unresolvable(error)) => {
            return Json(ProbeResponse { result: "unreachable", error: Some(error), ..base }).into_response();
        }
        Err(e) => return guard_error(e),
    };
    let resp = match probe_remote(&url, req.headers, PROBE_TIMEOUT).await {
        ProbeOutcome::NoAuth { tools } => ProbeResponse {
            result: "no_auth",
            tool_count: Some(tools.len() as u32),
            tools: Some(tools),
            ..base
        },
        ProbeOutcome::OAuth(d) => ProbeResponse {
            result: "oauth",
            needs_client_id: Some(d.needs_client_id()),
            issuer: d.issuer,
            scopes: Some(d.scopes),
            dcr_supported: Some(d.dcr_supported),
            ..base
        },
        ProbeOutcome::NeedsHeaders { error } => ProbeResponse { result: "needs_headers", error: Some(error), ..base },
        ProbeOutcome::NotMcp { error } => ProbeResponse { result: "not_mcp", error: Some(error), ..base },
        ProbeOutcome::Unreachable { error } => ProbeResponse { result: "unreachable", error: Some(error), ..base },
    };
    tracing::info!(result = resp.result, "MCP URL probed");
    Json(resp).into_response()
}

// ---------------------------------------------------------------------------
// Add

#[derive(Debug, Default, Deserialize)]
pub struct AddAuth {
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub client_secret: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct AddRequest {
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    #[serde(default)]
    pub auth: Option<AddAuth>,
    #[serde(default)]
    pub enable_for_profiles: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct AddResponse {
    #[serde(flatten)]
    pub server: MCPServerInfo,
    /// Profiles whose tools policy now includes the server.
    pub profiles_with_access: Vec<String>,
    /// Profiles that still can't use it (their policy doesn't include it, or
    /// allows no tools at all).
    pub profiles_without_access: Vec<String>,
}

fn non_empty(s: Option<String>) -> Option<String> {
    s.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// `POST /api/mcp-servers` → 201 with the server entry.
pub async fn add_handler(State(ctx): State<Arc<ServerContext>>, Json(req): Json<AddRequest>) -> Response {
    let name = req.name.trim().to_string();
    if !valid_server_name(&name) {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_name",
            "the name must be 1-48 characters of a-z, 0-9, '_' or '-'",
        );
    }
    if existing_names(&ctx).await.contains(&name) {
        return api_error(StatusCode::CONFLICT, "name_taken", format!("an MCP server named '{name}' already exists"));
    }
    {
        let mut fields = vec![("url", req.url.as_str())];
        if let Some(d) = &req.display_name {
            fields.push(("display_name", d.as_str()));
        }
        if let Some(a) = &req.auth {
            for (f, v) in [("client_id", &a.client_id), ("client_secret", &a.client_secret), ("scope", &a.scope)] {
                if let Some(v) = v {
                    fields.push((f, v.as_str()));
                }
            }
        }
        fields.extend(header_fields(req.headers.iter().map(|(k, v)| (k, Some(v)))));
        if let Err(resp) = reject_env_references(fields) {
            return resp;
        }
    }
    if let Err(resp) = check_headers(req.headers.iter().map(|(k, v)| (k, Some(v)))) {
        return resp;
    }
    let url = match check_url(&ctx, &req.url).await {
        Ok(u) => u,
        Err(resp) => return resp,
    };

    // Profiles to grant: policies that don't already include the server.
    let mut grants: Vec<String> = Vec::new();
    for profile in &req.enable_for_profiles {
        let Some(p) = ctx.config.profiles.get(profile) else {
            return api_error(StatusCode::BAD_REQUEST, "unknown_profile", format!("unknown profile '{profile}'"));
        };
        let policy = ctx.config.tools_policies.get(&p.tools_policy).cloned().unwrap_or_default();
        if !crate::tools_policy::server_in_policy_scope(&name, &[], &p.tools_policy, &policy)
            && !grants.contains(&p.tools_policy)
        {
            grants.push(p.tools_policy.clone());
        }
    }

    let auth = req.auth.and_then(|a| {
        let a = McpAuthSettings {
            client_id: non_empty(a.client_id),
            client_secret: non_empty(a.client_secret),
            scope: non_empty(a.scope),
            ..Default::default()
        };
        (a.client_id.is_some() || a.client_secret.is_some() || a.scope.is_some()).then_some(a)
    });
    let checked_url = url.clone();
    let cfg = MCPServerConfig {
        url: Some(url),
        headers: req.headers,
        auth,
        display_name: non_empty(req.display_name),
        tools_policies: grants.clone(),
        ..Default::default()
    };
    let expanded = match ctx.mcp_config_store.add(&name, cfg) {
        Ok(c) => c,
        Err(e) => return store_error(e),
    };
    // The URL that will be connected must be the one the SSRF guard checked.
    if expanded.url.as_deref() != Some(checked_url.as_str()) {
        let _ = ctx.mcp_config_store.remove(&name);
        return api_error(StatusCode::BAD_REQUEST, "invalid_url", "the URL changed after validation");
    }
    tracing::info!(server = %name, granted_policies = ?grants, "MCP server added from the API");
    if let Err(resp) = apply_to_registry(&ctx, &name, &expanded).await {
        return resp;
    }
    let server = match entry_or_404(&ctx, &name).await {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let (profiles_with_access, profiles_without_access) = profile_access(&ctx.config, &name, &grants);
    (StatusCode::CREATED, Json(AddResponse { server, profiles_with_access, profiles_without_access })).into_response()
}

// ---------------------------------------------------------------------------
// Patch / delete

#[derive(Debug, Default, Deserialize)]
pub struct PatchRequest {
    /// New UI name; `""` clears it.
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub disabled: Option<bool>,
    /// HTTP servers only.
    #[serde(default)]
    pub url: Option<String>,
    /// HTTP servers only. Merged: a string sets the header, `null` removes
    /// it, unlisted headers are kept (values are never returned, so clients
    /// can't round-trip them).
    #[serde(default)]
    pub headers: Option<HashMap<String, Option<String>>>,
}

/// `PATCH /api/mcp-servers/{name}` → the updated entry.
pub async fn patch_handler(
    State(ctx): State<Arc<ServerContext>>,
    Path(name): Path<String>,
    Json(req): Json<PatchRequest>,
) -> Response {
    let current = match require_editable(&ctx, &name).await {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if (req.url.is_some() || req.headers.is_some()) && !is_http(&current) {
        return api_error(
            StatusCode::CONFLICT,
            "not_editable",
            format!("url and headers can only be changed for remote (http) servers; '{name}' is a stdio server"),
        );
    }
    {
        let mut fields = Vec::new();
        if let Some(u) = &req.url {
            fields.push(("url", u.as_str()));
        }
        if let Some(d) = &req.display_name {
            fields.push(("display_name", d.as_str()));
        }
        if let Some(h) = &req.headers {
            fields.extend(header_fields(h.iter().map(|(k, v)| (k, v.as_ref()))));
        }
        if let Err(resp) = reject_env_references(fields) {
            return resp;
        }
    }
    if let Some(headers) = &req.headers
        && let Err(resp) = check_headers(headers.iter().map(|(k, v)| (k, v.as_ref())))
    {
        return resp;
    }
    let url = match &req.url {
        Some(u) => match check_url(&ctx, u).await {
            Ok(u) => Some(u),
            Err(resp) => return resp,
        },
        None => None,
    };
    let checked_url = url.clone();
    let old_url = ctx.mcp_config_store.snapshot().servers.get(&name).and_then(|c| c.url.clone());
    // New origin: tokens / registrations of the old one must never be sent
    // to it (it could claim the old issuer). Clear them before the new URL
    // is saved; if that fails, nothing is changed.
    let origin_changed = checked_url.as_deref().is_some_and(|checked| {
        let old_origin = old_url.as_deref().and_then(url_origin);
        old_origin.is_none() || old_origin != url_origin(checked)
    });
    if origin_changed {
        ctx.mcp_oauth.cancel_flow(&name).await;
        if let Err(e) = ctx.mcp_oauth.store().remove_server(&name).await {
            tracing::warn!(server = %name, error = %e, "Clearing OAuth tokens before a URL origin change failed");
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "token_store",
                "the old sign-in could not be cleared, so the URL was not changed",
            );
        }
        tracing::info!(server = %name, "MCP server URL origin changing; stored OAuth sign-in cleared");
    }
    let expanded = match ctx.mcp_config_store.update(&name, |c| {
        if let Some(d) = req.display_name {
            c.display_name = non_empty(Some(d));
        }
        if let Some(disabled) = req.disabled {
            c.disabled = disabled;
        }
        if let Some(u) = url {
            c.url = Some(u);
        }
        if let Some(headers) = req.headers {
            for (k, v) in headers {
                // Header names are case-insensitive: replace any spelling.
                c.headers.retain(|existing, _| !existing.eq_ignore_ascii_case(&k));
                if let Some(v) = v {
                    c.headers.insert(k, v);
                }
            }
        }
    }) {
        Ok(c) => c,
        Err(e) => return store_error(e),
    };
    // The URL that will be connected must be the one the SSRF guard checked.
    if let Some(checked) = &checked_url
        && expanded.url.as_deref() != Some(checked.as_str())
    {
        return api_error(StatusCode::BAD_REQUEST, "invalid_url", "the URL changed after validation");
    }
    if origin_changed {
        // The still-connected old session may have refreshed meanwhile:
        // clear once more before the reconnect (best effort).
        let _ = ctx.mcp_oauth.store().remove_server(&name).await;
    }
    tracing::info!(server = %name, "MCP server updated from the API");
    if let Err(resp) = apply_to_registry(&ctx, &name, &expanded).await {
        return resp;
    }
    match entry_or_404(&ctx, &name).await {
        Ok(s) => Json(s).into_response(),
        Err(resp) => resp,
    }
}

/// `DELETE /api/mcp-servers/{name}` → 204.
pub async fn delete_handler(State(ctx): State<Arc<ServerContext>>, Path(name): Path<String>) -> Response {
    if let Err(resp) = require_editable(&ctx, &name).await {
        return resp;
    }
    if let Err(e) = ctx.mcp_config_store.remove(&name) {
        return store_error(e);
    }
    MCPServerRegistry::remove_server_shared(&ctx.mcp_registry, &name).await;
    // Pending sign-ins and stored tokens / registrations (best effort; the
    // provider-side grant is not revoked: no revocation support yet).
    ctx.mcp_oauth.cancel_flow(&name).await;
    if let Err(e) = ctx.mcp_oauth.store().remove_server(&name).await {
        tracing::warn!(server = %name, error = %e, "Clearing OAuth tokens of a removed MCP server failed");
    }
    tracing::info!(server = %name, "MCP server removed from the API");
    StatusCode::NO_CONTENT.into_response()
}

// ---------------------------------------------------------------------------
// Gallery

const GALLERY_JSON: &str = include_str!("../../res/mcp_gallery.json");

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct GalleryEntry {
    pub id: String,
    pub display_name: String,
    pub url: String,
    /// `none` | `oauth` | `headers`
    pub auth: String,
    pub description: String,
    pub docs_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_client_id: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_hint: Option<String>,
    /// A configured server already uses this URL.
    #[serde(default)]
    pub installed: bool,
}

/// The embedded gallery (parsed once).
pub(super) fn gallery() -> &'static [GalleryEntry] {
    static GALLERY: std::sync::OnceLock<Vec<GalleryEntry>> = std::sync::OnceLock::new();
    GALLERY.get_or_init(|| {
        serde_json::from_str(GALLERY_JSON).unwrap_or_else(|e| {
            tracing::error!(error = %e, "res/mcp_gallery.json is invalid");
            Vec::new()
        })
    })
}

/// Comparable form of a server URL: scheme + host (lowercase) + port +
/// path without trailing `/`; no query / fragment.
fn normalize_url(url: &str) -> Option<String> {
    let u = url::Url::parse(url.trim()).ok()?;
    Some(format!(
        "{}://{}:{}{}",
        u.scheme(),
        u.host_str()?.to_ascii_lowercase(),
        u.port_or_known_default().unwrap_or(0),
        u.path().trim_end_matches('/')
    ))
}

/// `GET /api/mcp-gallery` → `[GalleryEntry]`.
pub async fn gallery_handler(State(ctx): State<Arc<ServerContext>>) -> Json<Vec<GalleryEntry>> {
    let configured: BTreeSet<String> = {
        let reg = ctx.mcp_registry.read().await;
        reg.server_configs.values().filter_map(|c| c.url.as_deref().and_then(normalize_url)).collect()
    };
    Json(
        gallery()
            .iter()
            .cloned()
            .map(|mut e| {
                e.installed = normalize_url(&e.url).is_some_and(|u| configured.contains(&u));
                e
            })
            .collect(),
    )
}

#[cfg(test)]
#[path = "mcp_manage_tests.rs"]
mod tests;
