//! OAuth sign-in for remote MCP servers against a local mock (no network).
//!
//! One axum app on 127.0.0.1 plays both roles (same origin):
//! - protected MCP resource `POST /mcp` (Streamable HTTP, 2026-07-28
//!   dialect): 401 + `WWW-Authenticate: Bearer resource_metadata=...`
//!   unless the request carries a live bearer token;
//! - RFC 9728 protected resource metadata, RFC 8414 AS metadata, RFC 7591
//!   registration, `/authorize` (302 back to the redirect URI with
//!   `code`, `state`, `iss`) and `/token` (authorization_code with PKCE S256
//!   check, refresh_token).
//!
//! The browser step is a direct GET of the authorization URL (no redirect
//! following); the `Location` header is the callback URL.

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agentic_loop::mcp_config::MCPConfig;
use agentic_loop::mcp_config::model::{MCPServerConfig, McpAuthSettings};
use agentic_loop::mcp_oauth::store::FileTokenStore;
use agentic_loop::mcp_oauth::{McpOAuthService, OAuthFlowError, OAuthServiceConfig, RedirectKind};
use agentic_loop::mcp_servers_registry::MCPServerRegistry;
use agentic_loop::mcp_servers_registry::model::{AuthState, ServerStatus};
use axum::{
    Form, Json, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use tokio::sync::RwLock;

const SERVER: &str = "remote";
/// Per-test bound (each test must finish well under it).
const TEST_BOUND: Duration = Duration::from_secs(5);

#[derive(Default)]
struct AsState {
    /// code -> (code_challenge, client_id, redirect_uri)
    codes: HashMap<String, (String, String, String)>,
    live_tokens: HashSet<String>,
    refresh_tokens: HashSet<String>,
    /// DCR request bodies.
    registrations: Vec<Value>,
    /// client_id -> (secret, registered token_endpoint_auth_method, redirect_uris).
    clients: HashMap<String, (Option<String>, String, Vec<String>)>,
    /// Per token request: (grant_type, had Basic auth header, form client_secret present).
    token_requests: Vec<(String, bool, bool)>,
    /// Bearer tokens seen on MCP requests (`tools/list`).
    list_bearers: Vec<String>,
    counter: u32,
}

#[derive(Clone)]
struct Mock {
    base: String,
    /// `token_endpoint_auth_methods_supported` (None = omitted).
    auth_methods: Option<Vec<&'static str>>,
    /// DCR answers with this method instead of the requested one.
    dcr_method_override: Option<&'static str>,
    /// DCR refuses non-http(s) redirect URIs (`invalid_redirect_uri`).
    reject_custom_scheme: bool,
    /// Delay before answering a refresh (to overlap concurrent refreshes).
    refresh_delay_ms: Arc<std::sync::atomic::AtomicU64>,
    /// Delay before answering an authorization_code exchange.
    code_delay_ms: Arc<std::sync::atomic::AtomicU64>,
    /// Refresh requests get `invalid_grant`.
    reject_refresh: Arc<std::sync::atomic::AtomicBool>,
    /// Overrides the advertised `authorization_endpoint`.
    authorization_endpoint: Arc<Mutex<Option<String>>>,
    st: Arc<Mutex<AsState>>,
}

impl Mock {
    fn issue_tokens(&self, st: &mut AsState) -> Value {
        st.counter += 1;
        let at = format!("AT-{}", st.counter);
        let rt = format!("RT-{}", st.counter);
        st.live_tokens.insert(at.clone());
        st.refresh_tokens.insert(rt.clone());
        json!({"access_token": at, "token_type": "Bearer", "expires_in": 3600, "refresh_token": rt})
    }
    fn challenge(&self) -> Response {
        (
            StatusCode::UNAUTHORIZED,
            [(
                header::WWW_AUTHENTICATE,
                format!("Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp\"", self.base),
            )],
        )
            .into_response()
    }
}

async fn prm(State(m): State<Mock>) -> Json<Value> {
    Json(json!({"resource": format!("{}/mcp", m.base), "authorization_servers": [m.base]}))
}

async fn as_metadata(State(m): State<Mock>) -> Json<Value> {
    let mut md = json!({
        "issuer": m.base,
        "authorization_endpoint": m
            .authorization_endpoint
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| format!("{}/authorize", m.base)),
        "token_endpoint": format!("{}/token", m.base),
        "registration_endpoint": format!("{}/register", m.base),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "authorization_response_iss_parameter_supported": true,
    });
    if let Some(methods) = &m.auth_methods {
        md["token_endpoint_auth_methods_supported"] = json!(methods);
    }
    Json(md)
}

async fn register(State(m): State<Mock>, Json(body): Json<Value>) -> Response {
    let mut st = m.st.lock().unwrap();
    st.registrations.push(body.clone());
    let redirects: Vec<String> = body["redirect_uris"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    if m.reject_custom_scheme && redirects.iter().any(|u| !u.starts_with("http")) {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": "invalid_redirect_uri"}))).into_response();
    }
    let n = st.registrations.len();
    let client_id = format!("client-{n}");
    let method = m
        .dcr_method_override
        .map(str::to_string)
        .unwrap_or_else(|| body["token_endpoint_auth_method"].as_str().unwrap_or("none").to_string());
    let secret = (method != "none").then(|| format!("secret-{n}"));
    st.clients.insert(client_id.clone(), (secret.clone(), method.clone(), redirects));
    let mut resp = json!({
        "client_id": client_id,
        "redirect_uris": body["redirect_uris"],
        "token_endpoint_auth_method": method,
    });
    if let Some(s) = secret {
        resp["client_secret"] = json!(s);
    }
    (StatusCode::CREATED, Json(resp)).into_response()
}

async fn authorize(State(m): State<Mock>, Query(q): Query<HashMap<String, String>>) -> Response {
    assert_eq!(q.get("response_type").map(String::as_str), Some("code"));
    assert_eq!(q.get("code_challenge_method").map(String::as_str), Some("S256"));
    assert_eq!(q.get("resource").cloned(), Some(format!("{}/mcp", m.base)), "RFC 8707 resource");
    let mut st = m.st.lock().unwrap();
    st.counter += 1;
    let code = format!("code-{}", st.counter);
    let redirect = q["redirect_uri"].clone();
    // Only registered redirect URIs (exact match).
    if !st.clients.get(&q["client_id"]).is_some_and(|c| c.2.contains(&redirect)) {
        return (StatusCode::BAD_REQUEST, "unregistered redirect_uri").into_response();
    }
    st.codes.insert(code.clone(), (q["code_challenge"].clone(), q["client_id"].clone(), redirect.clone()));
    let mut loc = url::Url::parse(&redirect).unwrap();
    loc.query_pairs_mut()
        .append_pair("code", &code)
        .append_pair("state", &q["state"])
        .append_pair("iss", &m.base);
    (StatusCode::FOUND, [(header::LOCATION, loc.to_string())]).into_response()
}

fn basic_client(headers: &HeaderMap) -> Option<(String, String)> {
    use base64_decode::decode;
    let v = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let raw = decode(v.strip_prefix("Basic ")?)?;
    let (id, secret) = raw.split_once(':')?;
    let unescape = |s: &str| url::form_urlencoded::parse(format!("x={s}").as_bytes()).next().unwrap().1.into_owned();
    Some((unescape(id), unescape(secret)))
}

/// Tiny base64 decoder (standard alphabet) so the test needs no extra crate.
mod base64_decode {
    pub fn decode(s: &str) -> Option<String> {
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut bits = 0u32;
        let mut n = 0;
        let mut out = Vec::new();
        for c in s.bytes().filter(|&c| c != b'=') {
            let v = alphabet.iter().position(|&a| a == c)? as u32;
            bits = (bits << 6) | v;
            n += 6;
            if n >= 8 {
                n -= 8;
                out.push((bits >> n) as u8);
                bits &= (1 << n) - 1;
            }
        }
        String::from_utf8(out).ok()
    }
}

fn oauth_error(error: &str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"error": error}))).into_response()
}

async fn token(State(m): State<Mock>, headers: HeaderMap, Form(f): Form<HashMap<String, String>>) -> Response {
    let grant = f.get("grant_type").cloned().unwrap_or_default();
    let delay = m.refresh_delay_ms.load(std::sync::atomic::Ordering::SeqCst);
    if grant == "refresh_token" && delay > 0 {
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
    let delay = m.code_delay_ms.load(std::sync::atomic::Ordering::SeqCst);
    if grant == "authorization_code" && delay > 0 {
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
    let basic = basic_client(&headers);
    let mut st = m.st.lock().unwrap();
    st.token_requests.push((grant.clone(), basic.is_some(), f.contains_key("client_secret")));
    // Client authentication as registered.
    let client_id = basic.as_ref().map(|b| b.0.clone()).or_else(|| f.get("client_id").cloned()).unwrap_or_default();
    let presented = basic.as_ref().map(|b| b.1.clone()).or_else(|| f.get("client_secret").cloned());
    // Client authentication exactly as registered (method and secret).
    let used = match (&basic, f.contains_key("client_secret")) {
        (Some(_), _) => "client_secret_basic",
        (None, true) => "client_secret_post",
        (None, false) => "none",
    };
    match st.clients.get(&client_id) {
        None => return oauth_error("invalid_client"),
        Some((expected, method, _)) if *expected != presented || method != used => return oauth_error("invalid_client"),
        _ => {}
    }
    assert_eq!(f.get("resource").cloned(), Some(format!("{}/mcp", m.base)), "RFC 8707 resource on {grant}");
    match grant.as_str() {
        "authorization_code" => {
            let Some((challenge, cid, redirect)) = st.codes.remove(f.get("code").map(String::as_str).unwrap_or("")) else {
                return oauth_error("invalid_grant");
            };
            let verifier = oauth2::PkceCodeVerifier::new(f.get("code_verifier").cloned().unwrap_or_default());
            let expected = oauth2::PkceCodeChallenge::from_code_verifier_sha256(&verifier);
            if expected.as_str() != challenge || cid != client_id || f.get("redirect_uri") != Some(&redirect) {
                return oauth_error("invalid_grant");
            }
            let body = m.issue_tokens(&mut st);
            Json(body).into_response()
        }
        "refresh_token" => {
            let rt = f.get("refresh_token").cloned().unwrap_or_default();
            if m.reject_refresh.load(std::sync::atomic::Ordering::SeqCst) || !st.refresh_tokens.remove(&rt) {
                return oauth_error("invalid_grant");
            }
            let body = m.issue_tokens(&mut st);
            Json(body).into_response()
        }
        _ => oauth_error("unsupported_grant_type"),
    }
}

async fn mcp(State(m): State<Mock>, headers: HeaderMap, Json(msg): Json<Value>) -> Response {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::to_string);
    let live = bearer.as_ref().is_some_and(|b| m.st.lock().unwrap().live_tokens.contains(b));
    if !live {
        return m.challenge();
    }
    let Some(id) = msg.get("id").cloned() else {
        return StatusCode::ACCEPTED.into_response();
    };
    let result = match msg["method"].as_str().unwrap_or_default() {
        "server/discover" => json!({
            "resultType": "complete", "supportedVersions": ["2026-07-28"],
            "capabilities": {"tools": {}}, "ttlMs": 0, "cacheScope": "public"
        }),
        "tools/list" => {
            m.st.lock().unwrap().list_bearers.push(bearer.unwrap_or_default());
            json!({"tools": [{"name": "secret_tool", "description": "d", "inputSchema": {"type": "object"}}],
                   "resultType": "complete", "cacheScope": "public", "ttlMs": 0})
        }
        "tools/call" => json!({"content": [{"type": "text", "text": "ok"}], "isError": false, "resultType": "complete"}),
        _ => return Json(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "nope"}})).into_response(),
    };
    Json(json!({"jsonrpc": "2.0", "id": id, "result": result})).into_response()
}

async fn not_allowed() -> StatusCode {
    StatusCode::METHOD_NOT_ALLOWED
}

async fn spawn(
    auth_methods: Option<Vec<&'static str>>,
    dcr_method_override: Option<&'static str>,
    reject_custom_scheme: bool,
) -> Mock {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let m = Mock {
        base: format!("http://{addr}"),
        auth_methods,
        dcr_method_override,
        reject_custom_scheme,
        refresh_delay_ms: Default::default(),
        code_delay_ms: Default::default(),
        reject_refresh: Default::default(),
        authorization_endpoint: Default::default(),
        st: Default::default(),
    };
    let app = Router::new()
        .route("/mcp", post(mcp).get(not_allowed).delete(not_allowed))
        .route("/.well-known/oauth-protected-resource/mcp", get(prm))
        .route("/.well-known/oauth-protected-resource", get(prm))
        .route("/.well-known/oauth-authorization-server", get(as_metadata))
        .route("/register", post(register))
        .route("/authorize", get(authorize))
        .route("/token", post(token))
        .with_state(m.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    m
}

struct Env {
    mock: Mock,
    /// `auth` block of the server's config (None = discovered OAuth).
    auth: Option<McpAuthSettings>,
    registry: Arc<RwLock<MCPServerRegistry>>,
    store: FileTokenStore,
    svc: McpOAuthService,
    _dir: tempfile::TempDir,
}

impl Env {
    fn config(&self) -> MCPConfig {
        let cfg = MCPServerConfig {
            url: Some(format!("{}/mcp", self.mock.base)),
            auth: self.auth.clone(),
            ..Default::default()
        };
        MCPConfig { servers: [(SERVER.to_string(), cfg)].into() }
    }

    async fn status(&self) -> ServerStatus {
        let reg = self.registry.read().await;
        reg.get_all_server_names_and_statuses()
            .await
            .unwrap()
            .into_iter()
            .find(|s| s.server_name == SERVER)
            .expect("server listed")
            .server_status
    }

    /// Start a flow and play the browser: GET the authorization URL, return
    /// the callback URL from `Location`.
    async fn authorize(&self) -> String {
        self.authorize_with(RedirectKind::Loopback).await
    }

    async fn authorize_with(&self, kind: RedirectKind) -> String {
        let started = self.svc.start_flow(SERVER, kind).await.expect("start_flow");
        assert_eq!(qparam(&started.authorization_url, "redirect_uri"), started.redirect_uri);
        assert_eq!(self.status().await, ServerStatus::Authorizing);
        let resp = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
            .get(&started.authorization_url)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::FOUND);
        let loc = resp.headers()[reqwest::header::LOCATION].to_str().unwrap().to_string();
        assert!(loc.starts_with(&started.redirect_uri), "{loc}");
        loc
    }
}

async fn env_with(auth_methods: Option<Vec<&'static str>>, ttl: Duration) -> Env {
    env_full(auth_methods, None, ttl).await
}

async fn env_full(auth_methods: Option<Vec<&'static str>>, dcr_override: Option<&'static str>, ttl: Duration) -> Env {
    build_env(spawn(auth_methods, dcr_override, false).await, None, ttl).await
}

async fn build_env(mock: Mock, auth: Option<McpAuthSettings>, ttl: Duration) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let store = FileTokenStore::new(dir.path().join("mcp_tokens.json"));
    let mut reg = MCPServerRegistry::new();
    reg.set_token_store(store.clone());
    let registry = Arc::new(RwLock::new(reg));
    let svc = McpOAuthService::new(
        registry.clone(),
        store.clone(),
        OAuthServiceConfig {
            loopback_port: 33418,
            flow_ttl: ttl,
            client_name: "Luna test".into(),
            ..Default::default()
        },
    );
    let env = Env { mock, auth, registry, store, svc, _dir: dir };
    let cfg = env.config();
    env.registry.write().await.initialize_from_config(&cfg).await.unwrap();
    env
}

async fn env() -> Env {
    env_with(Some(vec!["none", "client_secret_basic"]), Duration::from_secs(60)).await
}

fn qparam(url: &str, key: &str) -> String {
    url::Url::parse(url).unwrap().query_pairs().find(|(k, _)| k == key).unwrap().1.into_owned()
}

async fn bounded<F: std::future::Future<Output = ()>>(f: F) {
    tokio::time::timeout(TEST_BOUND, f).await.expect("test exceeded its 5s bound");
}

/// 401 without a token: NeedsAuth with the challenge; then discovery → DCR
/// → authorize → complete_flow → tokens stored → tools/list with Bearer.
#[tokio::test]
async fn full_sign_in_flow_public_client() {
    bounded(async {
        let e = env().await;
        // No token: NeedsAuth (not failed), challenge kept for discovery.
        assert_eq!(e.status().await, ServerStatus::NeedsAuth);
        let state = e.registry.read().await.auth_state(SERVER).unwrap();
        assert!(state.challenge().unwrap().contains("resource_metadata="), "{state:?}");
        assert!(e.registry.read().await.failed_servers.is_empty());

        let callback = e.authorize().await;
        {
            let st = e.mock.st.lock().unwrap();
            assert_eq!(st.registrations.len(), 1);
            let r = &st.registrations[0];
            assert_eq!(r["redirect_uris"], json!([e.svc.redirect_uri(), agentic_loop::mcp_oauth::APP_REDIRECT_URI]), "one registration for all redirect kinds");
            assert_eq!(r["grant_types"], json!(["authorization_code", "refresh_token"]));
            assert_eq!(r["response_types"], json!(["code"]));
            assert_eq!(r["token_endpoint_auth_method"], "none", "public client preferred");
        }

        let done = e.svc.complete_from_callback_url(&callback).await.expect("complete");
        assert_eq!(done.server, SERVER);
        assert_eq!(done.issuer, e.mock.base);
        assert_eq!(done.tool_count, 1);

        // Tokens stored under (server, issuer).
        let rec = e.store.account(SERVER, None).await.unwrap().unwrap();
        assert!(rec.has_tokens());
        assert_eq!(e.store.active_issuer(SERVER).await.unwrap().as_deref(), Some(e.mock.base.as_str()));
        assert_eq!(rec.registrations[0].source, "dcr");

        // Connected; tools listed with the issued bearer token.
        assert_eq!(e.status().await, ServerStatus::Connected);
        assert!(e.registry.read().await.auth_state(SERVER).is_none());
        assert_eq!(e.mock.st.lock().unwrap().list_bearers.last().map(String::as_str), Some("AT-2"));
        let tools = e.registry.read().await.tools_by_server();
        assert!(tools.iter().any(|(s, t)| s == SERVER && t.iter().any(|t| t.name == "secret_tool")));
        // Token request authenticated as a public client (no secret).
        let st = e.mock.st.lock().unwrap();
        assert_eq!(st.token_requests[0], ("authorization_code".into(), false, false));
    })
    .await;
}

/// AS supports only client_secret_post: DCR registers it, keeps the
/// secret, and the token request sends it in the form body (no Basic).
#[tokio::test]
async fn client_secret_post_only_authorization_server() {
    bounded(async {
        let e = env_with(Some(vec!["client_secret_post"]), Duration::from_secs(60)).await;
        let callback = e.authorize().await;
        assert_eq!(e.mock.st.lock().unwrap().registrations[0]["token_endpoint_auth_method"], "client_secret_post");
        e.svc.complete_from_callback_url(&callback).await.expect("complete");
        let rec = e.store.account(SERVER, None).await.unwrap().unwrap();
        assert_eq!(rec.registrations[0].client_secret.as_deref(), Some("secret-1"));
        assert_eq!(rec.registrations[0].token_endpoint_auth_method.as_deref(), Some("client_secret_post"));
        assert_eq!(e.mock.st.lock().unwrap().token_requests[0], ("authorization_code".into(), false, true));
        assert_eq!(e.status().await, ServerStatus::Connected);
    })
    .await;
}

/// Basic-capable AS without `none`: client_secret_basic.
#[tokio::test]
async fn client_secret_basic_when_public_clients_unsupported() {
    bounded(async {
        let e = env_with(Some(vec!["client_secret_basic", "client_secret_post"]), Duration::from_secs(60)).await;
        let callback = e.authorize().await;
        assert_eq!(e.mock.st.lock().unwrap().registrations[0]["token_endpoint_auth_method"], "client_secret_basic");
        e.svc.complete_from_callback_url(&callback).await.expect("complete");
        assert_eq!(e.mock.st.lock().unwrap().token_requests[0], ("authorization_code".into(), true, false));
    })
    .await;
}

/// The AS advertises basic and post but the registration response settles
/// on client_secret_post: the code exchange and the later refresh both use
/// the agreed method (rmcp alone would pick Basic here).
#[tokio::test]
async fn agreed_auth_method_from_registration_is_used_for_exchange_and_refresh() {
    bounded(async {
        let e = env_full(
            Some(vec!["client_secret_basic", "client_secret_post"]),
            Some("client_secret_post"),
            Duration::from_secs(60),
        )
        .await;
        let callback = e.authorize().await;
        e.svc.complete_from_callback_url(&callback).await.expect("complete");
        expire_stored_token(&e).await;
        let mut reg = MCPServerRegistry::new();
        reg.set_token_store(e.store.clone());
        reg.initialize_from_config(&e.config()).await.unwrap();
        assert!(reg.servers.contains_key(SERVER), "{:?} {:?}", reg.failed_servers, reg.auth_states);
        let st = e.mock.st.lock().unwrap();
        assert_eq!(
            st.token_requests,
            vec![("authorization_code".into(), false, true), ("refresh_token".into(), false, true)]
        );
    })
    .await;
}

#[tokio::test]
async fn state_is_single_use() {
    bounded(async {
        let e = env().await;
        let callback = e.authorize().await;
        e.svc.complete_from_callback_url(&callback).await.expect("first use");
        let again = e.svc.complete_from_callback_url(&callback).await;
        assert!(matches!(again, Err(OAuthFlowError::UnknownState)), "{again:?}");
        // A made-up state is unknown too.
        let forged = e.svc.complete_flow("not-a-state", "code", None).await;
        assert!(matches!(forged, Err(OAuthFlowError::UnknownState)), "{forged:?}");
    })
    .await;
}

#[tokio::test]
async fn expired_state_is_rejected_and_status_restored() {
    bounded(async {
        let e = env_with(Some(vec!["none"]), Duration::ZERO).await;
        let callback = e.authorize().await;
        let r = e.svc.complete_from_callback_url(&callback).await;
        assert!(matches!(r, Err(OAuthFlowError::Expired)), "{r:?}");
        assert_eq!(e.status().await, ServerStatus::NeedsAuth);
        assert!(!e.store.has_tokens(SERVER).await);
        // Expired state is gone.
        let r = e.svc.complete_from_callback_url(&callback).await;
        assert!(matches!(r, Err(OAuthFlowError::UnknownState)), "{r:?}");
    })
    .await;
}

/// A callback with the wrong `iss` is rejected without consuming the flow;
/// the genuine callback still completes.
#[tokio::test]
async fn issuer_mismatch_is_rejected() {
    bounded(async {
        let e = env().await;
        let callback = e.authorize().await;
        let (state, code) = (qparam(&callback, "state"), qparam(&callback, "code"));
        let r = e.svc.complete_flow(&state, &code, Some("http://evil.example")).await;
        assert!(matches!(r, Err(OAuthFlowError::IssuerMismatch)), "{r:?}");
        // The AS advertises RFC 9207 support, so a missing `iss` is refused too.
        let r = e.svc.complete_flow(&state, &code, None).await;
        assert!(matches!(r, Err(OAuthFlowError::IssuerMismatch)), "{r:?}");
        assert!(!e.store.has_tokens(SERVER).await);
        assert_eq!(e.status().await, ServerStatus::Authorizing);
        e.svc.complete_flow(&state, &code, Some(&e.mock.base)).await.expect("genuine callback");
        assert_eq!(e.status().await, ServerStatus::Connected);
    })
    .await;
}

/// Expired access token + valid refresh token: the connection refreshes
/// transparently on (re)connect and stores the new tokens.
#[tokio::test]
async fn expired_access_token_is_refreshed_transparently() {
    bounded(async {
        let e = env().await;
        let callback = e.authorize().await;
        e.svc.complete_from_callback_url(&callback).await.unwrap();
        expire_stored_token(&e).await;

        // Fresh registry (as after a restart) with the same token file.
        let mut reg = MCPServerRegistry::new();
        reg.set_token_store(e.store.clone());
        reg.initialize_from_config(&e.config()).await.unwrap();
        assert!(reg.servers.contains_key(SERVER), "failed: {:?} auth: {:?}", reg.failed_servers, reg.auth_states);
        let new_at = {
            let st = e.mock.st.lock().unwrap();
            assert!(st.token_requests.iter().any(|(g, ..)| g == "refresh_token"), "{:?}", st.token_requests);
            st.list_bearers.last().cloned().unwrap()
        };
        let rec = e.store.account(SERVER, None).await.unwrap().unwrap();
        use oauth2::TokenResponse;
        let stored = rec.credentials.unwrap().token_response.unwrap().access_token().secret().clone();
        assert_eq!(stored, new_at, "refreshed token is persisted and used");
        assert_ne!(stored, "AT-2");
    })
    .await;
}

/// Expired token and the AS rejects the refresh: AuthExpired (not failed,
/// not retried).
#[tokio::test]
async fn rejected_refresh_marks_auth_expired() {
    bounded(async {
        let e = env().await;
        let callback = e.authorize().await;
        e.svc.complete_from_callback_url(&callback).await.unwrap();
        expire_stored_token(&e).await;
        e.mock.reject_refresh.store(true, std::sync::atomic::Ordering::SeqCst);

        let mut reg = MCPServerRegistry::new();
        reg.set_token_store(e.store.clone());
        let cfg = e.config();
        reg.initialize_from_config(&cfg).await.unwrap();
        assert!(!reg.servers.contains_key(SERVER));
        assert!(matches!(reg.auth_state(SERVER), Some(AuthState::AuthExpired { .. })), "{:?}", reg.auth_states);
        assert!(reg.failed_servers.is_empty());
        assert!(reg.retryable_failed(&cfg).is_empty());
    })
    .await;
}

/// Disconnect drops tokens (keeps the registration) and the connection;
/// the next sign-in reuses the registration (DCR called once overall).
#[tokio::test]
async fn disconnect_clears_tokens_and_dcr_runs_once() {
    bounded(async {
        let e = env().await;
        let callback = e.authorize().await;
        e.svc.complete_from_callback_url(&callback).await.unwrap();
        assert!(e.store.has_tokens(SERVER).await);

        e.svc.disconnect(SERVER).await.unwrap();
        assert!(!e.store.has_tokens(SERVER).await);
        assert!(!e.registry.read().await.servers.contains_key(SERVER));
        assert_eq!(e.status().await, ServerStatus::NeedsAuth);
        let rec = e.store.account(SERVER, None).await.unwrap().unwrap();
        assert_eq!(rec.registrations.len(), 1, "registration kept");

        // Second sign-in: no new DCR.
        let callback = e.authorize().await;
        e.svc.complete_from_callback_url(&callback).await.unwrap();
        assert_eq!(e.mock.st.lock().unwrap().registrations.len(), 1, "DCR once across two flows");
        assert_eq!(e.status().await, ServerStatus::Connected);
    })
    .await;
}

/// Cancel restores the previous state and invalidates the state value; a
/// restart replaces a pending flow (still one DCR).
#[tokio::test]
async fn cancel_and_restart_flow() {
    bounded(async {
        let e = env().await;
        let first = e.authorize().await;
        let second = e.authorize().await; // replaces the first flow
        assert_eq!(e.mock.st.lock().unwrap().registrations.len(), 1);
        let r = e.svc.complete_from_callback_url(&first).await;
        assert!(matches!(r, Err(OAuthFlowError::UnknownState)), "{r:?}");
        assert!(e.svc.cancel_flow(SERVER).await);
        assert!(!e.svc.cancel_flow(SERVER).await);
        assert_eq!(e.status().await, ServerStatus::NeedsAuth);
        let r = e.svc.complete_from_callback_url(&second).await;
        assert!(matches!(r, Err(OAuthFlowError::UnknownState)), "{r:?}");
        assert!(e.svc.pending_flows().await.is_empty());
    })
    .await;
}

/// A non-http(s) authorization endpoint is never handed to a client.
#[tokio::test]
async fn non_http_authorization_endpoint_is_rejected() {
    bounded(async {
        let e = env().await;
        *e.mock.authorization_endpoint.lock().unwrap() = Some("javascript:alert(1)".into());
        let r = e.svc.start_flow(SERVER, RedirectKind::Loopback).await;
        assert!(
            matches!(r, Err(OAuthFlowError::OAuth(ref m)) if m.contains("unsupported scheme 'javascript'")),
            "{r:?}"
        );
        assert!(e.svc.pending_flows().await.is_empty());
        assert_ne!(e.status().await, ServerStatus::Authorizing);
    })
    .await;
}

/// `error=access_denied` callback ends the flow with Denied.
#[tokio::test]
async fn denied_callback_ends_flow() {
    bounded(async {
        let e = env().await;
        let callback = e.authorize().await;
        let state = qparam(&callback, "state");
        let denied = format!("{}?error=access_denied&state={state}", e.svc.redirect_uri());
        let r = e.svc.complete_from_callback_url(&denied).await;
        assert!(matches!(r, Err(OAuthFlowError::Denied(ref d)) if d == "access_denied"), "{r:?}");
        assert_eq!(e.status().await, ServerStatus::NeedsAuth);
        let r = e.svc.complete_from_callback_url(&callback).await;
        assert!(matches!(r, Err(OAuthFlowError::UnknownState)), "{r:?}");
    })
    .await;
}

/// Rewrite the stored token as received long ago (expired).
async fn expire_stored_token(e: &Env) {
    let issuer = e.store.active_issuer(SERVER).await.unwrap().unwrap();
    let rec = e.store.account(SERVER, Some(&issuer)).await.unwrap().unwrap();
    let mut creds = rec.credentials.unwrap();
    creds.token_received_at = Some(creds.token_received_at.unwrap() - 7200);
    e.store.save_credentials(SERVER, &issuer, creds).await.unwrap();
}

const LOOPBACK: &str = "http://127.0.0.1:33418/callback";
const APP: &str = "luna://oauth/callback";

/// `app` redirect kind: the luna:// URI is used; one DCR registers every
/// redirect URI, so loopback / paste flows reuse it afterwards.
#[tokio::test]
async fn redirect_kinds_share_one_registration() {
    bounded(async {
        let e = env().await;
        let callback = e.authorize_with(RedirectKind::App).await;
        assert!(callback.starts_with("luna://oauth/callback?"), "{callback}");
        assert_eq!(e.mock.st.lock().unwrap().registrations[0]["redirect_uris"], json!([LOOPBACK, APP]));
        e.svc.complete_from_callback_url(&callback).await.expect("complete via app redirect");
        assert_eq!(e.status().await, ServerStatus::Connected);

        let cb = e.authorize_with(RedirectKind::Loopback).await;
        assert!(cb.starts_with(LOOPBACK), "{cb}");
        let started = e.svc.start_flow(SERVER, RedirectKind::Paste).await.unwrap();
        assert_eq!(started.redirect_uri, LOOPBACK);
        assert_eq!(e.mock.st.lock().unwrap().registrations.len(), 1, "one DCR across kinds");
    })
    .await;
}

/// A cached registration that lacks the needed URI (e.g. made for loopback
/// only) triggers a new registration with all URIs.
#[tokio::test]
async fn cached_registration_without_needed_uri_reregisters() {
    bounded(async {
        let e = env().await;
        let old = agentic_loop::mcp_oauth::store::ClientRegistration {
            client_id: "old-loopback-only".into(),
            redirect_uris: vec![LOOPBACK.into()],
            source: "dcr".into(),
            ..Default::default()
        };
        e.store.save_registration(SERVER, &e.mock.base, old).await.unwrap();
        let started = e.svc.start_flow(SERVER, RedirectKind::App).await.unwrap();
        assert_eq!(qparam(&started.authorization_url, "client_id"), "client-1");
        assert_eq!(e.mock.st.lock().unwrap().registrations.len(), 1);
        assert_eq!(e.mock.st.lock().unwrap().registrations[0]["redirect_uris"], json!([LOOPBACK, APP]));
        // The new registration covers loopback too: no further DCR.
        let started = e.svc.start_flow(SERVER, RedirectKind::Loopback).await.unwrap();
        assert_eq!(qparam(&started.authorization_url, "client_id"), "client-1");
        assert_eq!(e.mock.st.lock().unwrap().registrations.len(), 1);
    })
    .await;
}

/// An AS that refuses custom-scheme redirects: loopback sign-in still works
/// (registration retried without the app URI); the app kind then fails
/// with a registration error.
#[tokio::test]
async fn custom_scheme_refused_falls_back_to_web_redirects() {
    bounded(async {
        let mock = spawn(Some(vec!["none"]), None, true).await;
        let e = build_env(mock, None, Duration::from_secs(60)).await;
        let callback = e.authorize().await;
        e.svc.complete_from_callback_url(&callback).await.expect("loopback works");
        {
            let st = e.mock.st.lock().unwrap();
            assert_eq!(st.registrations.len(), 2);
            assert_eq!(st.registrations[1]["redirect_uris"], json!([LOOPBACK]));
        }
        let r = e.svc.start_flow(SERVER, RedirectKind::App).await;
        assert!(matches!(r, Err(OAuthFlowError::Registration(_))), "{r:?}");
        // The connected server is untouched by the failed start.
        assert_eq!(e.status().await, ServerStatus::Connected);
    })
    .await;
}

/// A configured client_id: loopback/paste only, unless the app redirect is
/// declared in `auth.redirect_uris`.
#[tokio::test]
async fn configured_client_id_requires_declared_app_redirect() {
    bounded(async {
        let auth = McpAuthSettings { client_id: Some("preregistered".into()), ..Default::default() };
        let e = build_env(spawn(Some(vec!["none"]), None, false).await, Some(auth), Duration::from_secs(60)).await;
        let r = e.svc.start_flow(SERVER, RedirectKind::App).await;
        let Err(OAuthFlowError::RedirectNotRegistered(msg)) = r else { panic!("{r:?}") };
        assert!(msg.contains("redirect_uris") && msg.contains(APP), "{msg}");
        assert_eq!(e.status().await, ServerStatus::NeedsAuth, "failed start leaves status alone");
        let started = e.svc.start_flow(SERVER, RedirectKind::Loopback).await.unwrap();
        assert_eq!(qparam(&started.authorization_url, "client_id"), "preregistered");
        assert!(e.mock.st.lock().unwrap().registrations.is_empty(), "no DCR for a configured client");

        let auth = McpAuthSettings {
            client_id: Some("preregistered".into()),
            redirect_uris: vec![APP.into()],
            ..Default::default()
        };
        let e = build_env(spawn(Some(vec!["none"]), None, false).await, Some(auth), Duration::from_secs(60)).await;
        let started = e.svc.start_flow(SERVER, RedirectKind::App).await.expect("declared app redirect");
        assert_eq!(started.redirect_uri, APP);
    })
    .await;
}

/// Two connections refreshing the same expired account at once: the refresh
/// guard serializes them, so the second uses the rotated refresh token
/// instead of replaying the spent one (which the AS rejects).
#[tokio::test]
async fn concurrent_refreshes_are_serialized() {
    bounded(async {
        let e = env().await;
        let callback = e.authorize().await;
        e.svc.complete_from_callback_url(&callback).await.unwrap();
        expire_stored_token(&e).await;
        e.mock.refresh_delay_ms.store(300, std::sync::atomic::Ordering::SeqCst);
        let cfg = e.config().servers[SERVER].clone();
        let mut a = agentic_loop::mcp_connection::MCPConnection::new(SERVER.into(), cfg.clone())
            .with_token_store(Some(e.store.clone()));
        let mut b = agentic_loop::mcp_connection::MCPConnection::new(SERVER.into(), cfg)
            .with_token_store(Some(e.store.clone()));
        let (ra, rb) = tokio::join!(a.connect_and_list(), b.connect_and_list());
        assert!(ra.is_ok() && rb.is_ok(), "a: {ra:?} b: {rb:?}");
        let st = e.mock.st.lock().unwrap();
        let refreshes = st.token_requests.iter().filter(|(g, ..)| g == "refresh_token").count();
        assert_eq!(refreshes, 2, "{:?}", st.token_requests);
    })
    .await;
}

/// Wait (bounded) until the server's status is no longer `Authorizing`.
async fn settled_status(e: &Env) -> ServerStatus {
    for _ in 0..60 {
        let s = e.status().await;
        if s != ServerStatus::Authorizing {
            return s;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    e.status().await
}

/// The caller of complete_flow is dropped mid code exchange (client
/// disconnect / HTTP timeout): the sign-in still finishes on its own task.
#[tokio::test]
async fn dropped_complete_caller_still_finishes() {
    bounded(async {
        let e = env().await;
        let callback = e.authorize().await;
        e.mock.code_delay_ms.store(1000, std::sync::atomic::Ordering::SeqCst);
        let svc = e.svc.clone();
        let caller = tokio::spawn(async move { svc.complete_from_callback_url(&callback).await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());
        assert_eq!(e.status().await, ServerStatus::Authorizing, "exchange still in flight");
        // Not an orphan while its task runs: prune / cancel leave it alone.
        e.svc.prune_expired().await;
        assert_eq!(e.status().await, ServerStatus::Authorizing);
        assert_eq!(settled_status(&e).await, ServerStatus::Connected);
        assert!(e.store.has_tokens(SERVER).await);
    })
    .await;
}

/// A dropped start_flow caller: the flow is still created (and can be
/// completed), the server is not left half-way.
#[tokio::test]
async fn dropped_start_caller_still_finishes() {
    bounded(async {
        let e = env().await;
        let svc = e.svc.clone();
        let caller = tokio::spawn(async move { svc.start_flow(SERVER, RedirectKind::Loopback).await });
        tokio::task::yield_now().await;
        caller.abort();
        let _ = caller.await;
        for _ in 0..60 {
            if !e.svc.pending_flows().await.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(e.svc.pending_flows().await.len(), 1);
        assert_eq!(e.status().await, ServerStatus::Authorizing);
        assert!(e.svc.cancel_flow(SERVER).await);
        assert_eq!(e.status().await, ServerStatus::NeedsAuth);
    })
    .await;
}

/// `Authorizing` with no pending flow (orphan): cancel resets it.
#[tokio::test]
async fn cancel_resets_orphaned_authorizing() {
    bounded(async {
        let e = env().await;
        // No tokens, no connection → needs_auth.
        e.registry.write().await.set_auth_state(SERVER, AuthState::Authorizing);
        assert!(e.svc.cancel_flow(SERVER).await);
        assert_eq!(e.status().await, ServerStatus::NeedsAuth);
        assert!(!e.svc.cancel_flow(SERVER).await, "nothing left to cancel");

        // Connected → back to connected.
        let callback = e.authorize().await;
        e.svc.complete_from_callback_url(&callback).await.unwrap();
        e.registry.write().await.set_auth_state(SERVER, AuthState::Authorizing);
        assert!(e.svc.cancel_flow(SERVER).await);
        assert_eq!(e.status().await, ServerStatus::Connected);

        // Tokens stored but no connection → failed (retryable), so the retry
        // loop / restart reconnects with the stored session.
        let old = e.registry.write().await.remove_connection(SERVER);
        drop(old);
        e.registry.write().await.set_auth_state(SERVER, AuthState::Authorizing);
        assert!(e.svc.cancel_flow(SERVER).await);
        assert!(matches!(e.status().await, ServerStatus::Failed(_)), "{:?}", e.status().await);
        let retry = e.registry.read().await.retryable_failed(&e.config());
        assert_eq!(retry.len(), 1);
    })
    .await;
}

/// prune_expired also resets orphaned `Authorizing` servers.
#[tokio::test]
async fn prune_resets_orphaned_authorizing() {
    bounded(async {
        let e = env().await;
        e.registry.write().await.set_auth_state(SERVER, AuthState::Authorizing);
        assert_eq!(e.svc.prune_expired().await, 0, "no expired flows");
        assert_eq!(e.status().await, ServerStatus::NeedsAuth);
        // A real pending flow is not touched.
        e.authorize().await;
        e.svc.prune_expired().await;
        assert_eq!(e.status().await, ServerStatus::Authorizing);
        assert_eq!(e.svc.pending_flows().await.len(), 1);
    })
    .await;
}
