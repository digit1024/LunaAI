//! Renewal tests: expired tokens get refreshed with the real grant shape, the
//! store is kept in step, and API-key auth is sent as `x-api-key`.
//!
//! A loopback server stands in for both `api.anthropic.com/v1/messages` and
//! `platform.claude.com/v1/oauth/token`, so nothing here touches the network.

use std::sync::{Arc, Mutex};

use secrecy::SecretString;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;
use crate::config::CacheRetention;
use crate::provider::{ChatMessage, CompletionRequest};

#[derive(Debug, Clone)]
struct Captured {
    head: String,
    body: String,
}

impl Captured {
    fn header(&self, name: &str) -> Option<String> {
        let prefix = format!("{name}:");
        self.head
            .lines()
            .find(|line| {
                line.to_ascii_lowercase()
                    .starts_with(&prefix.to_ascii_lowercase())
            })
            .map(|line| line[prefix.len()..].trim().to_string())
    }
    fn path(&self) -> String {
        self.head
            .split_whitespace()
            .nth(1)
            .unwrap_or_default()
            .to_string()
    }
}

/// One scripted reply: status + body handed back to the Nth request.
#[derive(Clone)]
struct Script {
    status: u16,
    body: String,
}

/// Loopback server serving `script` in request order (the final entry repeats).
///
/// Returns the `base_url` plus the captured requests, so a test can assert on
/// the auth header the provider used and on the grant body.
async fn spawn_mock(script: Vec<Script>) -> (String, Arc<Mutex<Vec<Captured>>>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("loopback listener");
    let base_url = format!("http://{}", listener.local_addr().expect("addr"));
    let script = Arc::new(Mutex::new(script));
    let captured: Arc<Mutex<Vec<Captured>>> = Arc::new(Mutex::new(Vec::new()));

    let server_script = Arc::clone(&script);
    let server_captured = Arc::clone(&captured);
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                continue;
            };
            let script = Arc::clone(&server_script);
            let captured = Arc::clone(&server_captured);
            tokio::spawn(async move {
                let mut buffer = vec![0_u8; 8192];
                let mut seen = Vec::new();
                loop {
                    let read = match socket.read(&mut buffer).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    seen.extend_from_slice(&buffer[..read]);
                    let Some(split) = find_subsequence(&seen, b"\r\n\r\n") else {
                        continue;
                    };
                    let head = String::from_utf8_lossy(&seen[..split]).to_string();
                    let want = split + 4 + content_length(&head);
                    if seen.len() < want {
                        continue;
                    }
                    let body = String::from_utf8_lossy(&seen[split + 4..want]).to_string();
                    seen.drain(..want);

                    let index = {
                        let mut logged = captured.lock().expect("capture lock");
                        logged.push(Captured { head, body });
                        logged.len() - 1
                    };
                    let reply = {
                        let guard = script.lock().expect("script lock");
                        guard[index.min(guard.len() - 1)].clone()
                    };
                    let frame = format!(
                        "HTTP/1.1 {} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        reply.status,
                        reply.body.len(),
                        reply.body
                    );
                    if socket.write_all(frame.as_bytes()).await.is_err() {
                        break;
                    }
                    let _ = socket.shutdown().await;
                    return;
                }
            });
        }
    });

    (base_url, captured)
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn content_length(head: &str) -> usize {
    head.lines()
        .find(|line| line.to_ascii_lowercase().starts_with("content-length:"))
        .and_then(|line| {
            line.split_once(':')
                .and_then(|(_, v)| v.trim().parse().ok())
        })
        .unwrap_or(0)
}

fn message_body(text: &str) -> String {
    format!(
        r#"{{"id":"msg_1","type":"message","role":"assistant","content":[{{"type":"text","text":"{text}"}}],"stop_reason":"end_turn","usage":{{"input_tokens":1,"output_tokens":1}}}}"#
    )
}

fn token_body(access: &str, refresh: &str, expires_in: u64) -> String {
    format!(
        r#"{{"access_token":"{access}","refresh_token":"{refresh}","token_type":"Bearer","expires_in":{expires_in},"refresh_token_expires_in":2379300,"scope":"user:inference"}}"#
    )
}

fn oauth_provider(
    base_url: &str,
    token_url: &str,
    access: &str,
    refresh: Option<&str>,
    expires_at_ms: Option<u64>,
    persist_path: Option<std::path::PathBuf>,
) -> AnthropicOAuthProvider {
    let mut config = RegistryProviderConfig::generic(
        crate::registry::ProviderProtocol::Anthropic,
        "anthropic_oauth",
        None,
        base_url,
        "claude-test",
    );
    config.oauth_token = Some(SecretString::from(access.to_string()));
    config.refresh_token = refresh.map(|r| SecretString::from(r.to_string()));
    config.token_expires_at_ms = expires_at_ms;
    config.auth_path = persist_path;
    AnthropicOAuthProvider::new(&config)
        .expect("provider")
        .with_token_url(token_url)
}

fn messages_only_script() -> Vec<Script> {
    vec![Script {
        status: 200,
        body: message_body("fine"),
    }]
}

/// The regression this whole change exists for: an expired Claude Code token is
/// renewed with the documented grant *before* the request goes out, the rotated
/// pair is written back to the store, and the retry authenticates with the new
/// access token.
#[tokio::test]
async fn expired_token_is_renewed_before_the_request_and_persisted() {
    let store_dir = tempfile::tempdir().expect("store dir");
    let store = store_dir.path().join(".credentials.json");
    std::fs::write(
        &store,
        r#"{"claudeAiOauth":{"accessToken":"sk-ant-oat01-stale","refreshToken":"sk-ant-ort01-old","expiresAt":1,"scopes":["user:inference"],"subscriptionType":"pro"}}"#,
    )
    .expect("seed store");

    // Request 1: the refresh grant. Request 2: the Messages call.
    let (base_url, captured) = spawn_mock(vec![
        Script {
            status: 200,
            body: token_body("sk-ant-oat01-fresh", "sk-ant-ort01-new", 28800),
        },
        Script {
            status: 200,
            body: message_body("renewed"),
        },
    ])
    .await;
    let provider = oauth_provider(
        &base_url,
        &format!("{base_url}/v1/oauth/token"),
        "sk-ant-oat01-stale",
        Some("sk-ant-ort01-old"),
        // Epoch ms 1: long expired.
        Some(1),
        Some(store.clone()),
    );

    let response = provider
        .complete(CompletionRequest::new(vec![ChatMessage::user("hi")]))
        .await
        .expect("completion after renewal");
    assert_eq!(response.content, "renewed");

    let requests = captured.lock().expect("capture lock").clone();
    assert_eq!(requests.len(), 2, "{requests:#?}");
    assert_eq!(requests[0].path(), "/v1/oauth/token");
    let grant: serde_json::Value = serde_json::from_str(&requests[0].body).expect("grant json");
    assert_eq!(grant["grant_type"], "refresh_token");
    assert_eq!(grant["refresh_token"], "sk-ant-ort01-old");
    assert_eq!(
        grant["client_id"], "9d1c250a-e61b-44d9-88ed-5944d1962f5e",
        "Claude Code's public client id"
    );
    assert!(
        requests[0].header("authorization").is_none(),
        "no auth on the grant"
    );
    assert_eq!(requests[1].path(), "/v1/messages");
    assert_eq!(
        requests[1].header("authorization").as_deref(),
        Some("Bearer sk-ant-oat01-fresh"),
        "the renewed token authenticates the retry"
    );
    assert_eq!(
        requests[1].header("anthropic-beta").as_deref(),
        Some(ANTHROPIC_OAUTH_BETA)
    );

    let after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&store).expect("read store")).expect("json");
    let oauth = &after["claudeAiOauth"];
    assert_eq!(oauth["accessToken"], "sk-ant-oat01-fresh");
    assert_eq!(oauth["refreshToken"], "sk-ant-ort01-new");
    assert_eq!(oauth["subscriptionType"], "pro", "unrelated fields kept");
    assert!(oauth["expiresAt"].as_u64().expect("expiry") > 1);
}

/// A 401 mid-flight (the API invalidates tokens early) must renew once and
/// succeed transparently rather than surfacing "no subscription login found".
#[tokio::test]
async fn forty_one_on_the_request_renews_and_retries_once() {
    let (base_url, captured) = spawn_mock(vec![
        Script {
            status: 401,
            body: r#"{"type":"error","error":{"type":"authentication_error","message":"invalid api key"}}"#.into(),
        },
        Script {
            status: 200,
            body: token_body("sk-ant-oat01-fresh2", "sk-ant-ort01-new2", 28800),
        },
        Script {
            status: 200,
            body: message_body("after 401"),
        },
    ])
    .await;
    let provider = oauth_provider(
        &base_url,
        &format!("{base_url}/v1/oauth/token"),
        "sk-ant-oat01-live",
        Some("sk-ant-ort01-live"),
        // Fresh expiry: the pre-send check must not fire, the 401 must.
        Some(credentials::now_ms() + 3_600_000),
        None,
    );

    let response = provider
        .complete(CompletionRequest::new(vec![ChatMessage::user("hi")]))
        .await
        .expect("401 recovered by renewal");
    assert_eq!(response.content, "after 401");

    let requests = captured.lock().expect("capture lock").clone();
    assert_eq!(requests.len(), 3, "{requests:#?}");
    assert_eq!(requests[0].path(), "/v1/messages");
    assert_eq!(
        requests[0].header("authorization").as_deref(),
        Some("Bearer sk-ant-oat01-live")
    );
    assert_eq!(requests[1].path(), "/v1/oauth/token");
    assert_eq!(
        requests[2].header("authorization").as_deref(),
        Some("Bearer sk-ant-oat01-fresh2")
    );
}

/// Renewal that still leaves us rejected is *not* a terminal config error: it
/// becomes `SessionRenewalFailed`, which Luna retries after a re-login.
#[tokio::test]
async fn renewal_that_still_gets_refused_reports_session_renewal_failed() {
    let (base_url, _captured) = spawn_mock(vec![
        Script {
            status: 401,
            body: r#"{"type":"error","error":{"type":"authentication_error","message":"nope"}}"#
                .into(),
        },
        Script {
            status: 200,
            body: token_body("sk-ant-oat01-stillbad", "sk-ant-ort01-x", 28800),
        },
        Script {
            status: 401,
            body:
                r#"{"type":"error","error":{"type":"authentication_error","message":"still nope"}}"#
                    .into(),
        },
    ])
    .await;
    let provider = oauth_provider(
        &base_url,
        &format!("{base_url}/v1/oauth/token"),
        "sk-ant-oat01-live",
        Some("sk-ant-ort01-live"),
        Some(credentials::now_ms() + 3_600_000),
        None,
    );

    let error = provider
        .complete(CompletionRequest::new(vec![ChatMessage::user("hi")]))
        .await
        .expect_err("repeated 401 must fail");
    assert!(
        matches!(error, LlmError::SessionRenewalFailed { .. }),
        "expected a retryable renewal failure, got {error:?}"
    );
}

/// A spent refresh token (`invalid_grant`) means someone else renewed: adopt
/// the store's newer pair instead of failing the turn.
#[tokio::test]
async fn invalid_grant_adopts_the_credential_the_store_already_got() {
    let store_dir = tempfile::tempdir().expect("store dir");
    let store = store_dir.path().join(".credentials.json");
    std::fs::write(
        &store,
        r#"{"claudeAiOauth":{"accessToken":"sk-ant-oat01-theirs","refreshToken":"sk-ant-ort01-theirs","expiresAt":99999999999999}}"#,
    )
    .expect("seed store");

    let (base_url, captured) = spawn_mock(vec![
        Script {
            status: 401,
            body: r#"{"type":"error","error":{"type":"authentication_error","message":"expired"}}"#.into(),
        },
        Script {
            status: 400,
            body: r#"{"error":{"type":"invalid_request_error","message":"invalid_grant: token already used"}}"#.into(),
        },
        Script {
            status: 200,
            body: message_body("adopted"),
        },
    ])
    .await;
    let provider = oauth_provider(
        &base_url,
        &format!("{base_url}/v1/oauth/token"),
        "sk-ant-oat01-mine",
        Some("sk-ant-ort01-mine"),
        Some(credentials::now_ms() + 3_600_000),
        Some(store.clone()),
    );

    let response = provider
        .complete(CompletionRequest::new(vec![ChatMessage::user("hi")]))
        .await
        .expect("store credential adopted");
    assert_eq!(response.content, "adopted");

    let requests = captured.lock().expect("capture lock").clone();
    assert_eq!(
        requests[2].header("authorization").as_deref(),
        Some("Bearer sk-ant-oat01-theirs")
    );
    // The other process' store entry is untouched.
    let after = std::fs::read_to_string(&store).expect("read store");
    assert!(after.contains("sk-ant-oat01-theirs"), "{after}");
    assert!(!after.contains("sk-ant-oat01-mine"), "{after}");
}

/// API keys (`sk-ant-api…`) are per-token billing: they go in `x-api-key`,
/// without the OAuth beta flag or the Agent SDK system marker.
#[tokio::test]
async fn api_key_auth_uses_x_api_key_and_skips_the_subscription_gate() {
    let (base_url, captured) = spawn_mock(messages_only_script()).await;
    let mut config = RegistryProviderConfig::generic(
        crate::registry::ProviderProtocol::Anthropic,
        "anthropic_oauth",
        Some(SecretString::from("sk-ant-api03-key".to_string())),
        base_url,
        "claude-test",
    );
    config.cache_retention = CacheRetention::None;
    let provider = AnthropicOAuthProvider::new(&config).expect("api-key provider");

    provider
        .complete(CompletionRequest::new(vec![
            ChatMessage::system("Be terse."),
            ChatMessage::user("hi"),
        ]))
        .await
        .expect("completion with an api key");

    let requests = captured.lock().expect("capture lock").clone();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].header("x-api-key").as_deref(),
        Some("sk-ant-api03-key")
    );
    assert!(
        requests[0].header("authorization").is_none(),
        "{:?}",
        requests[0].head
    );
    assert!(
        requests[0].header("anthropic-beta").is_none(),
        "the OAuth beta flag must not ride on an api key"
    );
    let body: serde_json::Value = serde_json::from_str(&requests[0].body).expect("json body");
    assert!(
        !body.to_string().contains(AGENT_SDK_MARKER),
        "no agent-SDK claim in api-key traffic: {body}"
    );
    assert_eq!(body["system"], serde_json::json!("Be terse."));
}

/// An API key that gets a 401 has no renewal path — report it as the terminal
/// auth error instead of pretending a refresh was possible.
#[tokio::test]
async fn api_key_401_is_a_terminal_auth_failure() {
    let (base_url, captured) = spawn_mock(vec![Script {
        status: 401,
        body: r#"{"type":"error","error":{"type":"authentication_error","message":"bad key"}}"#
            .into(),
    }])
    .await;
    let mut config = RegistryProviderConfig::generic(
        crate::registry::ProviderProtocol::Anthropic,
        "anthropic_oauth",
        Some(SecretString::from("sk-ant-api03-rejected".to_string())),
        base_url,
        "claude-test",
    );
    config.cache_retention = CacheRetention::None;
    let provider = AnthropicOAuthProvider::new(&config).expect("provider");

    let error = provider
        .complete(CompletionRequest::new(vec![ChatMessage::user("hi")]))
        .await
        .expect_err("rejected key");
    assert!(
        matches!(error, LlmError::AuthFailed { .. }),
        "expected a terminal auth failure, got {error:?}"
    );
    assert_eq!(captured.lock().expect("capture lock").len(), 1, "no retry");
}

/// No credential at all is a config problem, not something to retry.
#[test]
fn no_credential_is_an_auth_failure() {
    let config = RegistryProviderConfig::generic(
        crate::registry::ProviderProtocol::Anthropic,
        "anthropic_oauth",
        None,
        String::new(),
        "claude-test",
    );
    let error = AnthropicOAuthProvider::new(&config)
        .err()
        .expect("no credential must fail");
    assert!(matches!(error, LlmError::AuthFailed { .. }), "{error:?}");
}

/// The OAuth placeholder in `api_key` is a marker, not a secret: it must not be
/// mistaken for a usable API key.
#[test]
fn oauth_placeholder_is_not_an_api_key() {
    let mut config = RegistryProviderConfig::generic(
        crate::registry::ProviderProtocol::Anthropic,
        "anthropic_oauth",
        Some(SecretString::from(
            crate::config::OAUTH_PLACEHOLDER.to_string(),
        )),
        String::new(),
        "claude-test",
    );
    let error = AnthropicOAuthProvider::new(&config)
        .err()
        .expect("placeholder is not a credential");
    assert!(matches!(error, LlmError::AuthFailed { .. }), "{error:?}");
    config.oauth_token = Some(SecretString::from("sk-ant-oat01-x".to_string()));
    assert!(AnthropicOAuthProvider::new(&config).is_ok());
}
