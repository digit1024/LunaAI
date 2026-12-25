//! Tester-added (PR1 B1 re-verification): timeouts of the remote MCP
//! (Streamable HTTP) client against a tiny local mock MCP server.
//!
//! The mock speaks Streamable HTTP: POST /mcp with a JSON-RPC message;
//! requests get a single-event SSE (or plain JSON) response, notifications
//! get 202, GET/DELETE get 405.
//!
//! NOTE: rust-mcp-sdk 2.x is MCP 2026-07-28 (stateless) only: it sends no
//! `initialize`, puts the protocol version in `_meta`, and requires
//! `resultType` / `cacheScope` / `ttlMs` on `tools/list` results. The mock
//! answers in that dialect unless `legacy` is set.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use agentic_loop::mcp_config::model::MCPServerConfig;
use agentic_loop::mcp_connection::{
    HTTP_LIST_TOOLS_TIMEOUT, HTTP_REQUEST_TIMEOUT, MCPConnection,
};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use serde_json::{Value, json};

#[derive(Clone)]
struct Mock {
    list_delay: Duration,
    call_delay: Duration,
    /// Answer requests as a single-event SSE stream (like DeepWiki) instead
    /// of a plain `application/json` body.
    sse: bool,
    /// Behave like a 2025-era server: no 2026-07-28 result fields.
    legacy: bool,
    calls: Arc<AtomicUsize>,
    /// Header names seen on tools/call (to verify static headers are sent).
    seen_headers: Arc<std::sync::Mutex<Vec<(String, String)>>>,
}

async fn mcp_post(State(m): State<Mock>, headers: HeaderMap, Json(msg): Json<Value>) -> Response {
    let Some(id) = msg.get("id").cloned() else {
        // Notification (e.g. notifications/initialized).
        return StatusCode::ACCEPTED.into_response();
    };
    let method = msg["method"].as_str().unwrap_or_default();
    let result = match method {
        "initialize" => {
            // Behave like today's real servers (DeepWiki/Context7): negotiate
            // a 2025-era protocol version rather than echoing the client's.
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "luna-mock", "version": "0.0.1"}
            })
        }
        "ping" => json!({}),
        "tools/list" => {
            tokio::time::sleep(m.list_delay).await;
            let mut r = json!({"tools": [{
                "name": "slow",
                "description": "sleeps then answers",
                "inputSchema": {"type": "object", "properties": {}}
            }]});
            if !m.legacy {
                // MCP 2026-07-28 (stateless) required result fields.
                r["resultType"] = json!("complete");
                r["cacheScope"] = json!("public");
                r["ttlMs"] = json!(0);
            }
            r
        }
        "tools/call" => {
            m.calls.fetch_add(1, Ordering::SeqCst);
            {
                let mut seen = m.seen_headers.lock().unwrap();
                for (k, v) in &headers {
                    seen.push((k.as_str().to_string(), v.to_str().unwrap_or("").to_string()));
                }
            }
            tokio::time::sleep(m.call_delay).await;
            let mut r = json!({"content": [{"type": "text", "text": "slow-done"}], "isError": false});
            if !m.legacy {
                r["resultType"] = json!("complete");
            }
            r
        }
        _ => {
            return Json(json!({
                "jsonrpc": "2.0", "id": id,
                "error": {"code": -32601, "message": "method not found"}
            }))
            .into_response();
        }
    };
    let body = json!({"jsonrpc": "2.0", "id": id, "result": result});
    if m.sse {
        (
            [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
            format!("event: message\ndata: {body}\n\n"),
        )
            .into_response()
    } else {
        Json(body).into_response()
    }
}

async fn not_allowed() -> StatusCode {
    StatusCode::METHOD_NOT_ALLOWED
}

async fn spawn_mock(m: Mock) -> SocketAddr {
    let app = Router::new()
        .route("/mcp", post(mcp_post).get(not_allowed).delete(not_allowed))
        .with_state(m);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    addr
}

fn mock(list_delay: Duration, call_delay: Duration) -> Mock {
    Mock {
        list_delay,
        call_delay,
        sse: true,
        legacy: false,
        calls: Arc::new(AtomicUsize::new(0)),
        seen_headers: Arc::new(std::sync::Mutex::new(Vec::new())),
    }
}

fn http_cfg(addr: SocketAddr) -> MCPServerConfig {
    MCPServerConfig {
        url: Some(format!("http://{addr}/mcp")),
        headers: [
            ("Authorization".to_string(), "Bearer MOCKSECRET".to_string()),
            ("X-Plain".to_string(), "plain-value".to_string()),
        ]
        .into(),
        ..Default::default()
    }
}

#[test]
fn timeout_constants_allow_long_tool_calls_and_bound_listing() {
    assert!(HTTP_REQUEST_TIMEOUT >= Duration::from_secs(240), "{HTTP_REQUEST_TIMEOUT:?}");
    assert!(HTTP_LIST_TOOLS_TIMEOUT <= Duration::from_secs(20), "{HTTP_LIST_TOOLS_TIMEOUT:?}");
    assert!(HTTP_LIST_TOOLS_TIMEOUT < agentic_loop::mcp_servers_registry::HTTP_INIT_TIMEOUT);
}

/// Fast sanity path (runs in the normal suite): the mock works end-to-end,
/// static headers are sent, and a quick tool call returns.
#[tokio::test]
async fn mock_streamable_http_round_trip_fast() {
    let m = mock(Duration::ZERO, Duration::ZERO);
    let addr = spawn_mock(m.clone()).await;
    let mut conn = MCPConnection::new("mock".into(), http_cfg(addr));
    conn.connect().await.expect("connect to mock");
    conn.update_tools().await.expect("list tools");
    assert_eq!(conn.tools().len(), 1);
    let r = conn
        .call_tool("slow".into(), serde_json::Map::new())
        .await
        .expect("call");
    let text = r.content.first().unwrap().as_text_content().unwrap().text.clone();
    assert_eq!(text, "slow-done");
    let seen = m.seen_headers.lock().unwrap().clone();
    assert!(seen.iter().any(|(k, v)| k == "authorization" && v == "Bearer MOCKSECRET"), "{seen:?}");
    assert!(seen.iter().any(|(k, v)| k == "x-plain" && v == "plain-value"), "{seen:?}");
    conn.disconnect().await.ok();
}

/// B1: a remote tool call that takes longer than the old 15s transport
/// timeout must succeed (and must not be retried/duplicated).
#[tokio::test]
#[ignore = "slow (~17s): remote tool call longer than 15s against a local mock MCP server. \
            Run with `cargo test --test mcp_streamable_http_timeouts -- --ignored`."]
async fn slow_remote_tool_call_over_15s_succeeds() {
    let m = mock(Duration::ZERO, Duration::from_secs(17));
    let addr = spawn_mock(m.clone()).await;
    let mut conn = MCPConnection::new("mock".into(), http_cfg(addr));
    conn.connect().await.expect("connect");
    conn.update_tools().await.expect("list tools");
    let started = Instant::now();
    let r = conn
        .call_tool("slow".into(), serde_json::Map::new())
        .await
        .expect("17s tool call must succeed");
    let elapsed = started.elapsed();
    assert_ne!(r.is_error, Some(true), "{r:?}");
    let text = r.content.first().unwrap().as_text_content().unwrap().text.clone();
    assert_eq!(text, "slow-done");
    assert!(elapsed >= Duration::from_secs(17), "{elapsed:?}");
    assert_eq!(m.calls.load(Ordering::SeqCst), 1, "tool call must not be retried");
    conn.disconnect().await.ok();
}

/// tools/list against a server that answers slowly is bounded by
/// HTTP_LIST_TOOLS_TIMEOUT, and the error does not leak the bearer token.
#[tokio::test]
#[ignore = "slow (~15s): tools/list against a server that stalls 40s must time out at ~15s. \
            Run with `cargo test --test mcp_streamable_http_timeouts -- --ignored`."]
async fn slow_tools_list_is_bounded() {
    let m = mock(Duration::from_secs(40), Duration::ZERO);
    let addr = spawn_mock(m).await;
    let mut conn = MCPConnection::new("mock".into(), http_cfg(addr));
    conn.connect().await.expect("connect");
    let started = Instant::now();
    let err = match conn.update_tools().await {
        Ok(_) => panic!("tools/list must time out"),
        Err(e) => e.to_string(),
    };
    let elapsed = started.elapsed();
    assert!(
        elapsed >= HTTP_LIST_TOOLS_TIMEOUT - Duration::from_secs(1)
            && elapsed < HTTP_LIST_TOOLS_TIMEOUT + Duration::from_secs(3),
        "{elapsed:?}: {err}"
    );
    assert!(err.contains("Timed out"), "{err}");
    assert!(!err.contains("MOCKSECRET"), "{err}");
}

/// Same, through the registry init path: startup is bounded and the server
/// ends up failed.
#[tokio::test]
#[ignore = "slow (~15s). Run with `cargo test --test mcp_streamable_http_timeouts -- --ignored`."]
async fn slow_tools_list_via_registry_init_is_bounded() {
    let m = mock(Duration::from_secs(40), Duration::ZERO);
    let addr = spawn_mock(m).await;
    let mut servers = std::collections::HashMap::new();
    servers.insert("slowlist".to_string(), http_cfg(addr));
    let config = agentic_loop::mcp_config::MCPConfig { servers };
    let mut reg = agentic_loop::mcp_servers_registry::MCPServerRegistry::new();
    let started = Instant::now();
    reg.initialize_from_config(&config).await.unwrap();
    let elapsed = started.elapsed();
    assert!(elapsed < HTTP_LIST_TOOLS_TIMEOUT + Duration::from_secs(5), "{elapsed:?}");
    let err = reg.failed_servers.get("slowlist").expect("must be failed");
    assert!(!err.contains("MOCKSECRET"), "{err}");
    assert!(reg.servers.is_empty());
}


/// Interop probe: a 2025-era server (results without the 2026-07-28 fields,
/// as most servers still send) against the SDK's stateless-only client.
/// Ignored because it documents a known SDK limitation rather than PR1 logic;
/// expected to FAIL with "Not a ListToolsResult" on rust-mcp-sdk 2.2.0.
#[tokio::test]
#[ignore = "interop probe (expected to fail on rust-mcp-sdk 2.2.0): 2025-era server results. \
            Run with `cargo test --test mcp_streamable_http_timeouts -- --ignored legacy_2025`."]
async fn legacy_2025_server_tools_list_interop() {
    let mut m = mock(Duration::ZERO, Duration::ZERO);
    m.legacy = true;
    let addr = spawn_mock(m).await;
    let mut conn = MCPConnection::new("legacy".into(), http_cfg(addr));
    conn.connect().await.expect("connect");
    conn.update_tools().await.expect("2025-era tools/list result should be accepted");
    assert_eq!(conn.tools().len(), 1);
}

/// Re-init with a changed config reconnects (new connection to the new
/// endpoint, old one shut down); unchanged config keeps the connection;
/// a header-only change also reconnects.
#[tokio::test]
async fn reinit_reconnects_changed_remote_server() {
    use agentic_loop::mcp_config::MCPConfig;
    use agentic_loop::mcp_servers_registry::MCPServerRegistry;

    let ma = mock(Duration::ZERO, Duration::ZERO);
    let mb = mock(Duration::ZERO, Duration::ZERO);
    let a = spawn_mock(ma.clone()).await;
    let b = spawn_mock(mb.clone()).await;
    let cfg_for = |addr: SocketAddr, hdr: &str| {
        let mut c = http_cfg(addr);
        c.headers.insert("X-Plain".into(), hdr.into());
        MCPConfig { servers: [("srv".to_string(), c)].into() }
    };

    let mut reg = MCPServerRegistry::new();
    reg.initialize_from_config(&cfg_for(a, "v1")).await.unwrap();
    let first = reg.servers.get("srv").cloned().expect("connected to A");

    // Unchanged: same connection object.
    reg.initialize_from_config(&cfg_for(a, "v1")).await.unwrap();
    assert!(Arc::ptr_eq(&first, &reg.servers["srv"]), "unchanged config must not reconnect");

    // Header change only: reconnect.
    reg.initialize_from_config(&cfg_for(a, "v2")).await.unwrap();
    let second = reg.servers.get("srv").cloned().expect("reconnected");
    assert!(!Arc::ptr_eq(&first, &second), "header change must reconnect");
    assert!(first.read().await.client().is_none(), "old connection must be shut down");

    // URL change: new connection, tool calls now hit B, not A.
    reg.initialize_from_config(&cfg_for(b, "v2")).await.unwrap();
    let third = reg.servers.get("srv").cloned().expect("connected to B");
    assert!(!Arc::ptr_eq(&second, &third));
    assert!(second.read().await.client().is_none());
    let a_calls = ma.calls.load(Ordering::SeqCst);
    call_slow(&third).await;
    assert_eq!(ma.calls.load(Ordering::SeqCst), a_calls, "A must not receive calls");
    assert_eq!(mb.calls.load(Ordering::SeqCst), 1, "B must receive the call");
    assert_eq!(
        reg.server_config("srv").unwrap().url.as_deref(),
        Some(format!("http://{b}/mcp").as_str())
    );
    // The new headers were the ones sent.
    let seen = mb.seen_headers.lock().unwrap().clone();
    assert!(seen.iter().any(|(k, v)| k == "x-plain" && v == "v2"), "{seen:?}");
}

async fn call_slow(conn: &Arc<tokio::sync::RwLock<MCPConnection>>) {
    let r = conn
        .read()
        .await
        .call_tool("slow".into(), serde_json::Map::new())
        .await
        .expect("call");
    assert_ne!(r.is_error, Some(true));
}
