//! Router-level tests of add / patch / delete / probe / gallery against
//! local mocks (127.0.0.1, no network; explicit-loopback http URLs pass the
//! SSRF guard without `allow_private_mcp_urls`).
//!
//! - plain mock: `/open` (MCP, no auth), `/keyed` (MCP behind `X-Api-Key`,
//!   bare 401 without OAuth metadata), `/html` (not MCP: 404 on POST);
//! - OAuth mock: `/mcp` answers 401 with a `resource_metadata` challenge;
//!   PRM + AS metadata (with or without a registration endpoint).

use super::*;
use crate::server::http::create_http_router;
use axum::body::Body;
use axum::http::{header, HeaderMap, Request};
use serde_json::{json, Value};
use std::time::Duration;
use tower::ServiceExt;

const KEY: &str = "test-key-0123456789abcdef";
const SECRET: &str = "HDRSECRET-7f3a";
const TEST_BOUND: Duration = Duration::from_secs(5);

async fn bounded<F: std::future::Future<Output = ()>>(f: F) {
    tokio::time::timeout(TEST_BOUND, f).await.expect("test exceeded its 5s bound");
}

fn mcp_result(msg: &Value, tool: &str) -> Response {
    let Some(id) = msg.get("id").cloned() else {
        return StatusCode::ACCEPTED.into_response();
    };
    let result = match msg["method"].as_str().unwrap_or_default() {
        "server/discover" => json!({"resultType": "complete", "supportedVersions": ["2026-07-28"],
            "capabilities": {"tools": {}}, "ttlMs": 0, "cacheScope": "public"}),
        "tools/list" => json!({"tools": [{"name": tool, "inputSchema": {"type": "object"}}],
            "resultType": "complete", "cacheScope": "public", "ttlMs": 0}),
        _ => return Json(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "nope"}})).into_response(),
    };
    Json(json!({"jsonrpc": "2.0", "id": id, "result": result})).into_response()
}

async fn not_allowed() -> StatusCode {
    StatusCode::METHOD_NOT_ALLOWED
}

/// Plain mock; returns its base URL.
async fn spawn_plain() -> String {
    use axum::routing::post;
    async fn open(Json(msg): Json<Value>) -> Response {
        mcp_result(&msg, "open_tool")
    }
    async fn keyed(headers: HeaderMap, Json(msg): Json<Value>) -> Response {
        if headers.get("x-api-key").and_then(|v| v.to_str().ok()) != Some(SECRET) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        mcp_result(&msg, "keyed_tool")
    }
    async fn html() -> Response {
        (StatusCode::NOT_FOUND, "<html>nope</html>").into_response()
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = axum::Router::new()
        .route("/open", post(open).get(not_allowed).delete(not_allowed))
        .route("/keyed", post(keyed).get(not_allowed).delete(not_allowed))
        .route("/html", post(html).get(html));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

/// OAuth-protected mock; returns its base URL (`{base}/mcp` is the server).
async fn spawn_oauth(dcr: bool) -> String {
    use axum::routing::{get, post};
    #[derive(Clone)]
    struct M {
        base: String,
        dcr: bool,
    }
    async fn mcp(State(m): State<M>) -> Response {
        let challenge = format!("Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp\"", m.base);
        (StatusCode::UNAUTHORIZED, [(header::WWW_AUTHENTICATE, challenge)]).into_response()
    }
    async fn prm(State(m): State<M>) -> Json<Value> {
        Json(json!({"resource": format!("{}/mcp", m.base), "authorization_servers": [m.base], "scopes_supported": ["read"]}))
    }
    async fn as_md(State(m): State<M>) -> Json<Value> {
        let mut md = json!({
            "issuer": m.base,
            "authorization_endpoint": format!("{}/authorize", m.base),
            "token_endpoint": format!("{}/token", m.base),
            "scopes_supported": ["read", "write"],
            "response_types_supported": ["code"],
            "code_challenge_methods_supported": ["S256"],
        });
        if m.dcr {
            md["registration_endpoint"] = json!(format!("{}/register", m.base));
        }
        Json(md)
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = axum::Router::new()
        .route("/mcp", post(mcp).get(not_allowed).delete(not_allowed))
        .route("/.well-known/oauth-protected-resource/mcp", get(prm))
        .route("/.well-known/oauth-authorization-server", get(as_md))
        .with_state(M { base: base.clone(), dcr });
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

struct Env {
    ctx: Arc<ServerContext>,
    app: axum::Router,
    dir: std::path::PathBuf,
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn policy(enabled_mcp: &[&str], enabled_tools: &[&str]) -> crate::config::ToolsPolicy {
    crate::config::ToolsPolicy {
        enabled_mcp: enabled_mcp.iter().map(|s| s.to_string()).collect(),
        enabled_tools: enabled_tools.iter().map(|s| s.to_string()).collect(),
        disabled_tools: Vec::new(),
    }
}

/// Profiles: `default` + `writer` share policy `default` (`enabled_mcp =
/// ["fs"]`), `coder` has `["*"]`, `locked` allows no tools.
async fn env() -> Env {
    use crate::config::LlmProfile;
    use crate::prompts::PromptManager;
    use crate::services::ScheduleService;
    use crate::storage::sqlite_storage_simple::SqliteSettings;
    use crate::storage::Storage;
    use agentic_loop::mcp_oauth::store::FileTokenStore;
    use agentic_loop::mcp_oauth::McpOAuthService;
    use tokio::sync::RwLock;
    use uuid::Uuid;

    let dir = std::env::temp_dir().join(format!("luna_mcp_manage_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut config = AppConfig::default();
    config.server.api_key = KEY.to_string();
    let profile = |policy: &str| LlmProfile { tools_policy: policy.into(), ..LlmProfile::default() };
    config.profiles = [
        ("default".to_string(), profile("default")),
        ("writer".to_string(), profile("default")),
        ("coder".to_string(), profile("coder")),
        ("locked".to_string(), profile("none")),
    ]
    .into();
    config.tools_policies = [
        ("default".to_string(), policy(&["fs"], &["*"])),
        ("coder".to_string(), policy(&["*"], &["*"])),
        ("none".to_string(), policy(&[], &[])),
    ]
    .into();
    let config = Arc::new(config);
    let db_path = dir.join("test.db");
    let storage = Arc::new(Storage::new_with_settings(&db_path, SqliteSettings::default()).expect("test db"));
    let store = FileTokenStore::new(dir.join("mcp_tokens.json"));
    let mut reg = MCPServerRegistry::new();
    reg.set_token_store(store.clone());
    let registry = Arc::new(RwLock::new(reg));
    let oauth = McpOAuthService::new(registry.clone(), store, Default::default());
    let mcp_config_store =
        Arc::new(crate::config::mcp_store::McpConfigStore::load(dir.join("mcp_config.json")).unwrap());
    let ctx = Arc::new(ServerContext {
        config: config.clone(),
        server_cfg: Arc::new(config.server.clone()),
        static_token: Uuid::new_v4().to_string(),
        auth_throttle: Arc::new(crate::server::http::AuthThrottle::new(30, 60)),
        prompt_manager: PromptManager { system_prompt: None },
        storage: storage.clone(),
        mcp_registry: registry,
        mcp_oauth: Arc::new(oauth),
        mcp_config_store,
        subscriptions: Arc::new(crate::server::conversation_subscriptions::ConversationSubscriptions::new()),
        schedule_service: Arc::new(ScheduleService::new(storage, "local")),
        embedding_provider: None,
        active_agent_runs: Arc::new(RwLock::new(HashMap::new())),
        client_tools: Default::default(),
    });
    let app = create_http_router(ctx.clone());
    Env { ctx, app, dir }
}

impl Env {
    async fn call(&self, method: &str, path: &str, body: Option<Value>) -> (StatusCode, String, Value) {
        let mut req = Request::builder().method(method).uri(path).header("x-api-key", KEY);
        let body = match body {
            Some(b) => {
                req = req.header(header::CONTENT_TYPE, "application/json");
                Body::from(b.to_string())
            }
            None => Body::empty(),
        };
        let resp = self.app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let json = serde_json::from_str(&text).unwrap_or(Value::Null);
        (status, text, json)
    }

    fn file(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.dir.join("mcp_config.json")).unwrap()).unwrap()
    }
}

#[tokio::test]
async fn new_routes_require_api_key() {
    bounded(async {
        let e = env().await;
        for (method, path) in [
            ("POST", "/api/mcp-servers"),
            ("POST", "/api/mcp-servers/probe"),
            ("PATCH", "/api/mcp-servers/x"),
            ("DELETE", "/api/mcp-servers/x"),
            ("GET", "/api/mcp-gallery"),
        ] {
            for key in [None, Some("wrong-key-0123456789abcdef")] {
                let mut req = Request::builder().method(method).uri(path).header(header::CONTENT_TYPE, "application/json");
                if let Some(k) = key {
                    req = req.header("x-api-key", k);
                }
                let resp = e.app.clone().oneshot(req.body(Body::from("{}")).unwrap()).await.unwrap();
                assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{method} {path} {key:?}");
            }
        }
    })
    .await;
}

/// Add a no-auth server: 201 entry (connected, header value masked),
/// written to mcp_config.json, connected in the registry.
#[tokio::test]
async fn add_no_auth_server_connects_and_writes_config() {
    bounded(async {
        let e = env().await;
        let base = spawn_plain().await;
        let url = format!("{base}/keyed");
        let (status, text, v) = e
            .call(
                "POST",
                "/api/mcp-servers",
                Some(json!({"name": "keyed", "url": url, "display_name": "Keyed", "headers": {"X-Api-Key": SECRET}})),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{text}");
        assert_eq!(v["name"], "keyed");
        assert_eq!(v["display_name"], "Keyed");
        assert_eq!(v["status"], "connected");
        assert_eq!(v["transport"], "http");
        assert_eq!(v["tools"], json!(["keyed_tool"]));
        assert!(!text.contains(SECRET), "header value echoed: {text}");
        // Policy `default` doesn't match "keyed"; `coder` does; `locked` allows no tools.
        assert_eq!(v["profiles_with_access"], json!(["coder"]));
        assert_eq!(v["profiles_without_access"], json!(["default", "locked", "writer"]));

        let f = e.file();
        assert_eq!(f["mcpServers"]["keyed"]["url"], url);
        assert_eq!(f["mcpServers"]["keyed"]["headers"]["X-Api-Key"], SECRET);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(e.dir.join("mcp_config.json")).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert!(e.ctx.mcp_registry.read().await.servers.contains_key("keyed"));

        let (status, _, err) = e.call("POST", "/api/mcp-servers", Some(json!({"name": "keyed", "url": url}))).await;
        assert_eq!((status, err["code"].as_str()), (StatusCode::CONFLICT, Some("name_taken")));
        for bad in ["", "Upper", "has space", "x/y", &"a".repeat(49)] {
            let (status, _, err) = e.call("POST", "/api/mcp-servers", Some(json!({"name": bad, "url": url}))).await;
            assert_eq!((status, err["code"].as_str()), (StatusCode::BAD_REQUEST, Some("invalid_name")), "{bad:?}");
        }
        let (status, _, err) = e
            .call("POST", "/api/mcp-servers", Some(json!({"name": "h", "url": url, "headers": {"bad name": "v"}})))
            .await;
        assert_eq!((status, err["code"].as_str()), (StatusCode::BAD_REQUEST, Some("invalid_headers")));
    })
    .await;
}

#[tokio::test]
async fn add_oauth_server_needs_auth() {
    bounded(async {
        let e = env().await;
        let base = spawn_oauth(true).await;
        let (status, text, v) =
            e.call("POST", "/api/mcp-servers", Some(json!({"name": "locked", "url": format!("{base}/mcp")}))).await;
        assert_eq!(status, StatusCode::CREATED, "{text}");
        assert_eq!(v["status"], "needs_auth");
        assert_eq!(v["auth"], "oauth");

        // Pre-registered client: stored in the config, never echoed.
        let body = json!({"name": "gh", "url": format!("{base}/mcp"),
                          "auth": {"client_id": "cid-1", "client_secret": "CLIENTSECRET-9", "scope": "repo"}});
        let (status, text, v) = e.call("POST", "/api/mcp-servers", Some(body)).await;
        assert_eq!(status, StatusCode::CREATED, "{text}");
        assert_eq!((v["status"].as_str(), v["auth"].as_str()), (Some("needs_auth"), Some("oauth")));
        assert!(!text.contains("CLIENTSECRET-9"), "secret echoed: {text}");
        let f = e.file();
        assert_eq!(f["mcpServers"]["gh"]["auth"], json!({"client_id": "cid-1", "client_secret": "CLIENTSECRET-9", "scope": "repo"}));
    })
    .await;
}

/// `enable_for_profiles` grants the profile's policy (shared by `writer`),
/// persisted on the server entry; the next run's allow-set includes it.
#[tokio::test]
async fn enable_for_profiles_grants_policy() {
    bounded(async {
        let e = env().await;
        let base = spawn_plain().await;
        let (status, text, v) = e
            .call(
                "POST",
                "/api/mcp-servers",
                Some(json!({"name": "open", "url": format!("{base}/open"), "enable_for_profiles": ["default", "coder", "locked"]})),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{text}");
        // coder already matched ("*"); locked's policy is granted but allows no tools.
        assert_eq!(e.file()["mcpServers"]["open"]["tools_policies"], json!(["default", "none"]));
        assert_eq!(v["profiles_with_access"], json!(["coder", "default", "writer"]));
        assert_eq!(v["profiles_without_access"], json!(["locked"]));

        let profile = e.ctx.config.profiles["writer"].clone();
        let allowed = crate::tools_policy::compute_allowed_tool_names(&e.ctx.mcp_registry, &e.ctx.config, &profile)
            .await
            .unwrap();
        assert!(allowed.contains("open_tool"), "granted server's tools allowed for a profile sharing the policy");

        let (status, _, err) = e
            .call("POST", "/api/mcp-servers", Some(json!({"name": "o2", "url": format!("{base}/open"), "enable_for_profiles": ["ghost"]})))
            .await;
        assert_eq!((status, err["code"].as_str()), (StatusCode::BAD_REQUEST, Some("unknown_profile")));
        assert!(!e.ctx.mcp_config_store.contains("o2"), "nothing written on a rejected add");
    })
    .await;
}

#[tokio::test]
async fn patch_disable_enable_rename_and_headers() {
    bounded(async {
        let e = env().await;
        let base = spawn_plain().await;
        let (status, text, _) = e
            .call("POST", "/api/mcp-servers", Some(json!({"name": "k", "url": format!("{base}/keyed"), "headers": {"X-Api-Key": SECRET, "X-Other": "o"}})))
            .await;
        assert_eq!(status, StatusCode::CREATED, "{text}");

        let (status, _, v) = e.call("PATCH", "/api/mcp-servers/k", Some(json!({"disabled": true}))).await;
        assert_eq!((status, v["status"].as_str()), (StatusCode::OK, Some("disabled")));
        assert_eq!(e.file()["mcpServers"]["k"]["disabled"], true);
        assert!(!e.ctx.mcp_registry.read().await.servers.contains_key("k"));

        let (status, _, v) = e.call("PATCH", "/api/mcp-servers/k", Some(json!({"disabled": false}))).await;
        assert_eq!((status, v["status"].as_str()), (StatusCode::OK, Some("connected")));
        assert!(e.file()["mcpServers"]["k"].get("disabled").is_none());

        // Rename only: the connection is kept.
        let before = e.ctx.mcp_registry.read().await.servers["k"].clone();
        let (status, _, v) = e.call("PATCH", "/api/mcp-servers/k", Some(json!({"display_name": "Kay"}))).await;
        assert_eq!((status, v["display_name"].as_str()), (StatusCode::OK, Some("Kay")));
        assert!(Arc::ptr_eq(&before, &e.ctx.mcp_registry.read().await.servers["k"]));

        // Headers are merged (case-insensitive names; null removes); the
        // changed config reconnects with the key still present.
        let (status, text, v) =
            e.call("PATCH", "/api/mcp-servers/k", Some(json!({"headers": {"x-other": null, "X-New": "n"}}))).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert!(!text.contains(SECRET));
        assert_eq!(v["status"], "connected");
        let h = e.file()["mcpServers"]["k"]["headers"].clone();
        assert_eq!(h, json!({"X-Api-Key": SECRET, "X-New": "n"}));

        // URL edit goes through the SSRF guard.
        let (status, _, err) = e.call("PATCH", "/api/mcp-servers/k", Some(json!({"url": "https://10.0.0.1/mcp"}))).await;
        assert_eq!((status, err["code"].as_str()), (StatusCode::BAD_REQUEST, Some("url_not_allowed")));

        // stdio entry: url/headers not editable, display name / disabled are.
        e.ctx
            .mcp_config_store
            .add("local", MCPServerConfig { command: Some("true".into()), disabled: true, ..Default::default() })
            .unwrap();
        let (status, _, err) = e.call("PATCH", "/api/mcp-servers/local", Some(json!({"url": format!("{base}/open")}))).await;
        assert_eq!((status, err["code"].as_str()), (StatusCode::CONFLICT, Some("not_editable")));
        let (status, _, v) = e.call("PATCH", "/api/mcp-servers/local", Some(json!({"display_name": "Local"}))).await;
        assert_eq!((status, v["status"].as_str(), v["display_name"].as_str()), (StatusCode::OK, Some("disabled"), Some("Local")));

        let (status, _, err) = e.call("PATCH", "/api/mcp-servers/ghost", Some(json!({"disabled": true}))).await;
        assert_eq!((status, err["code"].as_str()), (StatusCode::NOT_FOUND, Some("not_found")));
    })
    .await;
}

#[tokio::test]
async fn delete_removes_from_config_and_registry_and_pushes_removed() {
    bounded(async {
        let e = env().await;
        let base = spawn_plain().await;
        let (status, text, _) =
            e.call("POST", "/api/mcp-servers", Some(json!({"name": "open", "url": format!("{base}/open")}))).await;
        assert_eq!(status, StatusCode::CREATED, "{text}");
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let forwarder = super::super::mcp_api::spawn_mcp_event_forwarder(e.ctx.clone(), tx).await;

        let (status, text, _) = e.call("DELETE", "/api/mcp-servers/open", None).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{text}");
        assert!(e.file()["mcpServers"].get("open").is_none());
        {
            let reg = e.ctx.mcp_registry.read().await;
            assert!(!reg.servers.contains_key("open") && reg.server_config("open").is_none());
        }
        assert!(!e.ctx.mcp_oauth.store().has_tokens("open").await);
        loop {
            let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await.expect("event").unwrap();
            let v = serde_json::to_value(&ev).unwrap();
            if v["type"] == "mcp_server_removed" && v["name"] == "open" {
                break;
            }
        }
        forwarder.abort();

        let (status, _, err) = e.call("DELETE", "/api/mcp-servers/open", None).await;
        assert_eq!((status, err["code"].as_str()), (StatusCode::NOT_FOUND, Some("not_found")));
        // Known to the registry but not in mcp_config.json (config.toml [mcp]).
        e.ctx.mcp_registry.write().await.server_configs.insert(
            "toml".into(),
            agentic_loop::mcp_config::model::MCPServerConfig { command: Some("true".into()), ..Default::default() },
        );
        let (status, _, err) = e.call("DELETE", "/api/mcp-servers/toml", None).await;
        assert_eq!((status, err["code"].as_str()), (StatusCode::CONFLICT, Some("not_editable")));
    })
    .await;
}

#[tokio::test]
async fn probe_results() {
    bounded(async {
        let e = env().await;
        let plain = spawn_plain().await;
        let oauth = spawn_oauth(true).await;
        let oauth_no_dcr = spawn_oauth(false).await;
        let probe = |body: Value| e.call("POST", "/api/mcp-servers/probe", Some(body));

        let (status, text, v) = probe(json!({"url": format!("{plain}/open")})).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(v["result"], "no_auth");
        assert_eq!((v["tool_count"].as_u64(), v["tools"].clone()), (Some(1), json!(["open_tool"])));
        assert_eq!((v["suggested_name"].as_str(), v["suggested_display_name"].as_str()), (Some("local"), Some("Local")));

        let (_, _, v) = probe(json!({"url": format!("{oauth}/mcp")})).await;
        assert_eq!(v["result"], "oauth", "{v}");
        assert_eq!(v["issuer"], oauth);
        assert_eq!(v["dcr_supported"], true);
        assert_eq!(v["needs_client_id"], false);
        assert_eq!(v["scopes"], json!(["read", "write"]));

        let (_, _, v) = probe(json!({"url": format!("{oauth_no_dcr}/mcp")})).await;
        assert_eq!((v["result"].as_str(), v["needs_client_id"].as_bool()), (Some("oauth"), Some(true)), "{v}");

        let (_, text, v) = probe(json!({"url": format!("{plain}/keyed")})).await;
        assert_eq!(v["result"], "needs_headers", "{v}");
        let (_, text2, v) = probe(json!({"url": format!("{plain}/keyed"), "headers": {"X-Api-Key": SECRET}})).await;
        assert_eq!(v["result"], "no_auth", "{v}");
        assert!(!text.contains(SECRET) && !text2.contains(SECRET));

        let (_, _, v) = probe(json!({"url": format!("{plain}/html")})).await;
        assert_eq!(v["result"], "not_mcp", "{v}");
        assert!(v["error"].is_string());

        let (_, _, v) = probe(json!({"url": "http://127.0.0.1:1/mcp"})).await;
        assert_eq!(v["result"], "unreachable", "{v}");

        // Nothing was persisted or registered.
        assert!(e.ctx.mcp_config_store.names().is_empty());
        assert!(e.ctx.mcp_registry.read().await.server_configs.is_empty());
    })
    .await;
}

#[tokio::test]
async fn ssrf_guard_on_probe_and_add() {
    bounded(async {
        let e = env().await;
        for url in ["https://10.0.0.1/mcp", "https://169.254.169.254/latest", "http://example.com/mcp"] {
            let (status, _, err) = e.call("POST", "/api/mcp-servers/probe", Some(json!({"url": url}))).await;
            assert_eq!((status, err["code"].as_str()), (StatusCode::BAD_REQUEST, Some("url_not_allowed")), "{url}");
            let (status, _, err) = e.call("POST", "/api/mcp-servers", Some(json!({"name": "x", "url": url}))).await;
            assert_eq!((status, err["code"].as_str()), (StatusCode::BAD_REQUEST, Some("url_not_allowed")), "{url}");
        }
        let (status, _, err) = e.call("POST", "/api/mcp-servers", Some(json!({"name": "x", "url": "ftp://h/"}))).await;
        assert_eq!((status, err["code"].as_str()), (StatusCode::BAD_REQUEST, Some("invalid_url")));
        assert!(e.ctx.mcp_config_store.names().is_empty());
    })
    .await;
}

#[test]
fn env_reference_detection() {
    for s in [
        "${env:HOME}",
        "Bearer ${ENV:KEY}",
        "https://h.example/mcp?k=${Env:X}",
        "https://h.example/%24%7Benv:X%7D",
        "https://h.example/%24%7benv%3AX%7d",
        "%2524%257Benv:X%257D",
        "https://${env:X}@h.example/",
    ] {
        assert!(has_env_reference(s), "{s}");
    }
    for s in ["$env:X", "{env:X}", "https://h.example/mcp?x=%24", "plain", "%ZZ%"] {
        assert!(!has_env_reference(s), "{s}");
    }
}

/// `${env:...}` from the API would be expanded with the server's
/// environment and sent to a caller-chosen host: rejected everywhere.
#[tokio::test]
async fn env_references_from_api_are_rejected() {
    bounded(async {
        let e = env().await;
        let base = spawn_plain().await;
        let open = format!("{base}/open");
        let code = |v: &Value| v["code"].as_str().map(str::to_string);
        let bodies = [
            json!({"name": "a", "url": format!("{base}/open?k=${{env:HOME}}")}),
            json!({"name": "a", "url": format!("{base}/%24%7Benv:HOME%7D")}),
            json!({"name": "a", "url": "https://${env:HOME}@example.com/mcp"}),
            json!({"name": "a", "url": open, "headers": {"X": "${ENV:HOME}"}}),
            json!({"name": "a", "url": open, "headers": {"${env:HOME}": "v"}}),
            json!({"name": "a", "url": open, "display_name": "${env:HOME}"}),
            json!({"name": "a", "url": open, "auth": {"client_id": "${env:HOME}"}}),
            json!({"name": "a", "url": open, "auth": {"client_secret": "${env:HOME}"}}),
            json!({"name": "a", "url": open, "auth": {"scope": "%24%7Benv:HOME%7D"}}),
        ];
        for body in bodies {
            let (status, _, v) = e.call("POST", "/api/mcp-servers", Some(body.clone())).await;
            assert_eq!((status, code(&v).as_deref()), (StatusCode::BAD_REQUEST, Some("env_reference_not_allowed")), "{body}");
        }
        assert!(e.ctx.mcp_config_store.names().is_empty(), "nothing written");

        for body in [
            json!({"url": format!("{base}/open?k=${{env:HOME}}")}),
            json!({"url": open, "headers": {"X": "${env:HOME}"}}),
        ] {
            let (status, _, v) = e.call("POST", "/api/mcp-servers/probe", Some(body.clone())).await;
            assert_eq!((status, code(&v).as_deref()), (StatusCode::BAD_REQUEST, Some("env_reference_not_allowed")), "{body}");
        }

        let (status, text, _) = e.call("POST", "/api/mcp-servers", Some(json!({"name": "o", "url": open}))).await;
        assert_eq!(status, StatusCode::CREATED, "{text}");
        let before = e.file();
        for body in [
            json!({"url": format!("{base}/open?k=${{env:HOME}}")}),
            json!({"headers": {"X": "${env:HOME}"}}),
            json!({"display_name": "${env:HOME}"}),
        ] {
            let (status, _, v) = e.call("PATCH", "/api/mcp-servers/o", Some(body.clone())).await;
            assert_eq!((status, code(&v).as_deref()), (StatusCode::BAD_REQUEST, Some("env_reference_not_allowed")), "{body}");
        }
        assert_eq!(e.file(), before, "config untouched");
    })
    .await;
}

/// Changing the URL origin forgets the stored sign-in (tokens could
/// otherwise go to a new host claiming the old issuer); a path change on
/// the same origin keeps it.
#[tokio::test]
async fn patch_url_origin_change_clears_tokens() {
    bounded(async {
        use agentic_loop::mcp_oauth::store::ClientRegistration;
        let e = env().await;
        let base = spawn_plain().await;
        let other = spawn_plain().await;
        let (status, text, _) =
            e.call("POST", "/api/mcp-servers", Some(json!({"name": "o", "url": format!("{base}/open")}))).await;
        assert_eq!(status, StatusCode::CREATED, "{text}");
        let store = e.ctx.mcp_oauth.store();
        let reg = ClientRegistration { client_id: "c1".into(), source: "dcr".into(), ..Default::default() };
        store.save_registration("o", "https://issuer.example", reg).await.unwrap();
        let has = || async { store.account("o", Some("https://issuer.example")).await.unwrap().is_some() };
        assert!(has().await);

        // Same origin, other path: kept.
        let (status, text, _) = e.call("PATCH", "/api/mcp-servers/o", Some(json!({"url": format!("{base}/open/")}))).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert!(has().await, "same origin keeps the sign-in");

        // Other origin (port): cleared.
        let (status, text, v) = e.call("PATCH", "/api/mcp-servers/o", Some(json!({"url": format!("{other}/open")}))).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert!(!has().await, "new origin clears the sign-in");
        assert_eq!(v["status"], "connected");
    })
    .await;
}

#[test]
fn suggested_names() {
    let none: Vec<String> = Vec::new();
    assert_eq!(suggest_name("https://mcp.notion.com/mcp", &none), "notion");
    assert_eq!(suggest_name("https://api.githubcopilot.com/mcp/", &none), "githubcopilot");
    assert_eq!(suggest_name("https://docs.mcp.cloudflare.com/mcp", &none), "cloudflare");
    assert_eq!(suggest_name("https://mcp.example.co.uk/mcp", &none), "example");
    assert_eq!(suggest_name("https://mcp.vercel.com", &none), "vercel");
    assert_eq!(suggest_name("http://localhost:8080/mcp", &none), "localhost");
    assert_eq!(suggest_name("http://127.0.0.1:8080/mcp", &none), "local");
    assert_eq!(suggest_name("not a url", &none), "server");
    let taken = vec!["notion".to_string(), "notion_2".to_string()];
    assert_eq!(suggest_name("https://mcp.notion.com/mcp", &taken), "notion_3");
    assert_eq!(suggest_display_name("notion_3"), "Notion");
    for n in ["notion", "githubcopilot", "notion_3"] {
        assert!(valid_server_name(n));
    }
}

#[tokio::test]
async fn gallery_parses_and_flags_installed() {
    bounded(async {
        let e = env().await;
        assert_eq!(gallery().len(), 12, "embedded gallery parses");
        // DeepWiki configured (trailing slash, different case): installed.
        e.ctx.mcp_registry.write().await.server_configs.insert(
            "dw".into(),
            agentic_loop::mcp_config::model::MCPServerConfig {
                url: Some("https://MCP.deepwiki.com/mcp/".into()),
                ..Default::default()
            },
        );
        let (status, _, v) = e.call("GET", "/api/mcp-gallery", None).await;
        assert_eq!(status, StatusCode::OK);
        let entries = v.as_array().unwrap();
        assert_eq!(entries.len(), 12);
        for entry in entries {
            for key in ["id", "display_name", "url", "auth", "description", "docs_url"] {
                assert!(entry[key].is_string(), "{key} in {entry}");
            }
            assert!(["none", "oauth", "headers"].contains(&entry["auth"].as_str().unwrap()));
            assert!(entry["url"].as_str().unwrap().starts_with("https://"));
            assert_eq!(entry["installed"], entry["id"] == "deepwiki", "{entry}");
        }
        let gh = entries.iter().find(|x| x["id"] == "github").unwrap();
        assert_eq!(gh["needs_client_id"], true);
        assert!(gh["client_id_hint"].is_string());
    })
    .await;
}
