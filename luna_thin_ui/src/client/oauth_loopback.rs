//! One-shot OAuth loopback listener.
//!
//! Binds `127.0.0.1:{port}` only, accepts connections until one valid
//! `GET /callback?...` arrives (other paths get a 404), answers it with a
//! small self-contained HTML page, then stops. Hand-rolled minimal HTTP so
//! no server dependency is needed. Never logs `code` or `state`.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;

/// How long to wait for the browser redirect.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// Per-connection budget for reading the request head.
const READ_TIMEOUT: Duration = Duration::from_secs(5);
/// Largest request head we accept.
const MAX_HEAD: usize = 16 * 1024;

/// Query parameters of the authorization callback.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct CallbackParams {
    pub code: Option<String>,
    pub state: Option<String>,
    pub iss: Option<String>,
    pub error: Option<String>,
    pub error_description: Option<String>,
}

// Manual Debug: never print the code or state.
impl std::fmt::Debug for CallbackParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CallbackParams")
            .field("code", &self.code.as_ref().map(|_| "<redacted>"))
            .field("state", &self.state.as_ref().map(|_| "<redacted>"))
            .field("iss", &self.iss)
            .field("error", &self.error)
            .field("error_description", &self.error_description)
            .finish()
    }
}

impl CallbackParams {
    /// A usable callback has a state and either a code or an error.
    pub fn is_valid(&self) -> bool {
        self.state.is_some() && (self.code.is_some() || self.error.is_some())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LoopbackError {
    #[error("port {port} on 127.0.0.1 is unavailable: {source}")]
    Bind {
        port: u16,
        #[source]
        source: std::io::Error,
    },
    #[error("timed out waiting for the browser")]
    Timeout,
    #[error("cancelled")]
    Cancelled,
    #[error("loopback listener error: {0}")]
    Io(#[from] std::io::Error),
}

/// The `state` query parameter of an authorization URL, if any.
pub fn state_from_authorization_url(url: &str) -> Option<String> {
    url::Url::parse(url)
        .ok()?
        .query_pairs()
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.into_owned())
        .filter(|v| !v.is_empty())
}

/// A bound, not yet running, loopback listener.
#[derive(Debug)]
pub struct LoopbackListener {
    listener: std::net::TcpListener,
}

/// Bind `127.0.0.1:{port}` synchronously (so a busy port is known before the
/// browser is opened). `port` 0 picks a free port (tests).
pub fn bind(port: u16) -> Result<LoopbackListener, LoopbackError> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let listener = std::net::TcpListener::bind(addr)
        .and_then(|l| l.set_nonblocking(true).map(|()| l))
        .map_err(|source| LoopbackError::Bind { port, source })?;
    Ok(LoopbackListener { listener })
}

impl LoopbackListener {
    pub fn port(&self) -> u16 {
        self.listener.local_addr().map(|a| a.port()).unwrap_or(0)
    }

    /// Serve until the first valid callback, `timeout`, or `cancel` fires
    /// (or its sender is dropped). Each connection is handled in its own
    /// task so an idle or slow client can't delay the real redirect; the
    /// first valid callback wins and every other connection is closed when
    /// this returns. With `expected_state`, callbacks carrying another (or
    /// no) state get a 400 page and the listener keeps waiting.
    pub async fn wait(
        self,
        expected_state: Option<String>,
        cancel: oneshot::Receiver<()>,
        timeout: Duration,
    ) -> Result<CallbackParams, LoopbackError> {
        let listener = tokio::net::TcpListener::from_std(self.listener)?;
        let expected: Option<Arc<str>> = expected_state.map(Arc::from);
        let (tx, mut rx) = mpsc::channel::<CallbackParams>(1);
        // Dropped on return → aborts (closes) every in-flight connection.
        let mut connections = JoinSet::new();
        let serve = async {
            loop {
                tokio::select! {
                    accepted = listener.accept() => {
                        let (stream, _) = accepted?;
                        let tx = tx.clone();
                        let expected = expected.clone();
                        connections.spawn(async move {
                            if let Some(p) = handle_connection(stream, expected.as_deref()).await {
                                let _ = tx.try_send(p);
                            }
                        });
                    }
                    Some(params) = rx.recv() => return Ok::<_, LoopbackError>(params),
                    // Reap finished connection tasks.
                    Some(_) = connections.join_next(), if !connections.is_empty() => {}
                }
            }
        };
        tokio::select! {
            res = serve => res,
            _ = tokio::time::sleep(timeout) => Err(LoopbackError::Timeout),
            _ = cancel => Err(LoopbackError::Cancelled),
        }
    }
}

/// What a request head asks for.
#[derive(Debug, PartialEq, Eq)]
enum Route {
    Callback(CallbackParams),
    /// `/callback` without state or code/error.
    BadCallback,
    /// `/callback` whose state isn't the one this flow started with.
    WrongState,
    NotFound,
    BadRequest,
}

/// Read one request, answer it, return the params if it was a valid callback.
async fn handle_connection(mut stream: TcpStream, expected_state: Option<&str>) -> Option<CallbackParams> {
    let head = match tokio::time::timeout(READ_TIMEOUT, read_head(&mut stream)).await {
        Ok(Ok(head)) => head,
        _ => return None,
    };
    let request = parse_request(&head, expected_state);
    const HTML: &str = "text/html; charset=utf-8";
    const PLAIN: &str = "text/plain; charset=utf-8";
    let (status, content_type, body) = match &request {
        Route::Callback(p) => match &p.error {
            None => ("200 OK", HTML, success_page()),
            Some(err) => ("200 OK", HTML, failure_page(err, p.error_description.as_deref())),
        },
        Route::BadCallback => (
            "400 Bad Request",
            HTML,
            failure_page("invalid_request", Some("The sign-in response is incomplete.")),
        ),
        Route::WrongState => (
            "400 Bad Request",
            HTML,
            failure_page(
                "state_mismatch",
                Some("This sign-in response doesn't belong to the sign-in Luna is waiting for."),
            ),
        ),
        Route::NotFound => ("404 Not Found", PLAIN, "Not found".to_string()),
        Route::BadRequest => ("400 Bad Request", PLAIN, "Bad request".to_string()),
    };
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
    match request {
        Route::Callback(p) => {
            tracing::debug!(has_error = p.error.is_some(), "OAuth loopback callback received");
            Some(p)
        }
        _ => None,
    }
}

async fn read_head(stream: &mut TcpStream) -> std::io::Result<String> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() >= MAX_HEAD {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn parse_request(head: &str, expected_state: Option<&str>) -> Route {
    let line = head.lines().next().unwrap_or("");
    let mut parts = line.split_whitespace();
    let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
        return Route::BadRequest;
    };
    if !target.starts_with('/') {
        return Route::BadRequest;
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if path != "/callback" {
        return Route::NotFound;
    }
    if method != "GET" {
        return Route::BadRequest;
    }
    let params = parse_query(query);
    if !params.is_valid() {
        return Route::BadCallback;
    }
    match expected_state {
        Some(want) if params.state.as_deref() != Some(want) => Route::WrongState,
        _ => Route::Callback(params),
    }
}

fn parse_query(query: &str) -> CallbackParams {
    let mut p = CallbackParams::default();
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        let slot = match k.as_ref() {
            "code" => &mut p.code,
            "state" => &mut p.state,
            "iss" => &mut p.iss,
            "error" => &mut p.error,
            "error_description" => &mut p.error_description,
            _ => continue,
        };
        if slot.is_none() && !v.is_empty() {
            *slot = Some(v.into_owned());
        }
    }
    p
}

/// Escape text for inclusion in HTML element content or attributes.
pub fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

fn page(title: &str, heading: &str, detail: &str, ok: bool) -> String {
    let accent = if ok { "#3fb68b" } else { "#e5534b" };
    let mark = if ok { "&#10003;" } else { "!" };
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
<title>{title}</title><style>\
body{{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;\
background:#14161a;color:#e8e8ea;font-family:system-ui,-apple-system,'Segoe UI',sans-serif}}\
.card{{background:#1e2127;border-radius:16px;padding:40px 48px;text-align:center;max-width:440px;\
box-shadow:0 8px 32px rgba(0,0,0,.4)}}\
.mark{{width:56px;height:56px;border-radius:50%;background:{accent};color:#fff;font-size:30px;\
line-height:56px;margin:0 auto 20px}}\
h1{{font-size:20px;margin:0 0 8px}}p{{color:#a0a3aa;margin:0;line-height:1.5}}\
.brand{{margin-top:28px;font-size:12px;letter-spacing:.12em;color:#6c6f76}}\
</style></head><body><div class=\"card\"><div class=\"mark\">{mark}</div>\
<h1>{heading}</h1><p>{detail}</p><div class=\"brand\">LUNA</div></div></body></html>"
    )
}

fn success_page() -> String {
    page(
        "Connected to Luna",
        "Connected to Luna",
        "You can close this tab and return to Luna.",
        true,
    )
}

fn failure_page(error: &str, description: Option<&str>) -> String {
    let detail = match description {
        Some(d) => format!("{} ({})", html_escape(d), html_escape(error)),
        None => html_escape(error),
    };
    page(
        "Sign-in failed",
        "Sign-in didn&#39;t complete",
        &format!("{detail}<br>Return to Luna to try again. You can close this tab."),
        false,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn get(port: u16, target: &str) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        s.write_all(format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).await.unwrap();
        out
    }

    #[test]
    fn parses_callback_query() {
        let r = parse_request("GET /callback?code=abc&state=xyz&iss=https%3A%2F%2Fas.example HTTP/1.1\r\n\r\n", None);
        let Route::Callback(p) = r else { panic!("{r:?}") };
        assert_eq!(p.code.as_deref(), Some("abc"));
        assert_eq!(p.state.as_deref(), Some("xyz"));
        assert_eq!(p.iss.as_deref(), Some("https://as.example"));

        let r = parse_request("GET /callback?error=access_denied&error_description=User+said+no&state=s HTTP/1.1", None);
        let Route::Callback(p) = r else { panic!("{r:?}") };
        assert_eq!(p.error.as_deref(), Some("access_denied"));
        assert_eq!(p.error_description.as_deref(), Some("User said no"));
        assert!(p.code.is_none());
    }

    #[test]
    fn rejects_wrong_path_and_incomplete() {
        assert_eq!(parse_request("GET /favicon.ico HTTP/1.1", None), Route::NotFound);
        assert_eq!(parse_request("GET /callbackx?code=a&state=b HTTP/1.1", None), Route::NotFound);
        assert_eq!(parse_request("GET /callback?code=a HTTP/1.1", None), Route::BadCallback);
        assert_eq!(parse_request("GET /callback?state=a HTTP/1.1", None), Route::BadCallback);
        assert_eq!(parse_request("POST /callback?code=a&state=b HTTP/1.1", None), Route::BadRequest);
        assert_eq!(parse_request("", None), Route::BadRequest);
    }

    #[test]
    fn debug_redacts_secrets() {
        let p = CallbackParams {
            code: Some("SECRETCODE".into()),
            state: Some("SECRETSTATE".into()),
            ..Default::default()
        };
        let s = format!("{p:?}");
        assert!(!s.contains("SECRETCODE") && !s.contains("SECRETSTATE"));
    }

    #[test]
    fn escapes_reflected_text() {
        assert_eq!(
            html_escape(r#"<script>alert("x")</script>&'"#),
            "&lt;script&gt;alert(&quot;x&quot;)&lt;/script&gt;&amp;&#39;"
        );
        let page = failure_page("<b>", Some("<img src=x onerror=1>"));
        assert!(!page.contains("<img"));
        assert!(!page.contains("<b>"));
        assert!(page.contains("&lt;img src=x onerror=1&gt;"));
    }

    #[tokio::test]
    async fn serves_404_then_accepts_callback() {
        let l = bind(0).unwrap();
        let port = l.port();
        let (_tx, rx) = oneshot::channel();
        let wait = tokio::spawn(l.wait(None, rx, Duration::from_secs(10)));

        let r = get(port, "/favicon.ico").await;
        assert!(r.starts_with("HTTP/1.1 404"), "{r}");
        let r = get(port, "/callback?code=c").await;
        assert!(r.starts_with("HTTP/1.1 400"), "{r}");
        let r = get(port, "/callback?code=c&state=s").await;
        assert!(r.starts_with("HTTP/1.1 200"), "{r}");
        assert!(r.contains("Connected to Luna"));

        let p = wait.await.unwrap().unwrap();
        assert_eq!(p.code.as_deref(), Some("c"));
        assert_eq!(p.state.as_deref(), Some("s"));
        // Stopped: the port no longer accepts.
        assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
    }

    #[tokio::test]
    async fn error_callback_shows_escaped_failure() {
        let l = bind(0).unwrap();
        let port = l.port();
        let (_tx, rx) = oneshot::channel();
        let wait = tokio::spawn(l.wait(None, rx, Duration::from_secs(10)));
        let r = get(port, "/callback?state=s&error=access_denied&error_description=%3Cb%3Eno").await;
        assert!(r.contains("&lt;b&gt;no"));
        assert!(!r.contains("<b>no"));
        let p = wait.await.unwrap().unwrap();
        assert_eq!(p.error.as_deref(), Some("access_denied"));
    }

    #[test]
    fn busy_port_is_an_error() {
        let first = bind(0).unwrap();
        let err = bind(first.port()).unwrap_err();
        assert!(matches!(err, LoopbackError::Bind { .. }), "{err:?}");
    }

    #[tokio::test]
    async fn times_out() {
        let l = bind(0).unwrap();
        let (_tx, rx) = oneshot::channel();
        let err = l.wait(None, rx, Duration::from_millis(50)).await.unwrap_err();
        assert!(matches!(err, LoopbackError::Timeout));
    }

    #[tokio::test]
    async fn cancel_and_dropped_sender_stop() {
        let l = bind(0).unwrap();
        let port = l.port();
        let (tx, rx) = oneshot::channel();
        let wait = tokio::spawn(l.wait(None, rx, Duration::from_secs(10)));
        tx.send(()).unwrap();
        assert!(matches!(wait.await.unwrap(), Err(LoopbackError::Cancelled)));
        // The port is free again.
        drop(bind(port).unwrap());

        let l = bind(0).unwrap();
        let (tx, rx) = oneshot::channel::<()>();
        drop(tx);
        let err = l.wait(None, rx, Duration::from_secs(10)).await.unwrap_err();
        assert!(matches!(err, LoopbackError::Cancelled));
    }

    #[test]
    fn extracts_state_from_authorization_url() {
        assert_eq!(
            state_from_authorization_url("https://as/authorize?client_id=c&state=a%2Bb&x=1").as_deref(),
            Some("a+b")
        );
        assert_eq!(state_from_authorization_url("https://as/authorize?client_id=c"), None);
        assert_eq!(state_from_authorization_url("not a url"), None);
    }

    #[test]
    fn expected_state_is_enforced() {
        assert_eq!(
            parse_request("GET /callback?code=c&state=other HTTP/1.1", Some("want")),
            Route::WrongState
        );
        assert_eq!(
            parse_request("GET /callback?code=c HTTP/1.1", Some("want")),
            Route::BadCallback
        );
        assert!(matches!(
            parse_request("GET /callback?code=c&state=want HTTP/1.1", Some("want")),
            Route::Callback(_)
        ));
    }

    #[tokio::test]
    async fn wrong_state_gets_400_and_listener_keeps_waiting() {
        let l = bind(0).unwrap();
        let port = l.port();
        let (_tx, rx) = oneshot::channel();
        let wait = tokio::spawn(l.wait(Some("want".into()), rx, Duration::from_secs(10)));
        let r = get(port, "/callback?code=evil&state=other").await;
        assert!(r.starts_with("HTTP/1.1 400"), "{r}");
        let r = get(port, "/callback?error=access_denied").await;
        assert!(r.starts_with("HTTP/1.1 400"), "{r}");
        let r = get(port, "/callback?code=good&state=want").await;
        assert!(r.starts_with("HTTP/1.1 200"), "{r}");
        let p = wait.await.unwrap().unwrap();
        assert_eq!(p.code.as_deref(), Some("good"));
    }

    #[tokio::test]
    async fn idle_connection_does_not_delay_callback() {
        let l = bind(0).unwrap();
        let port = l.port();
        let (_tx, rx) = oneshot::channel();
        let wait = tokio::spawn(l.wait(None, rx, Duration::from_secs(30)));
        // Opens a connection and sends nothing (well under READ_TIMEOUT).
        let mut idle = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;

        let started = std::time::Instant::now();
        let r = get(port, "/callback?code=c&state=s").await;
        assert!(r.starts_with("HTTP/1.1 200"), "{r}");
        let p = tokio::time::timeout(Duration::from_secs(2), wait)
            .await
            .expect("callback must not wait for the idle connection")
            .unwrap()
            .unwrap();
        assert_eq!(p.state.as_deref(), Some("s"));
        assert!(started.elapsed() < READ_TIMEOUT);
        // The idle connection was closed when the listener stopped.
        let mut buf = [0u8; 16];
        let n = tokio::time::timeout(Duration::from_secs(2), idle.read(&mut buf))
            .await
            .expect("idle connection must be closed")
            .unwrap_or(0);
        assert_eq!(n, 0);
    }
}
