use super::handlers::ServerContext;
use super::upload_policy;
use super::websocket;
use crate::llm::attachment_limits::MAX_UPLOAD_BYTES;
use axum::{
    body::Body,
    extract::{
        ws::WebSocketUpgrade,
        ConnectInfo, DefaultBodyLimit, Path, Request, State,
    },
    http::{header, HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Json, Response},
    routing::{delete, get, post},
    Router,
};
use futures::stream;
use multer::Multipart;
use serde::Serialize;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::{Component, Path as StdPath, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use subtle::ConstantTimeEq;
use tower_http::timeout::TimeoutLayer;
use uuid::Uuid;

/// Cap for non-upload HTTP JSON/small requests.
const MAX_HTTP_BODY_BYTES: usize = 2 * 1024 * 1024;
/// Idle/request timeout for HTTP handlers only (not WebSocket).
const HTTP_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Serialize)]
pub struct AttachFileResponse {
    pub uid: String,
    pub original_name: String,
    /// Full path on server: config_dir/uploads/{uid}.{ext}
    pub stored_path: String,
    /// Set when Luna can't read the file, e.g. a scanned PDF.
    pub warning: Option<String>,
}

/// Why the stored file at `path` is of no use to a model, if so.
async fn unreadable_reason(path: &StdPath, name: &str) -> Option<String> {
    let reason = match crate::llm::file_utils::load_attachment(path).await {
        Ok(attachment) => attachment.note?,
        Err(e) => e.to_string(),
    };
    Some(format!("Luna can't read {name}: {reason}."))
}

#[derive(Debug, Serialize)]
pub struct RemoveFileResponse {
    success: bool,
}

// The MCP server status DTO lives in `dto` (shared with the WebSocket event);
// the list builder and the OAuth endpoints in `mcp_api`.
#[cfg(test)]
use super::dto::{MCPServerInfo, MCPServerStatus};
#[cfg(test)]
use super::mcp_api::mcp_server_descriptor;
use super::mcp_api::list_mcp_servers_handler;

fn extract_api_key(headers: &HeaderMap) -> Option<String> {
    if let Some(value) = headers.get("x-api-key") {
        return value.to_str().ok().map(std::string::ToString::to_string);
    }
    if let Some(value) = headers.get("authorization")
        && let Ok(header) = value.to_str()
        && let Some(token) = header.strip_prefix("Bearer ")
    {
        return Some(token.trim().to_string());
    }
    None
}

fn authorize(headers: &HeaderMap, expected_key: &str) -> bool {
    extract_api_key(headers)
        .map(|provided| bool::from(provided.as_bytes().ct_eq(expected_key.as_bytes())))
        .unwrap_or(false)
}

fn ct_eq_str(a: &str, b: &str) -> bool {
    bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

/// Security headers for responses that carry user-supplied content:
/// no MIME sniffing, no caching by intermediaries, and scriptable formats
/// (SVG/HTML) forced to download instead of rendering inline.
fn insert_content_headers(headers: &mut HeaderMap, mime: &str) {
    if let Ok(v) = HeaderValue::from_str(mime) {
        headers.insert(header::CONTENT_TYPE, v);
    }
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    let disposition = if mime.eq_ignore_ascii_case("image/svg+xml")
        || mime.to_ascii_lowercase().starts_with("text/html")
    {
        "attachment"
    } else {
        "inline"
    };
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static(disposition),
    );
}

/// Parse the `boundary` parameter out of a `multipart/form-data` Content-Type
/// value. Handles any parameter order, case variations and quoted values
/// (a plain `strip_prefix` parse rejected all of these).
fn parse_multipart_boundary(content_type: &str) -> Option<String> {
    let mut parts = content_type.split(';');
    if !parts.next()?.trim().eq_ignore_ascii_case("multipart/form-data") {
        return None;
    }
    for param in parts {
        let Some((name, value)) = param.split_once('=') else {
            continue;
        };
        if !name.trim().eq_ignore_ascii_case("boundary") {
            continue;
        }
        let value = value.trim();
        let value = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .unwrap_or(value);
        if value.is_empty() {
            return None;
        }
        return Some(value.to_string());
    }
    None
}

async fn require_api_key(
    State(ctx): State<Arc<ServerContext>>,
    request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    // Client IP is injected into request extensions when served via
    // `into_make_service_with_connect_info`. When absent (e.g. router-level
    // tests) throttling is skipped but auth is still enforced.
    let ip = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(addr)| addr.ip());

    if let Some(ip) = ip
        && ctx.auth_throttle.is_throttled(ip)
    {
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }

    if !authorize(request.headers(), &ctx.server_cfg.api_key) {
        if let Some(ip) = ip
            && ctx.auth_throttle.record_failure(ip)
        {
            tracing::warn!(
                %ip,
                "Too many failed auth attempts from this IP; rejecting with 429 until the window resets"
            );
        }
        return Err(StatusCode::UNAUTHORIZED);
    }

    if let Some(ip) = ip {
        ctx.auth_throttle.clear(ip);
    }
    Ok(next.run(request).await)
}

/// Per-IP authentication-failure throttle. After `max` failed attempts within
/// `window_secs`, further requests from that IP are rejected with 429 until the
/// window rolls over. Slows down API-key brute forcing when the server is
/// exposed to a network (default bind is loopback; see [server].host).
pub struct AuthThrottle {
    max: u32,
    window_secs: u64,
    /// ip -> (failure count, window start unix secs). Plain std Mutex: never
    /// held across an await.
    state: std::sync::Mutex<HashMap<IpAddr, (u32, u64)>>,
}

impl AuthThrottle {
    pub fn new(max: u32, window_secs: u64) -> Self {
        Self {
            max,
            window_secs,
            state: std::sync::Mutex::new(HashMap::new()),
        }
    }

    fn now_secs() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }

    /// Record a failed attempt; returns true when the IP just crossed the limit.
    pub fn record_failure(&self, ip: IpAddr) -> bool {
        let now = Self::now_secs();
        let mut map = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let count = {
            let entry = map.entry(ip).or_insert((0, now));
            if now.saturating_sub(entry.1) >= self.window_secs {
                *entry = (0, now);
            }
            entry.0 = entry.0.saturating_add(1);
            entry.0
        };
        // Opportunistic cleanup so the map stays bounded under spoofed/rotating
        // sources; only kicks in at a size no single user would reach.
        if map.len() > 4096 {
            map.retain(|_, (_, start)| now.saturating_sub(*start) < self.window_secs);
        }
        count >= self.max
    }

    /// True when this IP is currently over the failure limit within its window.
    pub fn is_throttled(&self, ip: IpAddr) -> bool {
        let now = Self::now_secs();
        let map = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match map.get(&ip) {
            Some((count, start)) => {
                now.saturating_sub(*start) < self.window_secs && *count >= self.max
            }
            None => false,
        }
    }

    /// Forget failures for an IP after a successful authentication.
    pub fn clear(&self, ip: IpAddr) {
        let mut map = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        map.remove(&ip);
    }
}

type UploadError = (StatusCode, String);

pub async fn attach_file_handler(
    State(ctx): State<Arc<ServerContext>>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<AttachFileResponse>, UploadError> {
    let bad_request = |msg: &str| (StatusCode::BAD_REQUEST, msg.to_string());

    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|ct| ct.to_str().ok())
        .ok_or_else(|| bad_request("Missing Content-Type"))?;
    let boundary = parse_multipart_boundary(content_type)
        .ok_or_else(|| bad_request("Expected multipart/form-data with a boundary"))?;

    let body_bytes = axum::body::to_bytes(body, MAX_UPLOAD_BYTES)
        .await
        .map_err(|_| (StatusCode::PAYLOAD_TOO_LARGE, "Upload exceeds the size limit".to_string()))?;
    let body_stream = stream::once(async move { Ok::<_, std::io::Error>(body_bytes) });
    let mut multipart = Multipart::new(body_stream, boundary);

    let mut file_data: Option<(String, Vec<u8>)> = None;
    let mut conversation_id: Option<String> = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|_| bad_request("Malformed multipart body"))?
    {
        let name = field.name().unwrap_or("");
        match name {
            "file" => {
                let file_name = field
                    .file_name()
                    .ok_or_else(|| bad_request("File field has no filename"))?
                    .to_string();
                let data = field
                    .bytes()
                    .await
                    .map_err(|_| bad_request("Failed to read file field"))?
                    .to_vec();
                file_data = Some((file_name, data));
            }
            "conversation_id" => {
                let s = field
                    .text()
                    .await
                    .map_err(|_| bad_request("Failed to read conversation_id field"))?
                    .trim()
                    .to_string();
                if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
                    conversation_id = Some(s);
                }
            }
            _ => {}
        }
    }

    let (original_name, data) = file_data.ok_or_else(|| bad_request("Missing file field"))?;

    // Content is authoritative: reject spoofed/unsupported/oversized uploads.
    let class = upload_policy::classify(&original_name, &data).map_err(|reject| {
        (
            StatusCode::from_u16(reject.status_code()).unwrap_or(StatusCode::BAD_REQUEST),
            reject.message(),
        )
    })?;

    let subdir = conversation_id
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("_no_conversation");
    let uploads_base = ctx.config.uploads_dir();
    let target_dir = uploads_base.join(subdir);
    tokio::fs::create_dir_all(&target_dir).await.map_err(|_| {
        (StatusCode::INTERNAL_SERVER_ERROR, "Failed to create upload directory".to_string())
    })?;

    // Dedupe via the sha256 index: O(1) lookup instead of byte-comparing
    // every file in the target dir (each up to MAX_UPLOAD_BYTES).
    let sha256 = crate::uploads::sha256_hex(&data);
    {
        let storage = ctx.storage.clone();
        match storage.find_upload_by_hash(&sha256, subdir) {
            Ok(Some(existing)) => {
                let existing_path =
                    target_dir.join(format!("{}.{}", existing.uid, existing.ext));
                match tokio::fs::symlink_metadata(&existing_path).await {
                    // Under another name it is stored again, to keep the name.
                    Ok(_) if existing.original_name != original_name => {}
                    Ok(m) if !m.file_type().is_symlink() => {
                        tracing::info!(
                            uid = %existing.uid,
                            original_name = %original_name,
                            "Reused identical upload"
                        );
                        return Ok(Json(AttachFileResponse {
                            uid: existing.uid,
                            warning: unreadable_reason(&existing_path, &original_name).await,
                            original_name,
                            stored_path: existing_path.display().to_string(),
                        }));
                    }
                    _ => {
                        // Index row whose file vanished (or was replaced by a
                        // symlink): drop the stale row and store a fresh copy.
                        let _ = storage.delete_upload_record(&existing.uid);
                    }
                }
            }
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(error = %e, "Upload dedupe lookup failed; storing without dedupe");
            }
        }
    }

    let uid = Uuid::new_v4();
    let storage_name = format!("{}.{}", uid, class.ext);
    let path = target_dir.join(&storage_name);
    tokio::fs::write(&path, &data).await.map_err(|_| {
        (StatusCode::INTERNAL_SERVER_ERROR, "Failed to write upload".to_string())
    })?;

    // Track in the dedupe/cleanup index (best effort).
    {
        let storage = ctx.storage.clone();
        let rec = crate::storage::sqlite_storage_simple::UploadRecord {
            uid: uid.to_string(),
            conversation_key: subdir.to_string(),
            sha256,
            ext: class.ext.clone(),
            original_name: original_name.clone(),
            size_bytes: data.len() as i64,
            created_at: chrono::Utc::now().timestamp(),
        };
        if let Err(e) = storage.insert_upload_record(&rec) {
            tracing::warn!(error = %e, uid = %uid, "Failed to record upload in index");
        }
    }

    let stored_path = path.display().to_string();
    tracing::info!(
        uid = %uid,
        original_name = %original_name,
        ext = %class.ext,
        kind = ?class.kind,
        path = %stored_path,
        "Stored upload"
    );

    Ok(Json(AttachFileResponse {
        uid: uid.to_string(),
        warning: unreadable_reason(&path, &original_name).await,
        original_name,
        stored_path,
    }))
}

/// Serve an uploaded attachment's bytes for preview, by uid (authenticated).
pub async fn attachment_file_handler(
    State(ctx): State<Arc<ServerContext>>,
    Path(uid): Path<String>,
) -> Result<Response, StatusCode> {
    if uid.is_empty()
        || uid.contains('/')
        || uid.contains('\\')
        || uid.contains("..")
        || !uid.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let uploads_base = ctx.config.uploads_dir();
    let path = crate::uploads::find_any(&uploads_base, &uid)
        .await
        .ok_or(StatusCode::NOT_FOUND)?;
    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let mime = crate::llm::mime::sniff(&bytes)
        .map(|s| s.mime)
        .unwrap_or("application/octet-stream");
    let mut resp_headers = HeaderMap::new();
    insert_content_headers(&mut resp_headers, mime);
    Ok((resp_headers, bytes).into_response())
}

pub async fn remove_file_handler(
    State(ctx): State<Arc<ServerContext>>,
    Path(uid): Path<String>,
) -> Result<Json<RemoveFileResponse>, StatusCode> {
    // Reject path-ish or non-uuid-looking ids early.
    if uid.is_empty()
        || uid.contains('/')
        || uid.contains('\\')
        || uid.contains("..")
        || !uid.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return Err(StatusCode::BAD_REQUEST);
    }

    // The same file may be part of a message already sent: identical uploads
    // share one id.
    match ctx.storage.upload_in_use(&uid) {
        Ok(false) => {}
        Ok(true) => return Ok(Json(RemoveFileResponse { success: true })),
        Err(e) => {
            tracing::warn!(error = %e, uid = %uid, "Could not check whether the upload is in use; keeping it");
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
    }

    let uploads_base = ctx.config.uploads_dir();
    let mut removed = false;
    if let Some(path) = crate::uploads::find_any(&uploads_base, &uid).await
        && tokio::fs::remove_file(&path).await.is_ok()
    {
        removed = true;
        tracing::info!("Removed upload {}", uid);
    }
    // Drop the dedupe-index row regardless (it may point at a missing file).
    let storage = ctx.storage.clone();
    if let Err(e) = storage.delete_upload_record(&uid) {
        tracing::warn!(error = %e, uid = %uid, "Failed to remove upload index row");
    }

    Ok(Json(RemoveFileResponse { success: removed }))
}

#[derive(Debug, Serialize)]
pub struct PairingAddressResponse {
    /// `null` when no (valid) public address is configured.
    host: Option<String>,
    port: u16,
    tls: bool,
}

/// Address for a pairing code (see docs/pairing.md). Never the key: whoever
/// may ask already has it.
async fn pairing_address_handler(
    State(ctx): State<Arc<ServerContext>>,
) -> Json<PairingAddressResponse> {
    let server = &ctx.server_cfg;
    Json(PairingAddressResponse {
        host: server.public_host().ok().flatten().map(str::to_string),
        port: server.public_port,
        tls: server.public_tls,
    })
}

pub async fn ws_handler(
    ws: WebSocketUpgrade,
    State(ctx): State<Arc<ServerContext>>,
) -> Response {
    let ctx = ctx.clone();
    // Enforce size caps at the transport layer: without these, tungstenite
    // buffers up to its 64 MiB message / 16 MiB frame defaults before the
    // app-level check in the read loop ever sees the message (memory DoS).
    ws.max_message_size(websocket::MAX_WS_TEXT_BYTES)
        .max_frame_size(websocket::MAX_WS_FRAME_BYTES)
        .max_write_buffer_size(websocket::MAX_WS_WRITE_BUFFER_BYTES)
        .on_upgrade(move |socket| async move {
            if let Err(e) = websocket::handle_ws_upgraded(socket, ctx).await {
                tracing::warn!("WebSocket connection error: {}", e);
            }
        })
        .into_response()
}

/// Resolve `path` under `static_base` without escaping via `..`, absolute segments, or symlinks.
async fn resolve_static_path(static_base: &StdPath, path: &str) -> Option<PathBuf> {
    let path = path.trim_start_matches('/');
    if path.is_empty() {
        return None;
    }
    let user = StdPath::new(path);
    let mut joined = static_base.to_path_buf();
    for component in user.components() {
        match component {
            Component::Normal(seg) => joined.push(seg),
            _ => return None,
        }
    }
    let base_canon = tokio::fs::canonicalize(static_base).await.ok()?;
    let full_canon = tokio::fs::canonicalize(&joined).await.ok()?;
    if !full_canon.starts_with(&base_canon) {
        return None;
    }
    Some(full_canon)
}

/// Serve static files from config_dir/static at /api/static/{static_token}/{*path}.
/// Auth: ephemeral capability token from HealthOk (not the permanent API key).
pub async fn static_file_handler(
    Path((token, path)): Path<(String, String)>,
    State(ctx): State<Arc<ServerContext>>,
) -> Response {
    if !ct_eq_str(&token, &ctx.static_token) {
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    }
    let static_base = ctx.config.static_dir();
    let Some(full_path) = resolve_static_path(&static_base, &path).await else {
        return (StatusCode::NOT_FOUND, "Not found").into_response();
    };
    let meta = match tokio::fs::metadata(&full_path).await {
        Ok(m) => m,
        Err(_) => return (StatusCode::NOT_FOUND, "Not found").into_response(),
    };
    if !meta.is_file() {
        return (StatusCode::NOT_FOUND, "Not found").into_response();
    }
    let body = match tokio::fs::read(&full_path).await {
        Ok(b) => b,
        Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, "Failed to read file").into_response(),
    };
    let mime_type = mime_guess::from_path(&full_path).first_or_octet_stream();
    let mut resp_headers = HeaderMap::new();
    insert_content_headers(&mut resp_headers, mime_type.as_ref());
    if mime_type.as_ref() == "image/svg+xml" {
        // Defense in depth for user-published SVGs: sandbox neutralizes any
        // embedded script even if the file is opened directly in a browser.
        resp_headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("sandbox"),
        );
    }
    (resp_headers, body).into_response()
}

pub fn create_http_router(ctx: Arc<ServerContext>) -> Router {
    let auth_layer = middleware::from_fn_with_state(ctx.clone(), require_api_key);

    // Upload path: larger body limit, still authenticated.
    let upload = Router::new()
        .route("/api/attach-file", post(attach_file_handler))
        .route_layer(auth_layer.clone())
        .layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES));

    // Other authenticated HTTP routes (not WebSocket).
    let authed_http = Router::new()
        .route("/api/attach-file/{file_id}", delete(remove_file_handler))
        .route("/api/attachment/{uid}", get(attachment_file_handler))
        .route("/api/mcp-servers", get(list_mcp_servers_handler).post(super::mcp_manage::add_handler))
        // Add / edit / remove servers from the apps, probe, gallery.
        .route("/api/mcp-servers/probe", post(super::mcp_manage::probe_handler))
        .route(
            "/api/mcp-servers/{name}",
            axum::routing::patch(super::mcp_manage::patch_handler).delete(super::mcp_manage::delete_handler),
        )
        // Scheduled tasks.
        .route(
            "/api/scheduled-tasks",
            get(super::scheduled_api::list_handler).post(super::scheduled_api::create_handler),
        )
        .route(
            "/api/scheduled-tasks/{id}",
            axum::routing::put(super::scheduled_api::update_handler).delete(super::scheduled_api::delete_handler),
        )
        .route("/api/scheduled-tasks/{id}/pause", post(super::scheduled_api::pause_handler))
        .route("/api/scheduled-tasks/{id}/resume", post(super::scheduled_api::resume_handler))
        .route("/api/scheduled-tasks/{id}/run", post(super::scheduled_api::run_handler))
        .route("/api/mcp-gallery", get(super::mcp_manage::gallery_handler))
        .route("/api/pairing", get(pairing_address_handler))
        // Remote MCP OAuth (the client relays the authorization callback).
        .route("/api/mcp-servers/oauth/complete", post(super::mcp_api::oauth_complete_handler))
        .route("/api/mcp-servers/{name}/oauth/start", post(super::mcp_api::oauth_start_handler))
        .route("/api/mcp-servers/{name}/oauth/cancel", post(super::mcp_api::oauth_cancel_handler))
        .route("/api/mcp-servers/{name}/oauth/disconnect", post(super::mcp_api::oauth_disconnect_handler))
        .route("/api/mcp-servers/{name}/restart", post(super::mcp_api::restart_handler))
        .route_layer(auth_layer.clone())
        .layer(DefaultBodyLimit::max(MAX_HTTP_BODY_BYTES));

    // Static files: capability token auth inside handler.
    let static_routes = Router::new()
        .route(
            "/api/static/{static_token}/{*path}",
            get(static_file_handler),
        )
        .layer(DefaultBodyLimit::max(MAX_HTTP_BODY_BYTES));

    // Timed HTTP surface — do NOT wrap /ws (TimeoutLayer would kill long-lived sockets).
    let http = Router::new()
        .merge(upload)
        .merge(authed_http)
        .merge(static_routes)
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            HTTP_REQUEST_TIMEOUT,
        ));

    let ws = Router::new()
        .route("/ws", get(ws_handler))
        .route_layer(auth_layer);

    Router::new()
        .merge(http)
        .merge(ws)
        .with_state(ctx)
}

#[cfg(test)]
pub(in crate::server) mod tests {
    use super::*;

    #[test]
    fn mcp_server_info_json_shape() {
        let failed = MCPServerInfo {
            name: "fs".into(),
            display_name: None,
            transport: "stdio",
            auth: "none",
            url: None,
            tool_count: 0,
            tools: vec![],
            account_label: None,
            scopes: vec![],
            expires_at: None,
            status: MCPServerStatus::Failed { error: "boom".into() },
        };
        let v = serde_json::to_value(&failed).unwrap();
        assert_eq!(v["status"], "failed");
        assert_eq!(v["error"], "boom");
        assert_eq!(v["transport"], "stdio");
        assert!(v.get("url").is_none());

        let disabled = MCPServerInfo {
            status: MCPServerStatus::Disabled,
            ..failed
        };
        assert_eq!(serde_json::to_value(&disabled).unwrap()["status"], "disabled");
    }

    #[test]
    fn mcp_descriptor_never_leaks_header_values() {
        let cfg: agentic_loop::mcp_config::model::MCPServerConfig = serde_json::from_str(
            r#"{"url":"https://x.example/mcp","headers":{"Authorization":"Bearer SECRET"},"display_name":"X"}"#,
        )
        .unwrap();
        let (transport, auth, url, display) = mcp_server_descriptor(Some(&cfg));
        assert_eq!((transport, auth), ("http", "headers"));
        assert_eq!(url.as_deref(), Some("https://x.example/mcp"));
        assert_eq!(display.as_deref(), Some("X"));
        let info = MCPServerInfo {
            name: "x".into(),
            display_name: display,
            transport,
            auth,
            url,
            tool_count: 1,
            tools: vec!["t".into()],
            account_label: None,
            scopes: vec![],
            expires_at: None,
            status: MCPServerStatus::Connected,
        };
        let json = serde_json::to_string(&info).unwrap();
        assert!(!json.contains("SECRET"));
        assert!(json.contains(r#""status":"connected""#));
    }

    #[test]
    fn attachment_filename_exact_match() {
        let uid = "11111111-2222-3333-4444-555555555555";
        assert!(crate::uploads::filename_matches(&format!("{uid}.png"), uid));
        assert!(!crate::uploads::filename_matches(&format!("{uid}x.png"), uid));
        assert!(!crate::uploads::filename_matches(&format!("{uid}.tar.gz"), uid));
        assert!(!crate::uploads::filename_matches(uid, uid));
    }

    #[test]
    fn parses_multipart_boundary_variants() {        // Standard form
        assert_eq!(
            parse_multipart_boundary("multipart/form-data; boundary=abc123").as_deref(),
            Some("abc123")
        );
        // Quoted boundary
        assert_eq!(
            parse_multipart_boundary("multipart/form-data; boundary=\"quoted-x\"").as_deref(),
            Some("quoted-x")
        );
        // Case variations + extra parameters before boundary
        assert_eq!(
            parse_multipart_boundary("Multipart/Form-Data; charset=utf-8; boundary=xyz").as_deref(),
            Some("xyz")
        );
        // Wrong media type / missing / empty
        assert_eq!(parse_multipart_boundary("application/json; boundary=abc"), None);
        assert_eq!(parse_multipart_boundary("multipart/form-data"), None);
        assert_eq!(parse_multipart_boundary("multipart/form-data; boundary=\"\""), None);
        assert_eq!(parse_multipart_boundary("multipart/form-data; boundary="), None);
    }

    #[test]
    fn auth_throttle_locks_after_max_failures() {
        let throttle = AuthThrottle::new(3, 60);
        let ip: IpAddr = "10.1.2.3".parse().unwrap();
        let other: IpAddr = "10.1.2.4".parse().unwrap();

        assert!(!throttle.is_throttled(ip));
        assert!(!throttle.record_failure(ip)); // 1
        assert!(!throttle.record_failure(ip)); // 2
        assert!(throttle.record_failure(ip)); // 3 -> crosses the limit
        assert!(throttle.is_throttled(ip));
        // Other IPs are unaffected.
        assert!(!throttle.is_throttled(other));

        // A successful auth clears the counter.
        throttle.clear(ip);
        assert!(!throttle.is_throttled(ip));
        assert!(!throttle.record_failure(ip));
    }

    #[tokio::test]
    async fn auth_throttle_returns_429_after_repeated_failures() {
        use std::net::{Ipv4Addr, SocketAddrV4};
        use tower::ServiceExt;

        let ctx = test_ctx_with("test-key-0123456789abcdef", 2);
        let app = create_http_router(ctx);
        let peer = ConnectInfo(SocketAddr::V4(SocketAddrV4::new(
            Ipv4Addr::new(203, 0, 113, 9),
            1234,
        )));

        let bad = || {
            Request::builder()
                .uri("/api/mcp-servers")
                .extension(peer)
                .header("x-api-key", "wrong")
                .body(Body::empty())
                .unwrap()
        };

        // First two wrong-key attempts: 401. Third crosses the limit: 429.
        assert_eq!(
            app.clone().oneshot(bad()).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            app.clone().oneshot(bad()).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            app.clone().oneshot(bad()).await.unwrap().status(),
            StatusCode::TOO_MANY_REQUESTS
        );

        // Throttle is per-IP: a correct key from a different IP still works.
        let other = ConnectInfo(SocketAddr::V4(SocketAddrV4::new(
            Ipv4Addr::new(198, 51, 100, 7),
            1,
        )));
        let ok_req = Request::builder()
            .uri("/api/mcp-servers")
            .extension(other)
            .header("x-api-key", "test-key-0123456789abcdef")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            app.oneshot(ok_req).await.unwrap().status(),
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn resolve_static_rejects_traversal() {
        let base = std::env::temp_dir().join(format!("luna_static_test_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("ok.txt"), b"hi").unwrap();
        assert!(resolve_static_path(&base, "ok.txt").await.is_some());
        assert!(resolve_static_path(&base, "../ok.txt").await.is_none());
        assert!(resolve_static_path(&base, "/etc/passwd").await.is_none());
        assert!(resolve_static_path(&base, "a/../../etc/passwd").await.is_none());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Minimal ServerContext over a throwaway temp DB for router-level tests.
    pub(in crate::server) fn test_ctx(api_key: &str) -> Arc<ServerContext> {
        test_ctx_with(api_key, 30)
    }

    fn test_ctx_with(api_key: &str, auth_rate_limit_max: u32) -> Arc<ServerContext> {
        use crate::prompts::PromptManager;
        use crate::services::ScheduleService;
        use crate::storage::sqlite_storage_simple::SqliteSettings;
        use crate::storage::Storage;
        use agentic_loop::mcp_servers_registry::MCPServerRegistry;
        use tokio::sync::RwLock;

        let mut config = crate::config::AppConfig::default();
        config.server.api_key = api_key.to_string();
        config.server.auth_rate_limit_max = auth_rate_limit_max;
        let config = Arc::new(config);

        let db_path = std::env::temp_dir().join(format!("luna_http_test_{}.db", Uuid::new_v4()));
        let storage =
            Storage::new_with_settings(&db_path, SqliteSettings::default()).expect("test db");
        // Unlink now; the open connection keeps working and nothing lingers.
        let _ = std::fs::remove_file(&db_path);
        let storage = Arc::new(storage);
        let mcp_registry = Arc::new(RwLock::new(MCPServerRegistry::new()));

        Arc::new(ServerContext {
            config: config.clone(),
            server_cfg: Arc::new(config.server.clone()),
            static_token: Uuid::new_v4().to_string(),
            auth_throttle: Arc::new(AuthThrottle::new(
                config.server.auth_rate_limit_max,
                config.server.auth_rate_limit_window_secs,
            )),
            prompt_manager: PromptManager { system_prompt: None },
            storage: storage.clone(),
            mcp_registry: mcp_registry.clone(),
            mcp_oauth: Arc::new(agentic_loop::mcp_oauth::McpOAuthService::new(
                mcp_registry,
                agentic_loop::mcp_oauth::store::FileTokenStore::new(
                    std::env::temp_dir().join(format!("luna_http_test_tokens_{}.json", Uuid::new_v4())),
                ),
                Default::default(),
            )),
            mcp_config_store: Arc::new(crate::config::mcp_store::McpConfigStore::with_config(
                std::env::temp_dir().join(format!("luna_http_test_mcp_{}.json", Uuid::new_v4())),
                crate::config::MCPConfig::default(),
            )),
            subscriptions: Arc::new(
                crate::server::conversation_subscriptions::ConversationSubscriptions::new(),
            ),
            schedule_service: Arc::new(ScheduleService::new(storage, "local")),
            embedding_provider: None,
            active_agent_runs: Arc::new(RwLock::new(std::collections::HashMap::new())),
            client_tools: Default::default(),
        })
    }

    /// The MCP server list endpoint reads tool snapshots only: it answers
    /// promptly while a connection's lock is held (as during a restart).
    #[tokio::test]
    async fn list_mcp_servers_does_not_wait_for_busy_connection() {
        use agentic_loop::mcp_config::model::MCPServerConfig;
        use agentic_loop::mcp_connection::MCPConnection;
        use tower::ServiceExt;

        let ctx = test_ctx("test-key-0123456789abcdef");
        let cfg = MCPServerConfig { command: Some("true".into()), ..Default::default() };
        let conn = ctx
            .mcp_registry
            .write()
            .await
            .insert_connection("busy".into(), MCPConnection::new("busy".into(), cfg));
        let busy = tokio::spawn(async move {
            let _g = conn.write().await;
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let app = create_http_router(ctx);
        let started = std::time::Instant::now();
        let resp = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            app.oneshot(
                Request::builder()
                    .uri("/api/mcp-servers")
                    .header("x-api-key", "test-key-0123456789abcdef")
                    .body(Body::empty())
                    .unwrap(),
            ),
        )
        .await
        .expect("/api/mcp-servers blocked by a busy connection")
        .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(v.to_string().contains("\"busy\""), "{v}");
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        busy.abort();
    }

    /// A failed restart (`restart_shared`) shows up as `Failed { error }` in
    /// the MCP server list endpoint, with no tools.
    #[tokio::test]
    async fn list_mcp_servers_shows_failed_restart_as_failed() {
        use agentic_loop::mcp_config::model::MCPServerConfig;
        use agentic_loop::mcp_connection::MCPConnection;
        use agentic_loop::mcp_servers_registry::MCPServerRegistry;
        use tower::ServiceExt;

        let ctx = test_ctx("test-key-0123456789abcdef");
        let cfg = MCPServerConfig { command: Some("false".into()), ..Default::default() };
        ctx.mcp_registry
            .write()
            .await
            .insert_connection("broken".into(), MCPConnection::new("broken".into(), cfg));
        let err = MCPServerRegistry::restart_shared(&ctx.mcp_registry, "broken", None)
            .await
            .expect_err("restart of `false` must fail");
        let app = create_http_router(ctx.clone());
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/mcp-servers")
                    .header("x-api-key", "test-key-0123456789abcdef")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        eprintln!("restart error: {err}\nstatus body: {v}");
        let servers = v["servers"].as_array().expect("servers array");
        let s = servers.iter().find(|s| s["name"] == "broken").expect("broken listed");
        assert_eq!(s["status"], "failed", "{s}");
        assert!(!s["error"].as_str().unwrap_or("").is_empty(), "{s}");
        assert_eq!(s["tool_count"], 0);
    }

    #[tokio::test]
    async fn auth_middleware_gates_api_routes() {
        use tower::ServiceExt;

        let ctx = test_ctx("test-key-0123456789abcdef");
        let app = create_http_router(ctx);

        // No key -> 401
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/mcp-servers")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // Wrong key -> 401
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/mcp-servers")
                    .header("x-api-key", "wrong-key")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // x-api-key -> 200
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/mcp-servers")
                    .header("x-api-key", "test-key-0123456789abcdef")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // Authorization: Bearer -> 200
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/mcp-servers")
                    .header("authorization", "Bearer test-key-0123456789abcdef")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // /ws is gated before the upgrade handshake
        let resp = app
            .oneshot(Request::builder().uri("/ws").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn pairing_address_needs_the_key_and_omits_it() {
        use tower::ServiceExt;

        const KEY: &str = "test-key-0123456789abcdef";
        let get = |host: Option<&str>, key: &str| {
            let mut ctx = test_ctx(KEY);
            let mut server = (*ctx.server_cfg).clone();
            server.public_host = host.map(str::to_string);
            Arc::get_mut(&mut ctx).unwrap().server_cfg = Arc::new(server);
            let request = Request::builder()
                .uri("/api/pairing")
                .header("x-api-key", key)
                .body(Body::empty())
                .unwrap();
            async move {
                let resp = create_http_router(ctx).oneshot(request).await.unwrap();
                let status = resp.status();
                let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
                (status, String::from_utf8(body.to_vec()).unwrap())
            }
        };

        let (status, body) = get(Some("luna.example.com"), "wrong").await;
        assert_eq!((status, body.as_str()), (StatusCode::UNAUTHORIZED, ""));

        let (status, body) = get(Some("luna.example.com"), KEY).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, r#"{"host":"luna.example.com","port":443,"tls":true}"#);

        for unset in [None, Some("https://user:pw@x")] {
            assert_eq!(get(unset, KEY).await.1, r#"{"host":null,"port":443,"tls":true}"#);
        }
    }

    #[test]
    fn mcp_descriptor_redacts_url_query_and_token_path() {
        let cfg: agentic_loop::mcp_config::model::MCPServerConfig = serde_json::from_str(
            r#"{"url":"https://actions.zapier.com/mcp/s/sk_aB3dE5fG7hJ9kL1mN3pQ5rS7/mcp?api_key=QKEYSECRET"}"#,
        )
        .unwrap();
        let (_, _, url, _) = mcp_server_descriptor(Some(&cfg));
        assert_eq!(url.as_deref(), Some("https://actions.zapier.com/mcp/s/•••/mcp"));
    }

    /// GET /api/mcp-servers must not echo URL secrets, neither in `url` nor in
    /// the failure `error` string.
    #[tokio::test]
    async fn list_mcp_servers_endpoint_redacts_url_secrets() {
        use tower::ServiceExt;

        let key = "test-key-0123456789abcdef";
        let ctx = test_ctx(key);
        let engine_cfg: agentic_loop::mcp_config::MCPConfig = serde_json::from_str(
            r#"{"mcpServers":{
                "q":{"url":"http://127.0.0.1:1/mcp?api_key=QUERYSECRET42"},
                "zap":{"url":"http://127.0.0.1:1/s/AbCdEfGh1234567890XyZw/mcp"}
            }}"#,
        )
        .unwrap();
        ctx.mcp_registry
            .write()
            .await
            .initialize_from_config(&engine_cfg)
            .await
            .unwrap();
        let resp = create_http_router(ctx)
            .oneshot(
                Request::builder()
                    .uri("/api/mcp-servers")
                    .header("x-api-key", key)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let body = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(!body.contains("QUERYSECRET42"), "{body}");
        assert!(!body.contains("AbCdEfGh1234567890XyZw"), "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        let get = |n: &str| {
            v["servers"]
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["name"] == n)
                .unwrap()
                .clone()
        };
        assert_eq!(get("q")["url"], "http://127.0.0.1:1/mcp");
        assert_eq!(get("zap")["url"], "http://127.0.0.1:1/s/•••/mcp");
        assert_eq!(get("q")["status"], "failed");
    }

    /// Tester-added (PR1 re-verify): userinfo, fragment, Zapier token path and
    /// query secrets never reach the response (url field or error string), and
    /// plain URLs are returned unchanged.
    #[tokio::test]
    async fn list_mcp_servers_endpoint_redacts_userinfo_fragment_and_token_path() {
        use tower::ServiceExt;

        let key = "test-key-0123456789abcdef";
        let ctx = test_ctx(key);
        let engine_cfg: agentic_loop::mcp_config::MCPConfig = serde_json::from_str(
            r#"{"mcpServers":{
                "userinfo":{"url":"http://alice:USERINFOPW77@127.0.0.1:1/mcp"},
                "frag":{"url":"http://127.0.0.1:1/mcp#access_token=FRAGSECRET88"},
                "zapier":{"url":"http://127.0.0.1:1/api/mcp/s/a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6/sse",
                          "headers":{"Authorization":"Bearer ZAPHDR99"}},
                "all":{"url":"http://bob:ALLPW11@127.0.0.1:1/s/ZmFrZS10b2tlbi1mb3ItdGVzdGluZw/mcp?api_key=ALLQ22#ALLF33"},
                "plain":{"url":"https://mcp.deepwiki.com/mcp","disabled":true}
            }}"#,
        )
        .unwrap();
        ctx.mcp_registry
            .write()
            .await
            .initialize_from_config(&engine_cfg)
            .await
            .unwrap();
        // failed_servers itself (not just the API view) must be clean.
        {
            let reg = ctx.mcp_registry.read().await;
            let all_errors = format!("{:?}", reg.failed_servers);
            for s in [
                "USERINFOPW77", "FRAGSECRET88", "a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6", "ZAPHDR99",
                "ALLPW11", "ZmFrZS10b2tlbi1mb3ItdGVzdGluZw", "ALLQ22", "ALLF33",
            ] {
                assert!(!all_errors.contains(s), "failed_servers leaked {s}: {all_errors}");
            }
            assert_eq!(reg.failed_servers.len(), 4, "{all_errors}");
        }
        let resp = create_http_router(ctx)
            .oneshot(
                Request::builder()
                    .uri("/api/mcp-servers")
                    .header("x-api-key", key)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let body = String::from_utf8(bytes.to_vec()).unwrap();
        for s in [
            "USERINFOPW77", "alice", "FRAGSECRET88", "access_token",
            "a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6", "ZAPHDR99", "ALLPW11", "bob",
            "ZmFrZS10b2tlbi1mb3ItdGVzdGluZw", "ALLQ22", "ALLF33",
        ] {
            assert!(!body.contains(s), "leaked {s}: {body}");
        }
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        let get = |n: &str| {
            v["servers"].as_array().unwrap().iter().find(|s| s["name"] == n).unwrap().clone()
        };
        assert_eq!(get("userinfo")["url"], "http://127.0.0.1:1/mcp");
        assert_eq!(get("frag")["url"], "http://127.0.0.1:1/mcp");
        assert_eq!(get("zapier")["url"], "http://127.0.0.1:1/api/mcp/s/•••/sse");
        assert_eq!(get("all")["url"], "http://127.0.0.1:1/s/•••/mcp");
        assert_eq!(get("plain")["url"], "https://mcp.deepwiki.com/mcp");
        for n in ["userinfo", "frag", "zapier", "all"] {
            assert_eq!(get(n)["status"], "failed", "{n}");
        }
    }

    /// Tester-added (PR1): end-to-end GET /api/mcp-servers over the real router
    /// with a registry initialised from a mixed config.
    #[tokio::test]
    async fn list_mcp_servers_endpoint_shape_and_no_header_leak() {
        use tower::ServiceExt;

        let key = "test-key-0123456789abcdef";
        let ctx = test_ctx(key);
        let engine_cfg: agentic_loop::mcp_config::MCPConfig = serde_json::from_str(
            r#"{"mcpServers":{
                "off":{"command":"definitely-not-a-real-binary-luna","disabled":true,
                       "display_name":"Off Server"},
                "remote_hdr":{"type":"streamable_http","url":"http://127.0.0.1:1/mcp",
                       "headers":{"Authorization":"Bearer HEADER_SECRET_VALUE_123"},
                       "display_name":"Remote"},
                "remote_oauth":{"url":"https://oauth.invalid/mcp",
                       "headers":{"X-Other":"OTHER_SECRET_VALUE_456"},
                       "auth":{"client_id":"cid","client_secret":"CLIENT_SECRET_789"}},
                "bad_stdio":{"command":"definitely-not-a-real-binary-luna",
                       "headers":{"X-Ignored":"STDIO_HDR_SECRET_000"}}
            }}"#,
        )
        .unwrap();
        ctx.mcp_registry
            .write()
            .await
            .initialize_from_config(&engine_cfg)
            .await
            .unwrap();
        let app = create_http_router(ctx);

        // Still gated by api_key.
        let resp = app
            .clone()
            .oneshot(Request::builder().uri("/api/mcp-servers").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/mcp-servers")
                    .header("x-api-key", key)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let body = String::from_utf8(bytes.to_vec()).unwrap();
        for secret in [
            "HEADER_SECRET_VALUE_123",
            "OTHER_SECRET_VALUE_456",
            "CLIENT_SECRET_789",
            "STDIO_HDR_SECRET_000",
        ] {
            assert!(!body.contains(secret), "leaked {secret}: {body}");
        }
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        let servers = v["servers"].as_array().unwrap();
        assert_eq!(servers.len(), 4, "{body}");
        let get = |n: &str| servers.iter().find(|s| s["name"] == n).unwrap().clone();

        let off = get("off");
        assert_eq!(off["status"], "disabled");
        assert_eq!(off["display_name"], "Off Server");
        assert_eq!(off["transport"], "stdio");
        assert_eq!(off["auth"], "none");
        assert!(off.get("url").is_none());

        let rh = get("remote_hdr");
        assert_eq!(rh["status"], "failed", "{rh}");
        assert_eq!(rh["transport"], "http");
        assert_eq!(rh["auth"], "headers");
        assert_eq!(rh["url"], "http://127.0.0.1:1/mcp");
        assert_eq!(rh["display_name"], "Remote");

        // OAuth configured, no stored token: needs a sign-in (no error text).
        let ro = get("remote_oauth");
        assert_eq!(ro["status"], "needs_auth", "{ro}");
        assert_eq!(ro["auth"], "oauth");
        assert!(ro.get("error").is_none(), "{ro}");

        let bs = get("bad_stdio");
        assert_eq!(bs["status"], "failed");
        assert_eq!(bs["transport"], "stdio");
        assert_eq!(bs["auth"], "none");
        assert!(bs.get("url").is_none());
        assert!(bs.get("display_name").is_none());
    }

    #[tokio::test]
    async fn static_route_requires_capability_token() {
        use tower::ServiceExt;

        let ctx = test_ctx("test-key-0123456789abcdef");
        let token = ctx.static_token.clone();
        let app = create_http_router(ctx);

        // Wrong token -> 401 (token is checked before touching the filesystem)
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/static/not-the-token/nope.txt")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // Right token, missing file -> 404
        let resp = app
            .oneshot(
                Request::builder()
                    .uri(format!("/api/static/{token}/definitely-missing.txt"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }
}
