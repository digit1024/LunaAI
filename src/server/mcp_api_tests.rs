//! Router-level tests of the remote-MCP OAuth endpoints and the WebSocket
//! status push, against a local mock (127.0.0.1, no network).
//!
//! The mock (one origin) is both the protected MCP resource and the
//! authorization server: PRM, AS metadata (public clients, RFC 9207 `iss`),
//! DCR, `/authorize` (302 back with code/state/iss) and `/token`
//! (authorization_code only). PKCE / auth-method details are covered by
//! `agentic-loop/tests/mcp_oauth_flow.rs`.

use super::*;
use crate::server::http::create_http_router;
use axum::body::Body;
use axum::http::{header, HeaderMap, Request};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::Duration;
use tower::ServiceExt;

const KEY: &str = "test-key-0123456789abcdef";
const SERVER: &str = "remote";
const TEST_BOUND: Duration = Duration::from_secs(5);

#[derive(Default)]
struct MockState {
    registrations: Vec<Value>,
    codes: HashSet<String>,
    live_tokens: HashSet<String>,
    counter: u32,
}

#[derive(Clone)]
struct Mock {
    base: String,
    st: Arc<Mutex<MockState>>,
}

async fn spawn_mock() -> Mock {
    use axum::routing::{get, post};
    use axum::Router;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let m = Mock {
        base: format!("http://{}", listener.local_addr().unwrap()),
        st: Default::default(),
    };
    async fn prm(State(m): State<Mock>) -> Json<Value> {
        Json(json!({"resource": format!("{}/mcp", m.base), "authorization_servers": [m.base]}))
    }
    async fn as_md(State(m): State<Mock>) -> Json<Value> {
        Json(json!({
            "issuer": m.base,
            "authorization_endpoint": format!("{}/authorize", m.base),
            "token_endpoint": format!("{}/token", m.base),
            "registration_endpoint": format!("{}/register", m.base),
            "response_types_supported": ["code"],
            "code_challenge_methods_supported": ["S256"],
            "token_endpoint_auth_methods_supported": ["none"],
            "authorization_response_iss_parameter_supported": true,
        }))
    }
    async fn register(State(m): State<Mock>, Json(body): Json<Value>) -> Response {
        let mut st = m.st.lock().unwrap();
        st.registrations.push(body.clone());
        let id = format!("client-{}", st.registrations.len());
        (
            StatusCode::CREATED,
            Json(json!({"client_id": id, "redirect_uris": body["redirect_uris"], "token_endpoint_auth_method": "none"})),
        )
            .into_response()
    }
    async fn authorize(
        State(m): State<Mock>,
        axum::extract::Query(q): axum::extract::Query<HashMap<String, String>>,
    ) -> Response {
        let mut st = m.st.lock().unwrap();
        st.counter += 1;
        let code = format!("CODE{}", st.counter);
        st.codes.insert(code.clone());
        let mut loc = url::Url::parse(&q["redirect_uri"]).unwrap();
        loc.query_pairs_mut()
            .append_pair("code", &code)
            .append_pair("state", &q["state"])
            .append_pair("iss", &m.base);
        (StatusCode::FOUND, [(header::LOCATION, loc.to_string())]).into_response()
    }
    async fn token(State(m): State<Mock>, axum::Form(f): axum::Form<HashMap<String, String>>) -> Response {
        let mut st = m.st.lock().unwrap();
        if f.get("grant_type").map(String::as_str) != Some("authorization_code")
            || !st.codes.remove(f.get("code").map(String::as_str).unwrap_or(""))
        {
            return (StatusCode::BAD_REQUEST, Json(json!({"error": "invalid_grant"}))).into_response();
        }
        st.counter += 1;
        let at = format!("ATOKEN{}", st.counter);
        st.live_tokens.insert(at.clone());
        Json(json!({"access_token": at, "token_type": "Bearer", "expires_in": 3600, "refresh_token": format!("RTOKEN{}", st.counter)}))
            .into_response()
    }
    async fn mcp(State(m): State<Mock>, headers: HeaderMap, Json(msg): Json<Value>) -> Response {
        let live = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .is_some_and(|t| m.st.lock().unwrap().live_tokens.contains(t));
        if !live {
            let challenge = format!("Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp\"", m.base);
            return (StatusCode::UNAUTHORIZED, [(header::WWW_AUTHENTICATE, challenge)]).into_response();
        }
        let Some(id) = msg.get("id").cloned() else {
            return StatusCode::ACCEPTED.into_response();
        };
        let result = match msg["method"].as_str().unwrap_or_default() {
            "server/discover" => json!({"resultType": "complete", "supportedVersions": ["2026-07-28"],
                "capabilities": {"tools": {}}, "ttlMs": 0, "cacheScope": "public"}),
            "tools/list" => json!({"tools": [{"name": "remote_tool", "inputSchema": {"type": "object"}}],
                "resultType": "complete", "cacheScope": "public", "ttlMs": 0}),
            _ => return Json(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "nope"}})).into_response(),
        };
        Json(json!({"jsonrpc": "2.0", "id": id, "result": result})).into_response()
    }
    async fn not_allowed() -> StatusCode {
        StatusCode::METHOD_NOT_ALLOWED
    }
    let app = Router::new()
        .route("/mcp", post(mcp).get(not_allowed).delete(not_allowed))
        .route("/.well-known/oauth-protected-resource/mcp", get(prm))
        .route("/.well-known/oauth-protected-resource", get(prm))
        .route("/.well-known/oauth-authorization-server", get(as_md))
        .route("/register", post(register))
        .route("/authorize", get(authorize))
        .route("/token", post(token))
        .with_state(m.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    m
}

struct Env {
    mock: Mock,
    ctx: Arc<ServerContext>,
    app: axum::Router,
    tokens_path: std::path::PathBuf,
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.tokens_path);
    }
}

async fn env() -> Env {
    use crate::prompts::PromptManager;
    use crate::services::ScheduleService;
    use crate::storage::sqlite_storage_simple::SqliteSettings;
    use crate::storage::Storage;
    use agentic_loop::mcp_oauth::store::FileTokenStore;
    use agentic_loop::mcp_oauth::{McpOAuthService, OAuthServiceConfig};
    use tokio::sync::RwLock;
    use uuid::Uuid;

    let mock = spawn_mock().await;
    let mut config = crate::config::AppConfig::default();
    config.server.api_key = KEY.to_string();
    let config = Arc::new(config);
    let db_path = std::env::temp_dir().join(format!("luna_mcp_api_test_{}.db", Uuid::new_v4()));
    let storage = Arc::new(Storage::new_with_settings(&db_path, SqliteSettings::default()).expect("test db"));
    let _ = std::fs::remove_file(&db_path);
    let tokens_path = std::env::temp_dir().join(format!("luna_mcp_api_test_tokens_{}.json", Uuid::new_v4()));
    let store = FileTokenStore::new(tokens_path.clone());

    let mut reg = MCPServerRegistry::new();
    reg.set_token_store(store.clone());
    let cfg = agentic_loop::mcp_config::MCPConfig {
        servers: [(
            SERVER.to_string(),
            agentic_loop::mcp_config::model::MCPServerConfig {
                url: Some(format!("{}/mcp", mock.base)),
                ..Default::default()
            },
        )]
        .into(),
    };
    reg.initialize_from_config(&cfg).await.unwrap();
    // A stdio server known to the registry (never spawned here).
    reg.server_configs.insert(
        "local".into(),
        agentic_loop::mcp_config::model::MCPServerConfig { command: Some("true".into()), ..Default::default() },
    );
    let registry = Arc::new(RwLock::new(reg));
    let oauth = McpOAuthService::new(
        registry.clone(),
        store,
        OAuthServiceConfig { loopback_port: 33418, ..Default::default() },
    );
    let ctx = Arc::new(ServerContext {
        config: config.clone(),
        server_cfg: Arc::new(config.server.clone()),
        static_token: Uuid::new_v4().to_string(),
        auth_throttle: Arc::new(crate::server::http::AuthThrottle::new(30, 60)),
        prompt_manager: PromptManager { system_prompt: None },
        storage: storage.clone(),
        mcp_registry: registry,
        mcp_oauth: Arc::new(oauth),
        mcp_config_store: Arc::new(crate::config::mcp_store::McpConfigStore::with_config(
            std::env::temp_dir().join(format!("luna_mcp_api_test_cfg_{}.json", Uuid::new_v4())),
            crate::config::MCPConfig::default(),
        )),
        subscriptions: Arc::new(crate::server::conversation_subscriptions::ConversationSubscriptions::new()),
        schedule_service: Arc::new(ScheduleService::new(storage, "local")),
        embedding_provider: None,
        active_agent_runs: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
        client_tools: Default::default(),
    });
    let app = create_http_router(ctx.clone());
    Env { mock, ctx, app, tokens_path }
}

impl Env {
    /// POST `path` with the api key; returns (status, body text, json).
    async fn post(&self, path: &str, body: Value) -> (StatusCode, String, Value) {
        let req = Request::builder()
            .method("POST")
            .uri(path)
            .header("x-api-key", KEY)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = self.app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let json = serde_json::from_str(&text).unwrap_or(Value::Null);
        (status, text, json)
    }

    async fn listed_status(&self) -> String {
        let req = Request::builder().uri("/api/mcp-servers").header("x-api-key", KEY).body(Body::empty()).unwrap();
        let resp = self.app.clone().oneshot(req).await.unwrap();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        v["servers"].as_array().unwrap().iter().find(|s| s["name"] == SERVER).unwrap()["status"]
            .as_str()
            .unwrap()
            .to_string()
    }

    /// Start a sign-in through the API and play the browser; returns the
    /// start response and the callback URL.
    async fn start_and_authorize(&self, kind: &str) -> (Value, String) {
        let (status, _, start) = self.post(&format!("/api/mcp-servers/{SERVER}/oauth/start"), json!({"redirect_kind": kind})).await;
        assert_eq!(status, StatusCode::OK, "{start}");
        let resp = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
            .get(start["authorization_url"].as_str().unwrap())
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::FOUND);
        let loc = resp.headers()[reqwest::header::LOCATION].to_str().unwrap().to_string();
        (start, loc)
    }
}

fn qparam(url: &str, key: &str) -> String {
    url::Url::parse(url).unwrap().query_pairs().find(|(k, _)| k == key).unwrap().1.into_owned()
}

/// Nothing secret in a response body: tokens, codes, state, secrets.
fn assert_no_secrets(body: &str, state: Option<&str>) {
    for needle in ["ATOKEN", "RTOKEN", "CODE", "client_secret", "code_verifier"] {
        assert!(!body.contains(needle), "{needle} leaked: {body}");
    }
    if let Some(state) = state {
        assert!(!body.contains(state), "state leaked: {body}");
    }
}

/// Next event for `SERVER` with `status` (skips intermediate ones).
async fn next_event_with_status(rx: &mut mpsc::Receiver<ServerEvent>, status: &str) -> Value {
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap_or_else(|_| panic!("no {status} event"))
            .expect("forwarder alive");
        let v = serde_json::to_value(&ev).unwrap();
        if v["type"] == "mcp_server_updated" && v["server"]["name"] == SERVER && v["server"]["status"] == status {
            return v;
        }
    }
}

async fn bounded<F: std::future::Future<Output = ()>>(f: F) {
    tokio::time::timeout(TEST_BOUND, f).await.expect("test exceeded its 5s bound");
}

#[tokio::test]
async fn oauth_endpoints_require_api_key() {
    bounded(async {
        let e = env().await;
        for path in [
            "/api/mcp-servers/oauth/complete",
            "/api/mcp-servers/remote/oauth/start",
            "/api/mcp-servers/remote/oauth/cancel",
            "/api/mcp-servers/remote/oauth/disconnect",
            "/api/mcp-servers/remote/restart",
        ] {
            for key in [None, Some("wrong-key-0123456789abcdef")] {
                let mut req = Request::builder().method("POST").uri(path).header(header::CONTENT_TYPE, "application/json");
                if let Some(k) = key {
                    req = req.header("x-api-key", k);
                }
                let resp = e.app.clone().oneshot(req.body(Body::from("{}")).unwrap()).await.unwrap();
                assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{path} {key:?}");
            }
        }
        assert!(e.mock.st.lock().unwrap().registrations.is_empty(), "nothing reached the AS");
    })
    .await;
}

/// start → browser → complete {callback_url} → connected; the WS forwarder
/// pushes authorizing and connected; restart keeps it connected.
#[tokio::test]
async fn start_complete_connects_and_pushes_events() {
    bounded(async {
        let e = env().await;
        let (tx, mut rx) = mpsc::channel(64);
        let forwarder = spawn_mcp_event_forwarder(e.ctx.clone(), tx).await;
        assert_eq!(e.listed_status().await, "needs_auth");

        let (start, callback) = e.start_and_authorize("loopback").await;
        let state = qparam(&callback, "state");
        assert_eq!(start["redirect_uri"], "http://127.0.0.1:33418/callback");
        assert_eq!(start["issuer"], e.mock.base);
        assert!(start["flow_id"].as_str().is_some_and(|f| f.len() == 32));
        assert!(start["expires_at"].as_u64().unwrap() > 0);
        assert_eq!(e.listed_status().await, "authorizing");
        next_event_with_status(&mut rx, "authorizing").await;

        let (status, text, info) = e.post("/api/mcp-servers/oauth/complete", json!({"callback_url": callback})).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(info["name"], SERVER);
        assert_eq!(info["status"], "connected");
        assert_eq!(info["auth"], "oauth");
        assert_eq!(info["tools"], json!(["remote_tool"]));
        assert_no_secrets(&text, Some(&state));
        let ev = next_event_with_status(&mut rx, "connected").await;
        assert_eq!(ev["server"]["tool_count"], 1);
        assert_no_secrets(&ev.to_string(), Some(&state));

        // Replaying the callback: unknown state (single use).
        let (status, text, err) = e.post("/api/mcp-servers/oauth/complete", json!({"callback_url": callback})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
        assert_eq!(err["code"], "unknown_state");
        assert_no_secrets(&text, Some(&state));

        let (status, text, info) = e.post(&format!("/api/mcp-servers/{SERVER}/restart"), json!({})).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(info["status"], "connected");
        forwarder.abort();
    })
    .await;
}

/// `{state, error: access_denied}` → 400 denied, status back to needs_auth.
#[tokio::test]
async fn denied_callback_is_400_and_restores_status() {
    bounded(async {
        let e = env().await;
        let (start, callback) = e.start_and_authorize("paste").await;
        assert_eq!(start["redirect_uri"], "http://127.0.0.1:33418/callback", "paste uses the loopback URI");
        let state = qparam(&callback, "state");
        let (status, text, err) = e
            .post("/api/mcp-servers/oauth/complete", json!({"state": state, "error": "access_denied", "error_description": "user said no"}))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
        assert_eq!(err["code"], "denied");
        assert!(err["error"].as_str().unwrap().contains("access_denied"));
        assert_eq!(e.listed_status().await, "needs_auth");
        assert_no_secrets(&text, Some(&state));
    })
    .await;
}

#[tokio::test]
async fn cancel_and_disconnect() {
    bounded(async {
        let e = env().await;
        let (_, callback) = e.start_and_authorize("loopback").await;
        let (status, _, info) = e.post(&format!("/api/mcp-servers/{SERVER}/oauth/cancel"), json!({})).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(info["status"], "needs_auth");
        let (status, _, err) = e.post("/api/mcp-servers/oauth/complete", json!({"callback_url": callback})).await;
        assert_eq!((status, err["code"].as_str()), (StatusCode::BAD_REQUEST, Some("unknown_state")));

        // Sign in with {state, code, iss}, then disconnect.
        let (_, callback) = e.start_and_authorize("loopback").await;
        let body = json!({"state": qparam(&callback, "state"), "code": qparam(&callback, "code"), "iss": qparam(&callback, "iss")});
        let (status, text, info) = e.post("/api/mcp-servers/oauth/complete", body).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(info["status"], "connected");
        assert!(e.ctx.mcp_oauth.store().has_tokens(SERVER).await);
        let (status, text, info) = e.post(&format!("/api/mcp-servers/{SERVER}/oauth/disconnect"), json!({})).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(info["status"], "needs_auth");
        assert!(info["tools"].as_array().unwrap().is_empty());
        assert!(!e.ctx.mcp_oauth.store().has_tokens(SERVER).await);
        // A server waiting for sign-in can't be "restarted".
        let (status, _, err) = e.post(&format!("/api/mcp-servers/{SERVER}/restart"), json!({})).await;
        assert_eq!((status, err["code"].as_str()), (StatusCode::CONFLICT, Some("needs_auth")));
    })
    .await;
}

/// `app` returns the luna:// redirect; one DCR covers both URIs and is
/// reused by the next (loopback) sign-in.
#[tokio::test]
async fn app_redirect_kind_and_single_registration() {
    bounded(async {
        let e = env().await;
        let (start, callback) = e.start_and_authorize("app").await;
        assert_eq!(start["redirect_uri"], "luna://oauth/callback");
        assert!(callback.starts_with("luna://oauth/callback?"));
        let (status, text, _) = e.post("/api/mcp-servers/oauth/complete", json!({"callback_url": callback})).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        e.start_and_authorize("loopback").await;
        let st = e.mock.st.lock().unwrap();
        assert_eq!(st.registrations.len(), 1, "one registration across redirect kinds");
        assert_eq!(st.registrations[0]["redirect_uris"], json!(["http://127.0.0.1:33418/callback", "luna://oauth/callback"]));
    })
    .await;
}

#[tokio::test]
async fn error_status_codes() {
    bounded(async {
        let e = env().await;
        let (status, _, err) = e.post("/api/mcp-servers/nope/oauth/start", json!({"redirect_kind": "loopback"})).await;
        assert_eq!((status, err["code"].as_str()), (StatusCode::NOT_FOUND, Some("unknown_server")));
        let (status, _, err) = e.post("/api/mcp-servers/local/oauth/start", json!({})).await;
        assert_eq!((status, err["code"].as_str()), (StatusCode::CONFLICT, Some("not_remote")));
        let (status, _, err) = e.post("/api/mcp-servers/oauth/complete", json!({"state": "forged", "code": "x"})).await;
        assert_eq!((status, err["code"].as_str()), (StatusCode::BAD_REQUEST, Some("unknown_state")));
        let (status, _, err) = e.post("/api/mcp-servers/oauth/complete", json!({"code": "x"})).await;
        assert_eq!((status, err["code"].as_str()), (StatusCode::BAD_REQUEST, Some("missing_state")));
        let (status, _, err) = e.post("/api/mcp-servers/oauth/complete", json!({"callback_url": "not a url"})).await;
        assert_eq!((status, err["code"].as_str()), (StatusCode::BAD_REQUEST, Some("invalid_callback")));
        let (status, _, err) = e.post("/api/mcp-servers/nope/oauth/cancel", json!({})).await;
        assert_eq!((status, err["code"].as_str()), (StatusCode::NOT_FOUND, Some("unknown_server")));
        let (status, _, err) = e.post("/api/mcp-servers/nope/oauth/disconnect", json!({})).await;
        assert_eq!((status, err["code"].as_str()), (StatusCode::NOT_FOUND, Some("unknown_server")));
        let (status, _, err) = e.post("/api/mcp-servers/nope/restart", json!({})).await;
        assert_eq!((status, err["code"].as_str()), (StatusCode::NOT_FOUND, Some("unknown_server")));
        let (status, _, err) = e.post("/api/mcp-servers/remote/oauth/start", json!({"redirect_kind": "carrier_pigeon"})).await;
        assert!(status.is_client_error(), "{status} {err}");
    })
    .await;
}

/// A server removed from the config is pushed as `mcp_server_removed`.
#[tokio::test]
async fn removed_server_is_pushed() {
    bounded(async {
        let e = env().await;
        let (tx, mut rx) = mpsc::channel(64);
        let forwarder = spawn_mcp_event_forwarder(e.ctx.clone(), tx).await;
        e.ctx.mcp_registry.write().await.initialize_from_config(&agentic_loop::mcp_config::MCPConfig::new()).await.unwrap();
        loop {
            let ev = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await.expect("event").unwrap();
            let v = serde_json::to_value(&ev).unwrap();
            if v["type"] == "mcp_server_removed" && v["name"] == SERVER {
                break;
            }
        }
        forwarder.abort();
    })
    .await;
}

/// Restart recovers an orphaned `authorizing` (no sign-in pending).
#[tokio::test]
async fn restart_recovers_orphaned_authorizing() {
    bounded(async {
        let e = env().await;
        e.ctx.mcp_registry.write().await.set_auth_state(SERVER, agentic_loop::mcp_servers_registry::model::AuthState::Authorizing);
        assert_eq!(e.listed_status().await, "authorizing");
        let (status, _, err) = e.post(&format!("/api/mcp-servers/{SERVER}/restart"), json!({})).await;
        // No tokens: reset to needs_auth (sign in again).
        assert_eq!((status, err["code"].as_str()), (StatusCode::CONFLICT, Some("needs_auth")));
        assert_eq!(e.listed_status().await, "needs_auth");
    })
    .await;
}
