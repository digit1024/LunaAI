//! Stdio MCP lifecycle tests against a scripted fake server (python3).
//!
//! Covers protocol negotiation (2026-07-28 `server/discover` vs 2025-era
//! `initialize`), the respawn-once fallback, env merging and — most
//! importantly — that no child process (or anything in its process group)
//! outlives disconnect / restart / re-init / failed init / registry drop.
//!
//! Linux-only (`/proc` is used to inspect processes). Tests are skipped
//! (pass trivially, with a note on stderr) when `python3` is unavailable.
#![cfg(target_os = "linux")]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use agentic_loop::mcp_config::MCPConfig;
use agentic_loop::mcp_config::model::MCPServerConfig;
use agentic_loop::mcp_connection::MCPConnection;
use agentic_loop::mcp_servers_registry::MCPServerRegistry;

/// Fake MCP server. argv: <mode> <log file> <marker>.
///
/// Modes:
/// - `modern`       answers `server/discover`; rejects `initialize` with -32022
/// - `modern_slow`  like modern, but sleeps `FAKE_DISCOVER_DELAY`s before answering discover
/// - `legacy`       `server/discover` → -32601 (method not found); `initialize` ok
/// - `legacy_die`   exits on `server/discover`; `initialize` ok
/// - `legacy_hang`  never answers `server/discover`; `initialize` ok
/// - `legacy_nolist` like legacy, but `tools/list` returns an error
/// - `dead`         exits immediately
/// - `mute`         reads stdin but never answers anything (also forced when
///   the file named by `FAKE_MUTE_FILE` exists at start)
///
/// `FAKE_MODE_FILE` (if the file exists at start) overrides the mode with its
/// contents. `FAKE_START_DELAY_FILE` (if it exists at start) makes the server
/// sleep that many seconds before reading stdin (slow restart).
/// `FAKE_ECHO_ENV=A,B` writes `echo A=<value>` lines to stderr. `FAKE_EXTRA_TOOLS=1` also lists `slow`, `quit`, `fail_with_env`.
///
/// Tools: `info` (pid/env JSON), `slow` (answers after `FAKE_SLOW_SECS`
/// (default 2) on its own thread, so calls overlap), `quit` (answers, then exits 0),
/// `fail_with_env` (JSON-RPC error echoing `FAKE_STDERR_TOKEN`).
///
/// With `FAKE_GRANDCHILD=1` it starts a `sleep` grandchild (same process group)
/// that inherits the server's stdio pipes, unless `FAKE_GRANDCHILD_DEVNULL=1`.
/// Every start and received method is appended to the log file.
const FAKE_SERVER: &str = r#"
import sys, json, os, time, subprocess
mode, log, marker = sys.argv[1], sys.argv[2], sys.argv[3]
def L(s):
    with open(log, "a") as f:
        f.write(s + "\n")
L("start %d" % os.getpid())
if os.environ.get("FAKE_MUTE_FILE") and os.path.exists(os.environ["FAKE_MUTE_FILE"]):
    mode = "mute"
if os.environ.get("FAKE_MODE_FILE") and os.path.exists(os.environ["FAKE_MODE_FILE"]):
    mode = open(os.environ["FAKE_MODE_FILE"]).read().strip()
if mode == "dead":
    sys.exit(3)
grand = None
if os.environ.get("FAKE_GRANDCHILD") == "1":
    if os.environ.get("FAKE_GRANDCHILD_DEVNULL") == "1":
        grand = subprocess.Popen(["sleep", "1000"], stdin=subprocess.DEVNULL,
                                 stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    else:
        grand = subprocess.Popen(["sleep", "1000"])
    L("grand %d" % grand.pid)
if os.environ.get("FAKE_START_DELAY_FILE") and os.path.exists(os.environ["FAKE_START_DELAY_FILE"]):
    time.sleep(float(open(os.environ["FAKE_START_DELAY_FILE"]).read().strip()))
for _k in [k for k in os.environ.get("FAKE_ECHO_ENV", "").split(",") if k]:
    sys.stderr.write("echo %s=%s\n" % (_k, os.environ.get(_k, "")))
sys.stderr.write("fake stderr line " + os.environ.get("FAKE_STDERR_TOKEN", "") + "\n")
sys.stderr.write("status: info level, port 8080, mode production, debug true, path /usr/local/bin\n")
sys.stderr.flush()
modern = mode.startswith("modern")
import threading
_lock = threading.Lock()
def send(o):
    with _lock:
        sys.stdout.write(json.dumps(o) + "\n"); sys.stdout.flush()
def res(i, r): send({"jsonrpc": "2.0", "id": i, "result": r})
def err(i, c, m, d=None):
    e = {"code": c, "message": m}
    if d is not None: e["data"] = d
    send({"jsonrpc": "2.0", "id": i, "error": e})
def modernize(r):
    if modern:
        r["resultType"] = "complete"; r["cacheScope"] = "public"; r["ttlMs"] = 0
    return r
for line in sys.stdin:
    try:
        msg = json.loads(line)
    except Exception:
        continue
    m = msg.get("method"); i = msg.get("id")
    L("method %s" % m)
    if i is None or mode == "mute":
        continue
    if m == "server/discover":
        if mode in ("legacy", "legacy_nolist"): err(i, -32601, "method not found")
        elif mode == "legacy_die": sys.exit(1)
        elif mode == "legacy_hang": pass
        else:
            if mode == "modern_slow": time.sleep(float(os.environ.get("FAKE_DISCOVER_DELAY", "11")))
            res(i, {"resultType": "complete", "supportedVersions": ["2026-07-28"],
                    "capabilities": {"tools": {}}, "ttlMs": 0, "cacheScope": "public"})
    elif m == "initialize":
        if modern: err(i, -32022, "unsupported protocol version", {"supported": ["2026-07-28"]})
        else: res(i, {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}},
                      "serverInfo": {"name": "fake-" + mode, "version": "0"}})
    elif m == "tools/list":
        if mode == "legacy_nolist": err(i, -32603, "boom listing")
        else:
            names = ["info"]
            if os.environ.get("FAKE_EXTRA_TOOLS") == "1": names += ["slow", "quit", "fail_with_env"]
            res(i, modernize({"tools": [{"name": n, "description": "d",
                                          "inputSchema": {"type": "object", "properties": {}}} for n in names]}))
    elif m == "tools/call" and (msg.get("params") or {}).get("name") == "quit":
        r = {"content": [{"type": "text", "text": "bye"}]}
        if modern: r["resultType"] = "complete"
        res(i, r)
        L("quit")
        os._exit(0)
    elif m == "tools/call" and (msg.get("params") or {}).get("name") == "slow":
        def _slow(i=i):
            time.sleep(float(os.environ.get("FAKE_SLOW_SECS", "2")))
            r = {"content": [{"type": "text", "text": "slow-done %d" % os.getpid()}]}
            if modern: r["resultType"] = "complete"
            res(i, r)
        threading.Thread(target=_slow, daemon=True).start()
    elif m == "tools/call" and (msg.get("params") or {}).get("name") == "fail_with_env":
        err(i, -32603, "boom: token=" + os.environ.get("FAKE_STDERR_TOKEN", ""))
    elif m == "tools/call":
        info = {"pid": os.getpid(), "grand": grand.pid if grand else None,
                "luna_a": os.environ.get("LUNA_FAKE_A"), "home": os.environ.get("HOME"),
                "has_path": "PATH" in os.environ, "marker": marker}
        r = {"content": [{"type": "text", "text": json.dumps(info)}], "isError": False}
        if modern: r["resultType"] = "complete"
        res(i, r)
    elif m == "ping":
        res(i, {})
    else:
        err(i, -32601, "method not found")
"#;

fn have_python() -> bool {
    std::process::Command::new("python3")
        .arg("-c")
        .arg("pass")
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

macro_rules! require_python {
    () => {
        if !have_python() {
            eprintln!("python3 not available; skipping");
            return;
        }
    };
}

static SEQ: AtomicUsize = AtomicUsize::new(0);

struct Fake {
    log: PathBuf,
    marker: String,
}

impl Fake {
    fn new(tag: &str) -> Self {
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let marker = format!("luna-fake-{}-{}-{}", std::process::id(), tag, n);
        let log = std::env::temp_dir().join(format!("{marker}.log"));
        let _ = std::fs::remove_file(&log);
        Self { log, marker }
    }

    fn config(&self, mode: &str, env: &[(&str, &str)]) -> MCPServerConfig {
        MCPServerConfig {
            command: Some("python3".into()),
            args: vec![
                "-c".into(),
                FAKE_SERVER.into(),
                mode.into(),
                self.log.to_string_lossy().into_owned(),
                self.marker.clone(),
            ],
            env: env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            ..Default::default()
        }
    }

    fn lines(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn pids(&self, kind: &str) -> Vec<i32> {
        let prefix = format!("{kind} ");
        self.lines()
            .iter()
            .filter_map(|l| l.strip_prefix(&prefix).and_then(|p| p.parse().ok()))
            .collect()
    }

    fn methods(&self) -> Vec<String> {
        self.lines()
            .iter()
            .filter_map(|l| l.strip_prefix("method ").map(str::to_string))
            .collect()
    }

    /// Live (non-zombie) processes whose cmdline carries this fake's marker.
    fn live_marked(&self) -> Vec<i32> {
        procs()
            .into_iter()
            .filter(|p| p.state != 'Z' && p.cmdline.contains(&self.marker))
            .map(|p| p.pid)
            .collect()
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.log);
    }
}

struct Proc {
    pid: i32,
    state: char,
    pgrp: i32,
    cmdline: String,
}

fn read_stat(path: &Path) -> Option<(char, i32)> {
    let stat = std::fs::read_to_string(path).ok()?;
    let rest = &stat[stat.rfind(')')? + 2..];
    let mut it = rest.split_whitespace();
    let state = it.next()?.chars().next()?;
    let _ppid = it.next()?;
    let pgrp = it.next()?.parse().ok()?;
    Some((state, pgrp))
}

fn procs() -> Vec<Proc> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir("/proc") else { return out };
    for e in rd.flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<i32>() else { continue };
        let Some((state, pgrp)) = read_stat(&e.path().join("stat")) else { continue };
        let cmdline = std::fs::read(e.path().join("cmdline"))
            .map(|b| String::from_utf8_lossy(&b).replace('\0', " "))
            .unwrap_or_default();
        out.push(Proc { pid, state, pgrp, cmdline });
    }
    out
}

fn alive(pid: i32) -> bool {
    matches!(read_stat(Path::new(&format!("/proc/{pid}/stat"))), Some((s, _)) if s != 'Z')
}

/// Live members of process group `pgid`.
fn group_members(pgid: i32) -> Vec<i32> {
    procs()
        .into_iter()
        .filter(|p| p.pgrp == pgid && p.state != 'Z')
        .map(|p| p.pid)
        .collect()
}

/// Wait (bounded) until none of `pids` is alive and their process groups are
/// empty. Returns survivors (pid list) on timeout.
async fn wait_gone(pids: &[i32], groups: &[i32], within: Duration) -> Vec<i32> {
    let deadline = Instant::now() + within;
    loop {
        let mut survivors: Vec<i32> = pids.iter().copied().filter(|p| alive(*p)).collect();
        for g in groups {
            survivors.extend(group_members(*g));
        }
        survivors.sort();
        survivors.dedup();
        if survivors.is_empty() || Instant::now() >= deadline {
            return survivors;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn info(conn: &MCPConnection) -> serde_json::Value {
    let r = conn.call_tool("info".into(), serde_json::Map::new()).await.expect("call info");
    assert_ne!(r.is_error, Some(true));
    serde_json::from_str(&r.content.first().unwrap().as_text().unwrap().text).unwrap()
}

async fn connect(conn: &mut MCPConnection, within: Duration) {
    tokio::time::timeout(within, async {
        conn.connect().await.expect("connect");
        conn.update_tools().await.expect("tools/list");
    })
    .await
    .expect("connect must not hang");
}

// ---------------------------------------------------------------- protocol

#[tokio::test]
async fn stdio_modern_server_uses_discover_only() {
    require_python!();
    let f = Fake::new("modern");
    let mut conn = MCPConnection::new("m".into(), f.config("modern", &[]));
    connect(&mut conn, Duration::from_secs(10)).await;
    assert_eq!(conn.tools().len(), 1);
    let v = info(&conn).await;
    assert_eq!(v["marker"], f.marker.as_str());
    let methods = f.methods();
    assert_eq!(methods.first().map(String::as_str), Some("server/discover"), "{methods:?}");
    assert!(!methods.iter().any(|m| m == "initialize"), "{methods:?}");
    assert_eq!(f.pids("start").len(), 1, "no respawn expected");
    conn.disconnect().await.unwrap();
}

#[tokio::test]
async fn stdio_legacy_method_not_found_falls_back_in_same_process() {
    require_python!();
    let f = Fake::new("legacy");
    let mut conn = MCPConnection::new("l".into(), f.config("legacy", &[]));
    connect(&mut conn, Duration::from_secs(10)).await;
    info(&conn).await;
    let methods = f.methods();
    assert_eq!(
        &methods[..3],
        ["server/discover", "initialize", "notifications/initialized"],
        "{methods:?}"
    );
    assert_eq!(f.pids("start").len(), 1, "fallback must reuse the process");
    conn.disconnect().await.unwrap();
}

#[tokio::test]
async fn stdio_legacy_dying_on_discover_respawns_once_and_leaves_no_orphans() {
    require_python!();
    let f = Fake::new("legacydie");
    let mut conn = MCPConnection::new(
        "ld".into(),
        f.config("legacy_die", &[("FAKE_GRANDCHILD", "1"), ("FAKE_GRANDCHILD_DEVNULL", "1")]),
    );
    let started = Instant::now();
    connect(&mut conn, Duration::from_secs(15)).await;
    assert!(started.elapsed() < Duration::from_secs(8), "{:?}", started.elapsed());
    let starts = f.pids("start");
    assert_eq!(starts.len(), 2, "exactly one respawn: {:?}", f.lines());
    // Second process got the legacy handshake directly.
    let methods = f.methods();
    assert_eq!(methods, ["server/discover", "initialize", "notifications/initialized", "tools/list"]);
    // The first (dead) process's grandchild must have been reaped with its group.
    let first_grand = f.pids("grand")[0];
    let survivors = wait_gone(&[starts[0], first_grand], &[starts[0]], Duration::from_secs(5)).await;
    assert!(survivors.is_empty(), "orphans from failed first attempt: {survivors:?}");
    let live = info(&conn).await;
    assert_eq!(live["pid"], starts[1]);
    conn.disconnect().await.unwrap();
    let survivors = wait_gone(&[starts[1]], &[starts[1]], Duration::from_secs(5)).await;
    assert!(survivors.is_empty(), "orphans after disconnect: {survivors:?}");
}

/// Regression guard (was a known defect): a legacy server that exits on
/// `server/discover` while a helper subprocess it started still holds the
/// inherited stdio pipes. The client never sees EOF; the connection watches
/// the server process itself, so it notices the exit, kills the group and
/// respawns with `initialize` (~2s) instead of hanging.
#[tokio::test]
async fn stdio_legacy_dying_on_discover_with_pipe_holding_grandchild_is_bounded() {
    require_python!();
    let f = Fake::new("legacydiepipe");
    let mut conn = MCPConnection::new(
        "ldp".into(),
        f.config("legacy_die", &[("FAKE_GRANDCHILD", "1")]),
    );
    let started = Instant::now();
    let res = tokio::time::timeout(Duration::from_secs(45), async {
        conn.connect().await?;
        conn.update_tools().await.map(|_| ())
    })
    .await;
    let elapsed = started.elapsed();
    eprintln!("pipe-holding grandchild: {res:?} after {elapsed:?}; log: {:?}", f.lines());
    let grands = f.pids("grand");
    drop(conn);
    let starts = f.pids("start");
    let mut all = starts.clone();
    all.extend(&grands);
    let survivors = wait_gone(&all, &starts, Duration::from_secs(6)).await;
    assert!(survivors.is_empty(), "survivors: {survivors:?}");
    assert!(res.is_ok(), "stdio connect hung for {elapsed:?} (no bound)");
}

/// Regression guard (was a known defect): a stdio server that never answers
/// anything (wedged at startup) must fail registry init within
/// `STDIO_INIT_TIMEOUT` (60s) instead of blocking it forever.
#[tokio::test]
#[ignore = "slow (~60s): stdio startup is bounded by STDIO_INIT_TIMEOUT. \
            Run with `--ignored stdio_mute_server`."]
async fn stdio_mute_server_init_is_bounded_via_registry() {
    require_python!();
    let f = Fake::new("mute");
    let mut registry = MCPServerRegistry::new();
    let cfg = registry_config(&[("mute", f.config("mute", &[]))]);
    let started = Instant::now();
    let res = tokio::time::timeout(Duration::from_secs(75), registry.initialize_from_config(&cfg)).await;
    eprintln!("mute server: finished={} after {:?}; log: {:?}", res.is_ok(), started.elapsed(), f.lines());
    assert!(res.is_ok(), "registry init still blocked after {:?}", started.elapsed());
    assert!(registry.failed_servers.contains_key("mute"));
}

#[tokio::test]
#[ignore = "slow (~10s): legacy stdio server that never answers server/discover connects after \
            rmcp's 10s Auto probe window. Run with `--ignored stdio_legacy_hanging`."]
async fn stdio_legacy_hanging_on_discover_connects_after_probe_timeout() {
    require_python!();
    let f = Fake::new("legacyhang");
    let mut conn = MCPConnection::new("lh".into(), f.config("legacy_hang", &[]));
    let started = Instant::now();
    connect(&mut conn, Duration::from_secs(20)).await;
    let elapsed = started.elapsed();
    eprintln!("legacy_hang connected in {elapsed:?}");
    assert!(elapsed >= Duration::from_secs(9) && elapsed < Duration::from_secs(14), "{elapsed:?}");
    assert_eq!(f.pids("start").len(), 1, "no respawn expected: {:?}", f.lines());
    info(&conn).await;
    conn.disconnect().await.unwrap();
}

#[tokio::test]
#[ignore = "slow (~22s): 2026-only stdio server slower than the 10s Auto probe rejects the \
            legacy fallback with -32022 → respawn in Discover mode. Run with `--ignored stdio_modern_slow`."]
async fn stdio_modern_slow_server_respawns_in_discover_mode() {
    require_python!();
    let f = Fake::new("modernslow");
    let mut conn = MCPConnection::new(
        "ms".into(),
        f.config("modern_slow", &[("FAKE_DISCOVER_DELAY", "11")]),
    );
    let started = Instant::now();
    connect(&mut conn, Duration::from_secs(40)).await;
    eprintln!("modern_slow connected in {:?}", started.elapsed());
    let starts = f.pids("start");
    assert_eq!(starts.len(), 2, "{:?}", f.lines());
    assert_eq!(info(&conn).await["pid"], starts[1]);
    let survivors = wait_gone(&[starts[0]], &[starts[0]], Duration::from_secs(5)).await;
    assert!(survivors.is_empty(), "first attempt not cleaned up: {survivors:?}");
    conn.disconnect().await.unwrap();
}

#[tokio::test]
async fn stdio_missing_binary_fails_fast_without_retry() {
    let mut conn = MCPConnection::new(
        "missing".into(),
        MCPServerConfig {
            command: Some("definitely-not-a-real-binary-luna-rmcp".into()),
            ..Default::default()
        },
    );
    let started = Instant::now();
    let err = conn.connect().await.err().expect("must fail").to_string();
    assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
    assert!(err.contains("Failed to create stdio transport"), "{err}");
    assert!(!err.contains("auto-negotiation"), "spawn errors must not retry: {err}");
}

#[tokio::test]
async fn stdio_server_exiting_immediately_fails_after_one_retry() {
    require_python!();
    let f = Fake::new("dead");
    let mut conn = MCPConnection::new("dead".into(), f.config("dead", &[]));
    let started = Instant::now();
    let err = tokio::time::timeout(Duration::from_secs(15), conn.connect())
        .await
        .expect("must not hang")
        .err()
        .expect("must fail")
        .to_string();
    eprintln!("dead server error ({:?}): {err}", started.elapsed());
    assert_eq!(f.pids("start").len(), 2, "one retry: {:?}", f.lines());
    assert!(err.contains("after auto-negotiation failed"), "{err}");
    assert!(conn.client().is_none());
    assert!(f.live_marked().is_empty());
}

// ---------------------------------------------------------------- env

#[tokio::test]
async fn stdio_env_overrides_inherited_and_keeps_the_rest() {
    require_python!();
    let f = Fake::new("env");
    let mut conn = MCPConnection::new(
        "env".into(),
        f.config("legacy", &[("LUNA_FAKE_A", "configured"), ("HOME", "/luna-override-home")]),
    );
    connect(&mut conn, Duration::from_secs(10)).await;
    let v = info(&conn).await;
    assert_eq!(v["luna_a"], "configured");
    assert_eq!(v["home"], "/luna-override-home", "configured env must override inherited");
    assert_eq!(v["has_path"], true, "inherited env (PATH) must still be present");
    conn.disconnect().await.unwrap();
}

// ---------------------------------------------------------------- orphans

#[tokio::test]
async fn stdio_disconnect_kills_child_and_process_group() {
    require_python!();
    let f = Fake::new("disc");
    let mut conn = MCPConnection::new("d".into(), f.config("modern", &[("FAKE_GRANDCHILD", "1")]));
    connect(&mut conn, Duration::from_secs(10)).await;
    let pid = f.pids("start")[0];
    let grand = f.pids("grand")[0];
    assert!(alive(pid) && alive(grand));
    assert!(group_members(pid).contains(&grand), "grandchild should share the group");
    let started = Instant::now();
    conn.disconnect().await.unwrap();
    let survivors = wait_gone(&[pid, grand], &[pid], Duration::from_secs(6)).await;
    eprintln!("disconnect cleanup in {:?}", started.elapsed());
    assert!(survivors.is_empty(), "survivors after disconnect: {survivors:?}");
}

#[tokio::test]
async fn stdio_restart_replaces_child_without_orphans() {
    require_python!();
    let f = Fake::new("restart");
    let mut conn = MCPConnection::new("r".into(), f.config("legacy", &[("FAKE_GRANDCHILD", "1")]));
    connect(&mut conn, Duration::from_secs(10)).await;
    let old = f.pids("start")[0];
    let old_grand = f.pids("grand")[0];
    tokio::time::timeout(Duration::from_secs(15), conn.restart())
        .await
        .expect("restart must not hang")
        .expect("restart");
    let starts = f.pids("start");
    assert_eq!(starts.len(), 2);
    assert_eq!(info(&conn).await["pid"], starts[1]);
    let survivors = wait_gone(&[old, old_grand], &[old], Duration::from_secs(6)).await;
    assert!(survivors.is_empty(), "old child survived restart: {survivors:?}");
    conn.disconnect().await.unwrap();
    let survivors = wait_gone(&starts, &[starts[1]], Duration::from_secs(6)).await;
    assert!(survivors.is_empty(), "{survivors:?}");
}

#[tokio::test]
async fn stdio_dropping_connection_without_disconnect_kills_group() {
    require_python!();
    let f = Fake::new("drop");
    let mut conn = MCPConnection::new("x".into(), f.config("modern", &[("FAKE_GRANDCHILD", "1")]));
    connect(&mut conn, Duration::from_secs(10)).await;
    let pid = f.pids("start")[0];
    let grand = f.pids("grand")[0];
    drop(conn);
    let survivors = wait_gone(&[pid, grand], &[pid], Duration::from_secs(6)).await;
    assert!(survivors.is_empty(), "survivors after drop: {survivors:?}");
}

fn registry_config(entries: &[(&str, MCPServerConfig)]) -> MCPConfig {
    let mut cfg = MCPConfig::new();
    cfg.servers = entries
        .iter()
        .map(|(n, c)| (n.to_string(), c.clone()))
        .collect::<HashMap<_, _>>()
        .into_iter()
        .collect();
    cfg
}

#[tokio::test]
async fn registry_reinit_removal_disable_and_drop_leave_no_orphans() {
    require_python!();
    let a = Fake::new("rega");
    let b = Fake::new("regb");
    let c = Fake::new("regc");
    let ca = a.config("modern", &[("FAKE_GRANDCHILD", "1")]);
    let cb = b.config("legacy", &[("FAKE_GRANDCHILD", "1")]);
    let cc = c.config("legacy_die", &[("FAKE_GRANDCHILD", "1"), ("FAKE_GRANDCHILD_DEVNULL", "1")]);
    let mut registry = MCPServerRegistry::new();
    let full = registry_config(&[("a", ca.clone()), ("b", cb.clone()), ("c", cc.clone())]);
    tokio::time::timeout(Duration::from_secs(20), registry.initialize_from_config(&full))
        .await
        .expect("init must not hang")
        .unwrap();
    assert_eq!(registry.servers.len(), 3, "{:?}", registry.failed_servers);

    // Removal: "a" dropped from config.
    let a_pid = a.pids("start")[0];
    let a_grand = a.pids("grand")[0];
    let without_a = registry_config(&[("b", cb.clone()), ("c", cc.clone())]);
    registry.initialize_from_config(&without_a).await.unwrap();
    let s = wait_gone(&[a_pid, a_grand], &[a_pid], Duration::from_secs(6)).await;
    assert!(s.is_empty(), "removed server survived: {s:?}");

    // Disable: "b" disabled.
    let b_pid = b.pids("start")[0];
    let b_grand = b.pids("grand")[0];
    let mut cb_off = cb.clone();
    cb_off.disabled = true;
    let b_disabled = registry_config(&[("b", cb_off), ("c", cc.clone())]);
    registry.initialize_from_config(&b_disabled).await.unwrap();
    let s = wait_gone(&[b_pid, b_grand], &[b_pid], Duration::from_secs(6)).await;
    assert!(s.is_empty(), "disabled server survived: {s:?}");
    assert!(registry.disabled_servers.contains("b"));

    // Registry drop: remaining "c" (respawned once) must go away too.
    let c_pids = c.pids("start");
    let c_grands = c.pids("grand");
    assert_eq!(c_pids.len(), 2);
    drop(registry);
    let mut all = c_pids.clone();
    all.extend(&c_grands);
    let s = wait_gone(&all, &c_pids, Duration::from_secs(6)).await;
    assert!(s.is_empty(), "survivors after registry drop: {s:?}");
    assert!(a.live_marked().is_empty() && b.live_marked().is_empty() && c.live_marked().is_empty());
}

#[tokio::test]
async fn registry_failed_tools_list_releases_child() {
    require_python!();
    let f = Fake::new("nolist");
    let cfg = f.config("legacy_nolist", &[("FAKE_GRANDCHILD", "1")]);
    let mut registry = MCPServerRegistry::new();
    registry
        .initialize_from_config(&registry_config(&[("nl", cfg)]))
        .await
        .unwrap();
    let err = registry.failed_servers.get("nl").expect("must be failed");
    assert!(err.contains("Failed to get tools list"), "{err}");
    let pid = f.pids("start")[0];
    let grand = f.pids("grand")[0];
    let s = wait_gone(&[pid, grand], &[pid], Duration::from_secs(6)).await;
    assert!(s.is_empty(), "half-open child leaked after failed init: {s:?}");
}

/// Regression guard (was a known defect): the registry dropped without an
/// explicit shutdown right before the runtime is torn down. rmcp's own
/// process-group kill on drop is a spawned task that never runs then; the
/// connection's synchronous group SIGKILL in `Drop` must still reap a
/// grandchild that ignores stdin EOF (here `sleep`).
#[test]
fn registry_drop_at_runtime_shutdown_kills_process_group() {
    require_python!();
    let f = Fake::new("rtdrop");
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let mut registry = MCPServerRegistry::new();
        let cfg = registry_config(&[(
            "s",
            f.config("modern", &[("FAKE_GRANDCHILD", "1"), ("FAKE_GRANDCHILD_DEVNULL", "1")]),
        )]);
        registry.initialize_from_config(&cfg).await.unwrap();
        assert_eq!(registry.servers.len(), 1, "{:?}", registry.failed_servers);
        // Dropped at the end of the async block, like ctx at the end of `run`.
    });
    drop(rt);
    let pid = f.pids("start")[0];
    let grand = f.pids("grand")[0];
    let deadline = Instant::now() + Duration::from_secs(5);
    while (alive(pid) || alive(grand)) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    let survivors: Vec<i32> = [pid, grand].into_iter().filter(|p| alive(*p)).collect();
    // Clean up before asserting so a failure doesn't leave processes behind.
    for p in &survivors {
        let _ = std::process::Command::new("kill").arg(p.to_string()).status();
    }
    assert!(survivors.is_empty(), "orphaned after registry drop + runtime shutdown: {survivors:?} (leader {pid}, grandchild {grand})");
}

/// Same as above with a real `npx` launcher (npx → node). Checks whether the
/// node server process survives registry drop + runtime teardown.
#[test]
#[ignore = "integration (npx + network): real npx server, registry dropped at runtime teardown. \
            Run with `--ignored npx_registry_drop_at_runtime_shutdown`."]
fn npx_registry_drop_at_runtime_shutdown_leaves_no_node_process() {
    let marker = format!("luna-npx-marker-{}", std::process::id());
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let pgid = rt.block_on(async {
        let mut registry = MCPServerRegistry::new();
        let cfg = registry_config(&[(
            "everything",
            MCPServerConfig {
                command: Some("npx".into()),
                args: vec![
                    "-y".into(),
                    "@modelcontextprotocol/server-everything@latest".into(),
                    "stdio".into(),
                ],
                env: [("LUNA_TEST_MARKER".to_string(), marker.clone())].into(),
                ..Default::default()
            },
        )]);
        registry.initialize_from_config(&cfg).await.unwrap();
        assert_eq!(registry.servers.len(), 1, "{:?}", registry.failed_servers);
        // Process group of the spawned npx: find processes carrying our marker.
        procs()
            .into_iter()
            .find(|p| {
                std::fs::read(format!("/proc/{}/environ", p.pid))
                    .map(|e| String::from_utf8_lossy(&e).contains(&marker))
                    .unwrap_or(false)
            })
            .map(|p| p.pgrp)
            .expect("spawned npx process")
    });
    drop(rt);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !group_members(pgid).is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    let survivors = group_members(pgid);
    let desc: Vec<String> = procs()
        .into_iter()
        .filter(|p| survivors.contains(&p.pid))
        .map(|p| format!("{} {}", p.pid, p.cmdline))
        .collect();
    for p in &survivors {
        let _ = std::process::Command::new("kill").arg(p.to_string()).status();
    }
    assert!(survivors.is_empty(), "group {pgid} survivors: {desc:?}");
}

// ---------------------------------------------------------------- stage 1b review guards

/// App shutdown path: `MCPServerRegistry::shutdown` closes every server and
/// leaves nothing of their process groups behind (grandchild that ignores
/// stdin EOF included), within its bound.
#[tokio::test]
async fn registry_shutdown_closes_servers_and_kills_groups() {
    require_python!();
    let a = Fake::new("shuta");
    let b = Fake::new("shutb");
    let cfg = registry_config(&[
        ("a", a.config("modern", &[("FAKE_GRANDCHILD", "1"), ("FAKE_GRANDCHILD_DEVNULL", "1")])),
        ("b", b.config("legacy", &[("FAKE_GRANDCHILD", "1")])),
    ]);
    let mut registry = MCPServerRegistry::new();
    registry.initialize_from_config(&cfg).await.unwrap();
    assert_eq!(registry.servers.len(), 2, "{:?}", registry.failed_servers);
    let mut pids = a.pids("start");
    pids.extend(b.pids("start"));
    let mut all = pids.clone();
    all.extend(a.pids("grand"));
    all.extend(b.pids("grand"));
    let started = Instant::now();
    registry.shutdown(Duration::from_secs(7)).await;
    assert!(started.elapsed() < Duration::from_secs(9), "{:?}", started.elapsed());
    assert!(registry.servers.is_empty());
    let survivors = wait_gone(&all, &pids, Duration::from_secs(3)).await;
    assert!(survivors.is_empty(), "survivors after registry shutdown: {survivors:?}");
}

/// Error/stderr redaction for stdio servers covers configured env values and
/// secret-looking args (stderr forwarding itself is unit-tested in
/// `mcp_connection::tests`).
#[tokio::test]
async fn stdio_redaction_covers_env_values_and_secret_args() {
    let cfg = MCPServerConfig {
        command: Some("srv".into()),
        args: vec!["--api-key".into(), "ARGSECRET456".into()],
        env: [("FAKE_STDERR_TOKEN".to_string(), "ENVSECRET123".to_string())].into(),
        ..Default::default()
    };
    let conn = MCPConnection::new("r".into(), cfg);
    let r = conn.redact_message("fake stderr line ENVSECRET123 (--api-key ARGSECRET456)");
    assert!(!r.contains("ENVSECRET123") && !r.contains("ARGSECRET456"), "{r}");
}

/// After a successful connect the negotiated lifecycle is remembered, so a
/// restart of a legacy server that ignores `server/discover` skips rmcp's
/// 10s Auto probe.
#[tokio::test]
#[ignore = "slow (~11s): first connect waits out the 10s Auto probe. \
            Run with `--ignored restart_reuses_negotiated`."]
async fn stdio_restart_reuses_negotiated_lifecycle() {
    require_python!();
    let f = Fake::new("hint");
    let mut conn = MCPConnection::new("h".into(), f.config("legacy_hang", &[]));
    connect(&mut conn, Duration::from_secs(20)).await;
    let started = Instant::now();
    tokio::time::timeout(Duration::from_secs(15), conn.restart())
        .await
        .expect("restart must not hang")
        .expect("restart");
    assert!(started.elapsed() < Duration::from_secs(5), "restart took {:?}", started.elapsed());
    let methods = f.methods();
    // Second process: straight to initialize, no discover probe.
    assert_eq!(
        &methods[methods.len() - 3..],
        ["initialize", "notifications/initialized", "tools/list"],
        "{methods:?}"
    );
    assert_eq!(methods.iter().filter(|m| *m == "server/discover").count(), 1, "{methods:?}");
    info(&conn).await;
    conn.disconnect().await.unwrap();
}

// ---------------------------------------------------------------- stage 1b re-verification (tester)

impl Fake {
    /// Same fake server, started through a shell launcher:
    /// - `exec`:       `sh -c 'exec python3 …'` (launcher replaced by the server)
    /// - `stay`:       `sh -c 'python3 …; true'` (launcher stays alive as the parent)
    /// - `background`: `sh -c 'python3 … &'` (launcher exits at once; the
    ///   server keeps the inherited pipes)
    fn wrapped_config(&self, wrapper: &str, mode: &str, env: &[(&str, &str)]) -> MCPServerConfig {
        let script = match wrapper {
            "exec" => r#"exec python3 -c "$FAKE_SRC" "$@""#,
            "stay" => r#"python3 -c "$FAKE_SRC" "$@"; true"#,
            "background" => r#"exec 3<&0; python3 -c "$FAKE_SRC" "$@" 0<&3 &"#,
            other => panic!("unknown wrapper {other}"),
        };
        let mut env: HashMap<String, String> =
            env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        env.insert("FAKE_SRC".into(), FAKE_SERVER.into());
        MCPServerConfig {
            command: Some("sh".into()),
            args: vec![
                "-c".into(),
                script.into(),
                "sh".into(),
                mode.into(),
                self.log.to_string_lossy().into_owned(),
                self.marker.clone(),
            ],
            env,
            ..Default::default()
        }
    }
}

/// Launchers that keep (or hand over) the server's pipes must not be taken
/// for "server exited during startup": no respawn, one server process, and
/// nothing left after disconnect (the launcher shell included).
#[tokio::test]
async fn stdio_shell_launchers_are_not_misclassified_as_exited() {
    require_python!();
    for wrapper in ["exec", "stay"] {
        for mode in ["modern", "legacy"] {
            let f = Fake::new(&format!("wrap-{wrapper}-{mode}"));
            let mut conn = MCPConnection::new("w".into(), f.wrapped_config(wrapper, mode, &[]));
            let started = Instant::now();
            connect(&mut conn, Duration::from_secs(15)).await;
            let elapsed = started.elapsed();
            let starts = f.pids("start");
            assert_eq!(starts.len(), 1, "{wrapper}/{mode}: respawned: {:?}", f.lines());
            assert!(elapsed < Duration::from_secs(3), "{wrapper}/{mode}: took {elapsed:?}");
            let v = info(&conn).await;
            assert_eq!(v["pid"], starts[0], "{wrapper}/{mode}");
            let mut marked = f.live_marked();
            marked.sort();
            conn.disconnect().await.unwrap();
            let s = wait_gone(&marked, &[], Duration::from_secs(6)).await;
            assert!(s.is_empty(), "{wrapper}/{mode}: survivors {s:?}");
            eprintln!("{wrapper}/{mode}: ok in {elapsed:?}");
        }
    }
}

/// A legacy server behind a non-exec launcher that ignores `server/discover`
/// waits out the 10s Auto probe while the launcher (the process being
/// watched) stays alive: no false "exited", no respawn.
#[tokio::test]
#[ignore = "slow (~10s each): launcher + legacy server ignoring discover. \
            Run with `--ignored stdio_shell_launcher_legacy_hang`."]
async fn stdio_shell_launcher_legacy_hang_waits_probe_without_respawn() {
    require_python!();
    for wrapper in ["exec", "stay"] {
        let f = Fake::new(&format!("wraphang-{wrapper}"));
        let mut conn = MCPConnection::new("wh".into(), f.wrapped_config(wrapper, "legacy_hang", &[]));
        let started = Instant::now();
        connect(&mut conn, Duration::from_secs(25)).await;
        eprintln!("{wrapper}/legacy_hang connected in {:?}", started.elapsed());
        assert_eq!(f.pids("start").len(), 1, "{wrapper}: respawned: {:?}", f.lines());
        conn.disconnect().await.unwrap();
    }
}

/// A launcher that exits immediately and leaves the server running in the
/// background (pipes inherited). Within the 2s grace a fast server still
/// connects; one slower than the grace (legacy ignoring discover) is taken for
/// "exited", its group killed and the `initialize` respawn connects. Reported
/// for information: documents the leader-exit heuristic's limits.
#[tokio::test]
#[ignore = "informational (~4s): backgrounding launcher vs the leader-exit watcher. \
            Run with `--ignored stdio_backgrounding_launcher`."]
async fn stdio_backgrounding_launcher_behaviour() {
    require_python!();
    for mode in ["modern", "legacy", "legacy_hang"] {
        let f = Fake::new(&format!("wrapbg-{mode}"));
        let mut conn = MCPConnection::new("bg".into(), f.wrapped_config("background", mode, &[]));
        let started = Instant::now();
        let res = tokio::time::timeout(Duration::from_secs(30), async {
            conn.connect().await?;
            conn.update_tools().await.map(|_| ())
        })
        .await;
        eprintln!(
            "background/{mode}: {:?} after {:?}; starts={} methods={:?}",
            res.as_ref().map(|r| r.as_ref().map_err(|e| e.to_string())),
            started.elapsed(),
            f.pids("start").len(),
            f.methods()
        );
        let mut marked = f.live_marked();
        marked.sort();
        conn.disconnect().await.ok();
        drop(conn);
        let s = wait_gone(&marked, &[], Duration::from_secs(6)).await;
        assert!(s.is_empty(), "background/{mode}: survivors {s:?}");
        assert!(matches!(res, Ok(Ok(()))), "background/{mode} failed to connect");
    }
}

/// uvx launcher (uv spawns the tool as its child) with a real Python-SDK
/// server: connects without being misclassified, nothing left afterwards.
#[tokio::test]
#[ignore = "integration (uvx + network/cache): `uvx mcp-server-time`. \
            Run with `--ignored stdio_uvx_launcher`."]
async fn stdio_uvx_launcher_connects() {
    let uvx = std::env::var("HOME").map(|h| format!("{h}/.local/bin/uvx")).unwrap_or_default();
    if !Path::new(&uvx).exists() {
        eprintln!("uvx not available; skipping");
        return;
    }
    let marker = format!("luna-uvx-marker-{}", std::process::id());
    let mut conn = MCPConnection::new(
        "time".into(),
        MCPServerConfig {
            command: Some(uvx),
            args: vec!["mcp-server-time".into()],
            env: [("LUNA_TEST_MARKER".to_string(), marker.clone())].into(),
            ..Default::default()
        },
    );
    let started = Instant::now();
    conn.connect_and_list().await.expect("uvx server connects");
    let proto = conn.client().and_then(|c| c.peer_info().map(|i| format!("{:?}", i.protocol_version)));
    eprintln!("uvx mcp-server-time: {:?}, proto {proto:?}, tools {:?}", started.elapsed(),
        conn.tools().iter().map(|t| t.name.to_string()).collect::<Vec<_>>());
    assert!(!conn.tools().is_empty());
    let pids: Vec<i32> = procs()
        .into_iter()
        .filter(|p| {
            p.state != 'Z'
                && std::fs::read(format!("/proc/{}/environ", p.pid))
                    .map(|e| String::from_utf8_lossy(&e).contains(&marker))
                    .unwrap_or(false)
        })
        .map(|p| p.pid)
        .collect();
    assert!(!pids.is_empty());
    conn.disconnect().await.unwrap();
    let s = wait_gone(&pids, &[], Duration::from_secs(6)).await;
    assert!(s.is_empty(), "uvx survivors {s:?}");
}

/// Restart of a server that went mute is bounded (STDIO_INIT_TIMEOUT), and
/// tool calls on OTHER servers made directly through their connection proceed
/// meanwhile (the registry read lock held by `restart_server` doesn't block
/// readers).
#[tokio::test]
#[ignore = "slow (~60s): restart of a mute server. Run with `--ignored restart_of_mute_server`."]
async fn restart_of_mute_server_is_bounded_and_other_connections_proceed() {
    require_python!();
    let a = Fake::new("rmutea");
    let b = Fake::new("rmuteb");
    let mute_file = std::env::temp_dir().join(format!("{}.mute", a.marker));
    let _ = std::fs::remove_file(&mute_file);
    let cfg = registry_config(&[
        ("a", a.config("legacy", &[("FAKE_MUTE_FILE", mute_file.to_str().unwrap())])),
        ("b", b.config("legacy", &[])),
    ]);
    let reg = std::sync::Arc::new(tokio::sync::RwLock::new(MCPServerRegistry::new()));
    reg.write().await.initialize_from_config(&cfg).await.unwrap();
    assert_eq!(reg.read().await.servers.len(), 2);
    std::fs::write(&mute_file, b"").unwrap();

    let r2 = reg.clone();
    let restart = tokio::spawn(async move {
        let started = Instant::now();
        let res = r2.read().await.restart_server("a").await;
        (res.map_err(|e| e.to_string()), started.elapsed())
    });
    tokio::time::sleep(Duration::from_secs(1)).await;
    let mut latencies = Vec::new();
    for _ in 0..3 {
        let t = Instant::now();
        let conn = reg.read().await.servers["b"].clone();
        let r = tokio::time::timeout(Duration::from_secs(10), async {
            conn.read().await.call_tool("info".into(), serde_json::Map::new()).await
        })
        .await
        .expect("call on other server blocked by restart");
        r.expect("call on b");
        latencies.push(t.elapsed());
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let (res, elapsed) = restart.await.unwrap();
    eprintln!("restart(mute a): {res:?} after {elapsed:?}; calls on b: {latencies:?}");
    let _ = std::fs::remove_file(&mute_file);
    assert!(latencies.iter().all(|l| *l < Duration::from_secs(2)), "{latencies:?}");
    assert!(elapsed < Duration::from_secs(66), "restart unbounded: {elapsed:?}");
    let err = res.expect_err("mute server restart must fail");
    assert!(err.contains("Timed out after 60s"), "{err}");
    // The mute child must not be left behind.
    let s = wait_gone(&a.pids("start"), &a.pids("start"), Duration::from_secs(6)).await;
    assert!(s.is_empty(), "mute server survivors {s:?}");
    reg.write().await.shutdown(Duration::from_secs(2)).await;
}

/// Same scenario through the agent loop's locking pattern
/// (`src/agentic/loop_engine.rs`): tool calls take the registry READ lock
/// (`MCPServerRegistry::call_tool(&self)`, previously `&mut self` under the
/// write lock), and the timeout-triggered restart also holds the READ lock.
/// A restart of one wedged server must not block tool calls on the others.
#[tokio::test]
#[ignore = "slow (~60s, waits for the mute server's bounded restart to finish). \
            Run with `--ignored loop_pattern_calls_during_restart`."]
async fn loop_pattern_calls_during_restart_are_not_blocked() {
    require_python!();
    let a = Fake::new("lmutea");
    let b = Fake::new("lmuteb");
    let mute_file = std::env::temp_dir().join(format!("{}.mute", a.marker));
    let _ = std::fs::remove_file(&mute_file);
    let cfg = registry_config(&[
        ("a", a.config("legacy", &[("FAKE_MUTE_FILE", mute_file.to_str().unwrap())])),
        ("b", b.config("legacy", &[])),
    ]);
    let reg = std::sync::Arc::new(tokio::sync::RwLock::new(MCPServerRegistry::new()));
    reg.write().await.initialize_from_config(&cfg).await.unwrap();
    std::fs::write(&mute_file, b"").unwrap();
    let r2 = reg.clone();
    let restart = tokio::spawn(async move { r2.read().await.restart_server("a").await.is_ok() });
    tokio::time::sleep(Duration::from_secs(1)).await;
    let t = Instant::now();
    let r = reg.read().await.call_tool("info".into(), serde_json::Map::new()).await;
    let latency = t.elapsed();
    eprintln!("loop-pattern call on b during restart of a: ok={} after {latency:?}", r.is_ok());
    let _ = restart.await;
    let _ = std::fs::remove_file(&mute_file);
    reg.write().await.shutdown(Duration::from_secs(2)).await;
    assert!(latency < Duration::from_secs(5), "call on other server waited {latency:?} for restart");
}

/// Timeout path: a mute server's process group (grandchild included) is
/// killed when `connect_and_list` hits STDIO_INIT_TIMEOUT.
#[tokio::test]
#[ignore = "slow (~60s). Run with `--ignored mute_timeout_kills_group`."]
async fn stdio_mute_timeout_kills_group() {
    require_python!();
    let f = Fake::new("mutegrp");
    let mut conn = MCPConnection::new("mg".into(), f.config("mute", &[("FAKE_GRANDCHILD", "1")]));
    let started = Instant::now();
    let err = conn.connect_and_list().await.expect_err("must time out").to_string();
    eprintln!("mute: {err} after {:?}", started.elapsed());
    assert!(err.contains("Timed out after 60s"), "{err}");
    let mut all = f.pids("start");
    all.extend(f.pids("grand"));
    let s = wait_gone(&all, &f.pids("start"), Duration::from_secs(5)).await;
    assert!(s.is_empty(), "survivors after timeout: {s:?}");
    assert_eq!(f.pids("start").len(), 1, "a pure timeout must not respawn");
}

/// PGID reuse safety: connections whose server already exited (and was
/// reaped), cleanly disconnected ones, and failed ones must never signal an
/// unrelated process group when disconnected / dropped. Prints every server
/// pid so the run can be cross-checked under `strace -f -e trace=kill`.
#[tokio::test]
async fn pgid_cleanup_never_touches_unrelated_groups() {
    require_python!();
    let mut sentinel = std::process::Command::new("setsid")
        .args(["sleep", "300"])
        .spawn()
        .expect("spawn sentinel");
    let spid = sentinel.id() as i32;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut server_pids = Vec::new();
    for round in 0..3 {
        // (1) server exits on its own while connected, then disconnect + drop.
        let f = Fake::new(&format!("pg-quit-disc-{round}"));
        let mut c = MCPConnection::new("q".into(), f.config("modern", &[]));
        connect(&mut c, Duration::from_secs(10)).await;
        let _ = c.call_tool("quit".into(), serde_json::Map::new()).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let _ = c.disconnect().await;
        drop(c);
        server_pids.push(("quit+disconnect", f.pids("start")));
        // (2) server exits on its own while connected, then drop only.
        let f = Fake::new(&format!("pg-quit-drop-{round}"));
        let mut c = MCPConnection::new("q".into(), f.config("legacy", &[]));
        connect(&mut c, Duration::from_secs(10)).await;
        let _ = c.call_tool("quit".into(), serde_json::Map::new()).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        drop(c);
        server_pids.push(("quit+drop", f.pids("start")));
        // (3) clean disconnect, then drop.
        let f = Fake::new(&format!("pg-clean-{round}"));
        let mut c = MCPConnection::new("c".into(), f.config("modern", &[]));
        connect(&mut c, Duration::from_secs(10)).await;
        c.disconnect().await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        drop(c);
        server_pids.push(("clean", f.pids("start")));
        // (4) failed startup (exits immediately, retried once), then drop.
        let f = Fake::new(&format!("pg-dead-{round}"));
        let mut c = MCPConnection::new("d".into(), f.config("dead", &[]));
        assert!(c.connect().await.is_err());
        tokio::time::sleep(Duration::from_millis(300)).await;
        drop(c);
        server_pids.push(("dead", f.pids("start")));
        // (5) restart then drop.
        let f = Fake::new(&format!("pg-restart-{round}"));
        let mut c = MCPConnection::new("r".into(), f.config("legacy", &[]));
        connect(&mut c, Duration::from_secs(10)).await;
        c.restart().await.unwrap();
        c.disconnect().await.unwrap();
        drop(c);
        server_pids.push(("restart", f.pids("start")));
        // (6) server exits on its own, then restart, disconnect, drop.
        let f = Fake::new(&format!("pg-quit-restart-{round}"));
        let mut c = MCPConnection::new("qr".into(), f.config("legacy", &[]));
        connect(&mut c, Duration::from_secs(10)).await;
        let _ = c.call_tool("quit".into(), serde_json::Map::new()).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        c.restart().await.unwrap();
        c.disconnect().await.unwrap();
        drop(c);
        server_pids.push(("quit+restart", f.pids("start")));
        // (7) server exits on its own inside a registry, then registry shutdown.
        let f = Fake::new(&format!("pg-quit-regshut-{round}"));
        let mut reg = MCPServerRegistry::new();
        reg.initialize_from_config(&registry_config(&[("s", f.config("modern", &[("FAKE_EXTRA_TOOLS", "1")]))])).await.unwrap();
        reg.call_tool("quit".into(), serde_json::Map::new()).await.expect("quit via registry");
        tokio::time::sleep(Duration::from_millis(1500)).await;
        // The fake answers before logging "quit", so check only after the wait.
        assert!(f.lines().iter().any(|l| l == "quit"), "scenario 7 server did not quit");
        reg.shutdown(Duration::from_secs(2)).await;
        drop(reg);
        server_pids.push(("quit+registry-shutdown", f.pids("start")));
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let alive_now = alive(spid);
    eprintln!("sentinel {spid} alive={alive_now}; server pids: {server_pids:?}");
    let _ = sentinel.kill();
    let _ = sentinel.wait();
    assert!(alive_now, "unrelated process group {spid} was signalled");
}

/// Redaction end to end: a configured env secret echoed by the server on
/// stderr (forwarded to the `mcp_stderr` log target) and in a tool error is
/// masked; also prints what benign env values do to ordinary log lines.
#[tokio::test]
async fn stdio_stderr_and_errors_mask_env_secrets_end_to_end() {
    require_python!();
    #[derive(Clone, Default)]
    struct Buf(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Buf {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let buf = Buf::default();
    let writer = buf.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .finish();
    // Keep a second dispatcher alive: with exactly one registered dispatcher
    // tracing-core (callsite.rs, `has_just_one`) computes a callsite's cached
    // interest from the *registering thread's* default only. Other tests in
    // this binary hit the same `mcp_stderr` callsite on threads without a
    // subscriber; if one of them registers it first, its interest is cached as
    // "never" and this test's events are dropped. With two dispatchers the
    // interest is computed across all of them.
    let _second_dispatch = tracing::Dispatch::new(tracing_subscriber::registry());
    let _guard = tracing::subscriber::set_default(subscriber);

    let f = Fake::new("redact");
    let mut conn = MCPConnection::new(
        "red".into(),
        f.config(
            "legacy",
            &[
                ("FAKE_STDERR_TOKEN", "ENVSECRET_e2e_777"),
                ("LOG_LEVEL", "info"),
                ("NODE_ENV", "production"),
                ("DEBUG", "true"),
                ("PORT", "8080"),
                ("EXTRA_PATH", "/usr/local/bin"),
                ("PY", "3.12"),
            ],
        ),
    );
    connect(&mut conn, Duration::from_secs(10)).await;
    let err = conn
        .call_tool("fail_with_env".into(), serde_json::Map::new())
        .await
        .expect_err("tool error")
        .to_string();
    tokio::time::sleep(Duration::from_millis(300)).await;
    conn.disconnect().await.unwrap();
    let logs = String::from_utf8_lossy(&buf.0.lock().unwrap()).to_string();
    let stderr_lines: Vec<&str> = logs.lines().filter(|l| l.contains("mcp_stderr")).collect();
    eprintln!("tool error: {err}");
    for l in &stderr_lines {
        eprintln!("log: {l}");
    }
    assert!(!logs.contains("ENVSECRET_e2e_777"), "secret leaked in logs: {logs}");
    assert!(!err.contains("ENVSECRET_e2e_777"), "secret leaked in error: {err}");
    assert!(stderr_lines.iter().any(|l| l.contains("fake stderr line")), "stderr not forwarded: {logs}");
}

// ---------------------------------------------------------------- stage 1b final polish (tester)

/// Two overlapping calls to the SAME server through the loop's locking
/// pattern (registry read lock) run concurrently: 2 × 2s tool ≈ 2s.
#[tokio::test]
async fn same_server_parallel_tool_calls_run_concurrently() {
    require_python!();
    let f = Fake::new("par");
    let reg = std::sync::Arc::new(tokio::sync::RwLock::new(MCPServerRegistry::new()));
    reg.write()
        .await
        .initialize_from_config(&registry_config(&[("p", f.config("legacy", &[("FAKE_EXTRA_TOOLS", "1")]))]))
        .await
        .unwrap();
    let call = |reg: std::sync::Arc<tokio::sync::RwLock<MCPServerRegistry>>| async move {
        let r = reg.read().await.call_tool("slow".into(), serde_json::Map::new()).await;
        r.expect("slow call")
    };
    let started = Instant::now();
    let (a, b) = tokio::join!(call(reg.clone()), call(reg.clone()));
    let elapsed = started.elapsed();
    eprintln!("2 parallel 2s calls took {elapsed:?}");
    for r in [a, b] {
        assert!(r.content.first().unwrap().as_text().unwrap().text.starts_with("slow-done"));
    }
    assert!(elapsed < Duration::from_millis(3500), "calls were serialized: {elapsed:?}");
    reg.write().await.shutdown(Duration::from_secs(2)).await;
}

/// With `serialize_calls: true`, the same two overlapping calls run one at a
/// time: 2 × 2s tool ≈ 4s.
#[tokio::test]
async fn serialize_calls_runs_same_server_calls_one_at_a_time() {
    require_python!();
    let f = Fake::new("ser");
    let mut cfg = f.config("legacy", &[("FAKE_EXTRA_TOOLS", "1"), ("FAKE_SLOW_SECS", "2")]);
    cfg.serialize_calls = true;
    let reg = std::sync::Arc::new(tokio::sync::RwLock::new(MCPServerRegistry::new()));
    reg.write().await.initialize_from_config(&registry_config(&[("s", cfg)])).await.unwrap();
    let call = |reg: std::sync::Arc<tokio::sync::RwLock<MCPServerRegistry>>| async move {
        let r = reg.read().await.call_tool("slow".into(), serde_json::Map::new()).await;
        r.expect("slow call")
    };
    let started = Instant::now();
    let (a, b) = tokio::join!(call(reg.clone()), call(reg.clone()));
    let elapsed = started.elapsed();
    eprintln!("2 serialized 2s calls took {elapsed:?}");
    for r in [a, b] {
        assert!(r.content.first().unwrap().as_text().unwrap().text.starts_with("slow-done"));
    }
    assert!(elapsed >= Duration::from_millis(3800), "calls overlapped: {elapsed:?}");
    assert!(elapsed < Duration::from_secs(8), "unexpectedly slow: {elapsed:?}");
    reg.write().await.shutdown(Duration::from_secs(2)).await;
}

/// Duplicate tool name on two servers: routing is deterministic — the first
/// server by name ("a") answers, in every fresh registry (whatever the
/// config / connect order) and on every call within one registry.
#[tokio::test]
async fn duplicate_tool_name_resolution() {
    require_python!();
    let mut winners = Vec::new();
    for round in 0..6 {
        let a = Fake::new(&format!("dupa{round}"));
        let b = Fake::new(&format!("dupb{round}"));
        let mut reg = MCPServerRegistry::new();
        // Alternate the config order: must not matter.
        let entries = if round % 2 == 0 {
            vec![("a", a.config("legacy", &[])), ("b", b.config("legacy", &[]))]
        } else {
            vec![("b", b.config("legacy", &[])), ("a", a.config("legacy", &[]))]
        };
        reg.initialize_from_config(&registry_config(&entries)).await.unwrap();
        assert_eq!(reg.servers.len(), 2);
        let who = |r: CallToolResultAlias, a: &Fake| {
            let v: serde_json::Value = serde_json::from_str(&r.content.first().unwrap().as_text().unwrap().text).unwrap();
            if v["marker"] == a.marker.as_str() { "a" } else { "b" }
        };
        let first = who(reg.call_tool("info".into(), serde_json::Map::new()).await.unwrap(), &a);
        for _ in 0..5 {
            let again = who(reg.call_tool("info".into(), serde_json::Map::new()).await.unwrap(), &a);
            assert_eq!(again, first, "resolution not stable within one registry");
        }
        assert_eq!(reg.find_server_for_tool("info").await.as_deref(), Some(first));
        eprintln!("round {round}: winner={first}");
        winners.push(first);
        reg.shutdown(Duration::from_secs(2)).await;
    }
    assert!(winners.iter().all(|w| *w == "a"), "routing not deterministic: {winners:?}");
}

type SharedRegistry = std::sync::Arc<tokio::sync::RwLock<MCPServerRegistry>>;

/// The agent loop's call pattern (`src/agentic/loop_engine.rs`): route under
/// a short registry read lock, clone a call handle under a short connection
/// read lock, then call holding neither. Returns the (server, generation)
/// that received the call (None if it never got dispatched) and the outcome
/// (Err = timed out after `within`).
async fn loop_call(
    reg: &SharedRegistry,
    tool: &str,
    within: Duration,
) -> (Option<(String, u64)>, Result<Result<CallToolResultAlias, String>, ()>) {
    let mut handled_by = None;
    let fut = async {
        let routed = reg.read().await.connection_for_tool(tool);
        let (name, conn) = routed.ok_or_else(|| format!("tool {tool} not found"))?;
        let handle = conn.read().await.call_handle().map_err(|e| e.to_string())?;
        handled_by = Some((name, handle.generation()));
        handle.call_tool(tool.into(), serde_json::Map::new()).await.map_err(|e| e.to_string())
    };
    let outcome = tokio::time::timeout(within, fut).await.map_err(|_| ());
    (handled_by, outcome)
}

/// The loop's timeout handling: restart the handling session only if its
/// generation is unchanged; registry lock held for the lookup only.
async fn loop_restart(reg: &SharedRegistry, server: &str, generation: u64) -> Result<bool, String> {
    let conn = reg.read().await.connection(server).ok_or("server gone")?;
    let mut guard = conn.write().await;
    guard.restart_if_generation(generation).await.map_err(|e| e.to_string())
}

/// B1/B2: while a 5s call is in flight on server `z` and `z`'s connection is
/// write-locked (as during a restart), the tool list, a call on server `b`,
/// and a pending registry write (retry commit) all complete promptly.
#[tokio::test]
async fn inflight_call_and_busy_connection_do_not_block_registry() {
    require_python!();
    let z = Fake::new("blkz");
    let b = Fake::new("blkb");
    let reg: SharedRegistry = std::sync::Arc::new(tokio::sync::RwLock::new(MCPServerRegistry::new()));
    reg.write()
        .await
        .initialize_from_config(&registry_config(&[
            ("z", z.config("legacy", &[("FAKE_EXTRA_TOOLS", "1"), ("FAKE_SLOW_SECS", "5")])),
            ("b", b.config("legacy", &[])),
        ]))
        .await
        .unwrap();
    // `info` is on both; routing picks "b" (first by name).
    assert_eq!(reg.read().await.find_server_for_tool("info").await.as_deref(), Some("b"));

    let r = reg.clone();
    let slow = tokio::spawn(async move { loop_call(&r, "slow", Duration::from_secs(10)).await });
    tokio::time::sleep(Duration::from_millis(500)).await;

    // A registry write (as the retry loop's commit) must not wait for the call.
    let t = Instant::now();
    tokio::time::timeout(Duration::from_secs(1), async { reg.write().await.commit_probe_results(Vec::new()) })
        .await
        .expect("registry write blocked by in-flight call");
    let write_latency = t.elapsed();

    // Hold z's connection write lock (what `restart` holds) for 3s.
    let z_conn = reg.read().await.connection("z").unwrap();
    let busy = tokio::spawn(async move {
        let _g = z_conn.write().await;
        tokio::time::sleep(Duration::from_secs(3)).await;
    });
    tokio::time::sleep(Duration::from_millis(200)).await;

    let t = Instant::now();
    let tools = tokio::time::timeout(Duration::from_secs(1), async { reg.read().await.get_all_tools().await })
        .await
        .expect("get_all_tools blocked")
        .unwrap();
    let list_latency = t.elapsed();
    assert!(tools.iter().any(|t| t.name == "slow") && tools.iter().any(|t| t.name == "info"));
    let enabled_z = reg.read().await.get_all_tools_by_server_name("z").await.unwrap();
    assert_eq!(enabled_z.len(), 4);

    let t = Instant::now();
    let (by, res) = loop_call(&reg, "info", Duration::from_secs(1)).await;
    let call_latency = t.elapsed();
    res.expect("call on b blocked").expect("call on b failed");
    assert_eq!(by.map(|(n, _)| n).as_deref(), Some("b"));

    eprintln!("write {write_latency:?}, tools {list_latency:?}, call on b {call_latency:?}");
    for l in [write_latency, list_latency, call_latency] {
        assert!(l < Duration::from_secs(1), "{l:?}");
    }
    busy.await.unwrap();
    let (by, res) = slow.await.unwrap();
    assert!(res.unwrap().unwrap().content[0].as_text().unwrap().text.starts_with("slow-done"));
    assert_eq!(by.map(|(n, _)| n).as_deref(), Some("z"));
    let conns = reg.write().await.take_connections();
    MCPServerRegistry::shutdown_connections(conns, Duration::from_secs(2)).await;
}

/// B4: two calls on the same session time out concurrently → exactly one
/// restart of that server; a stale generation never restarts again.
#[tokio::test]
async fn concurrent_timeouts_on_same_session_restart_once() {
    require_python!();
    let z = Fake::new("dedupz");
    let reg: SharedRegistry = std::sync::Arc::new(tokio::sync::RwLock::new(MCPServerRegistry::new()));
    reg.write()
        .await
        .initialize_from_config(&registry_config(&[(
            "z",
            z.config("legacy", &[("FAKE_EXTRA_TOOLS", "1"), ("FAKE_SLOW_SECS", "30")]),
        )]))
        .await
        .unwrap();
    let ((by1, r1), (by2, r2)) = tokio::join!(
        loop_call(&reg, "slow", Duration::from_secs(1)),
        loop_call(&reg, "slow", Duration::from_secs(1))
    );
    assert!(r1.is_err() && r2.is_err(), "both calls must time out");
    let (s1, g1) = by1.unwrap();
    let (s2, g2) = by2.unwrap();
    assert_eq!((s1.as_str(), s2.as_str()), ("z", "z"));
    assert_eq!(g1, g2, "same session");
    let (a, b) = tokio::join!(loop_restart(&reg, &s1, g1), loop_restart(&reg, &s2, g2));
    let restarted = [a.unwrap(), b.unwrap()];
    assert_eq!(restarted.iter().filter(|r| **r).count(), 1, "{restarted:?}");
    assert_eq!(z.pids("start").len(), 2, "initial start + exactly one restart");
    assert!(!loop_restart(&reg, "z", g1).await.unwrap(), "stale generation restarted");
    assert_eq!(z.pids("start").len(), 2);
    reg.write().await.shutdown(Duration::from_secs(2)).await;
}

/// B4: the timeout restart targets the server that handled the call, by its
/// recorded generation, even when another server provides the same tool.
#[tokio::test]
async fn timeout_restart_targets_handling_server() {
    require_python!();
    let a = Fake::new("tgta");
    let b = Fake::new("tgtb");
    let env: &[(&str, &str)] = &[("FAKE_EXTRA_TOOLS", "1"), ("FAKE_SLOW_SECS", "30")];
    let reg: SharedRegistry = std::sync::Arc::new(tokio::sync::RwLock::new(MCPServerRegistry::new()));
    reg.write()
        .await
        .initialize_from_config(&registry_config(&[("b", b.config("legacy", env)), ("a", a.config("legacy", env))]))
        .await
        .unwrap();
    let (by, res) = loop_call(&reg, "slow", Duration::from_secs(1)).await;
    assert!(res.is_err(), "call must time out");
    let (server, generation) = by.expect("dispatched");
    assert_eq!(server, "a", "first provider by name handles the call");
    assert!(loop_restart(&reg, &server, generation).await.unwrap());
    assert_eq!(a.pids("start").len(), 2, "handling server restarted");
    assert_eq!(b.pids("start").len(), 1, "other provider untouched");
    // After the restart the new session has a different generation.
    let (by, res) = loop_call(&reg, "info", Duration::from_secs(5)).await;
    res.unwrap().unwrap();
    let (s, g) = by.unwrap();
    assert_eq!(s, "a");
    assert_ne!(g, generation);
    reg.write().await.shutdown(Duration::from_secs(2)).await;
}
type CallToolResultAlias = agentic_loop::mcp::CallToolResult;

/// A remembered Discover lifecycle against a server that now ignores
/// `server/discover` (e.g. downgraded to a legacy build): the hint attempt is
/// abandoned after 15s, then Auto (10s probe) → initialize connects.
#[tokio::test]
#[ignore = "slow (~25s): stale Discover hint fallback. Run with `--ignored stale_discover_hint`."]
async fn stale_discover_hint_falls_back_within_bound() {
    require_python!();
    let f = Fake::new("hintstale");
    let mode_file = std::env::temp_dir().join(format!("{}.mode", f.marker));
    let _ = std::fs::remove_file(&mode_file);
    let mut conn = MCPConnection::new(
        "hs".into(),
        f.config("modern", &[("FAKE_MODE_FILE", mode_file.to_str().unwrap())]),
    );
    connect(&mut conn, Duration::from_secs(10)).await;
    std::fs::write(&mode_file, "legacy_hang").unwrap();
    let started = Instant::now();
    let res = tokio::time::timeout(Duration::from_secs(60), conn.restart()).await;
    let elapsed = started.elapsed();
    let _ = std::fs::remove_file(&mode_file);
    eprintln!("stale Discover hint: {:?} after {elapsed:?}; starts={} methods={:?}",
        res.as_ref().map(|r| r.as_ref().map(|_| ()).map_err(|e| e.to_string())), f.pids("start").len(), f.methods());
    res.expect("restart hung").expect("restart must fall back and connect");
    assert!(elapsed >= Duration::from_secs(24) && elapsed < Duration::from_secs(30), "{elapsed:?}");
    assert_eq!(f.pids("start").len(), 3, "initial + hint attempt + Auto attempt");
    let methods = f.methods();
    assert_eq!(&methods[methods.len() - 3..], ["initialize", "notifications/initialized", "tools/list"]);
    let starts = f.pids("start");
    let s = wait_gone(&starts[..2], &starts[..2], Duration::from_secs(5)).await;
    assert!(s.is_empty(), "earlier attempts left behind: {s:?}");
    conn.disconnect().await.unwrap();
}

// ---------------------------------------------------------------- final follow-up round (tester)

fn slow_restart_file(f: &Fake) -> PathBuf {
    std::env::temp_dir().join(format!("{}.delay", f.marker))
}

/// (1) While a long call runs on `z` AND `z` is really restarting (slow
/// start), the tool list, the server status list (what the HTTP endpoint
/// reads), a registry write and a call on `b` all complete promptly. The
/// in-flight call on the old session ends with an error, not a hang.
#[tokio::test]
async fn real_restart_with_inflight_call_does_not_block_registry_or_other_servers() {
    require_python!();
    let z = Fake::new("rrz");
    let b = Fake::new("rrb");
    let delay = slow_restart_file(&z);
    let _ = std::fs::remove_file(&delay);
    let reg: SharedRegistry = std::sync::Arc::new(tokio::sync::RwLock::new(MCPServerRegistry::new()));
    reg.write()
        .await
        .initialize_from_config(&registry_config(&[
            (
                "z",
                z.config(
                    "legacy",
                    &[("FAKE_EXTRA_TOOLS", "1"), ("FAKE_SLOW_SECS", "20"), ("FAKE_START_DELAY_FILE", delay.to_str().unwrap())],
                ),
            ),
            ("b", b.config("legacy", &[])),
        ]))
        .await
        .unwrap();
    let r = reg.clone();
    let slow = tokio::spawn(async move {
        let t = Instant::now();
        let out = loop_call(&r, "slow", Duration::from_secs(30)).await;
        (out, t.elapsed())
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    // Next start of z takes 4s.
    std::fs::write(&delay, "4").unwrap();
    let gen0 = reg.read().await.connection("z").unwrap().read().await.generation();
    let r = reg.clone();
    let restart = tokio::spawn(async move {
        let t = Instant::now();
        let res = loop_restart(&r, "z", gen0).await;
        (res, t.elapsed())
    });
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert!(!restart.is_finished(), "restart should still be in progress (slow start)");

    let t = Instant::now();
    let tools = tokio::time::timeout(Duration::from_secs(1), async { reg.read().await.get_all_tools().await })
        .await
        .expect("get_all_tools blocked by restart")
        .unwrap();
    let l_tools = t.elapsed();
    // z keeps publishing its last-known list while restarting (calls routed
    // to it wait for the new session); b's `info` is there too.
    assert!(tools.iter().any(|t| t.name == "info"));
    assert!(tools.iter().any(|t| t.name == "slow"), "z mid-restart should keep its last-known tools");

    let t = Instant::now();
    let (statuses, by_server) = tokio::time::timeout(Duration::from_secs(1), async {
        let g = reg.read().await;
        (g.get_all_server_names_and_statuses().await.unwrap(), g.tools_by_server())
    })
    .await
    .expect("status listing blocked by restart");
    let l_status = t.elapsed();
    assert_eq!(statuses.len(), 2);
    assert_eq!(by_server.len(), 2);

    let t = Instant::now();
    tokio::time::timeout(Duration::from_secs(1), async { reg.write().await.commit_probe_results(Vec::new()) })
        .await
        .expect("registry write blocked by restart");
    let l_write = t.elapsed();

    let t = Instant::now();
    let (by, res) = loop_call(&reg, "info", Duration::from_secs(1)).await;
    let l_call = t.elapsed();
    res.expect("call on b blocked").expect("call on b failed");
    assert_eq!(by.unwrap().0, "b");

    eprintln!("during restart: tools {l_tools:?} status {l_status:?} write {l_write:?} call-b {l_call:?}");
    for l in [l_tools, l_status, l_write, l_call] {
        assert!(l < Duration::from_secs(1), "{l:?}");
    }

    let ((by, res), slow_elapsed) = slow.await.unwrap();
    eprintln!("in-flight call on old session: {:?} after {slow_elapsed:?}", res.as_ref().map(|r| r.as_ref().map(|_| ())));
    assert_eq!(by.unwrap().0, "z");
    let err = res.expect("old-session call must not hang until its own timeout").expect_err("old session killed");
    assert!(slow_elapsed < Duration::from_secs(10), "{slow_elapsed:?}");
    eprintln!("old-session call error: {err}");

    let (rr, restart_elapsed) = restart.await.unwrap();
    eprintln!("restart took {restart_elapsed:?}");
    assert!(rr.unwrap(), "restart happened");
    assert!(restart_elapsed >= Duration::from_secs(4));
    // z is back with its tools.
    assert!(reg.read().await.get_all_tools_by_server_name("z").await.unwrap().iter().any(|t| t.name == "slow"));
    let _ = std::fs::remove_file(&delay);
    let pids: Vec<i32> = z.pids("start").into_iter().chain(b.pids("start")).collect();
    reg.write().await.shutdown(Duration::from_secs(2)).await;
    let s = wait_gone(&pids, &pids, Duration::from_secs(5)).await;
    assert!(s.is_empty(), "left behind: {s:?}");
}

/// (3) A CallHandle cloned before a restart fails cleanly (error, no hang,
/// secret-free) afterwards; the next routed call uses the new process.
#[tokio::test]
async fn stale_call_handle_after_restart_fails_cleanly_and_next_call_uses_new_session() {
    require_python!();
    let f = Fake::new("stale");
    let secret = "STALESECRET_abc_123456";
    let mut cfg = f.config("legacy", &[("FAKE_STDERR_TOKEN", secret), ("DB_PASS", "dbpass_stale_99")]);
    cfg.args.push("--api-key=ARGSECRET_stale_42".into());
    let reg: SharedRegistry = std::sync::Arc::new(tokio::sync::RwLock::new(MCPServerRegistry::new()));
    reg.write().await.initialize_from_config(&registry_config(&[("s", cfg)])).await.unwrap();
    let conn = reg.read().await.connection("s").unwrap();
    let stale = conn.read().await.call_handle().unwrap();
    let old_gen = stale.generation();
    let old_pid = info(&*conn.read().await).await["pid"].as_i64().unwrap();
    assert!(loop_restart(&reg, "s", old_gen).await.unwrap());
    let t = Instant::now();
    let res = tokio::time::timeout(Duration::from_secs(5), stale.call_tool("info".into(), serde_json::Map::new()))
        .await
        .expect("stale handle call hung");
    let err = res.expect_err("stale handle must fail").to_string();
    eprintln!("stale handle error after {:?}: {err}", t.elapsed());
    for s in [secret, "dbpass_stale_99", "ARGSECRET_stale_42"] {
        assert!(!err.contains(s), "secret {s} in error: {err}");
    }
    let (by, res) = loop_call(&reg, "info", Duration::from_secs(5)).await;
    let r = res.unwrap().unwrap();
    let v: serde_json::Value = serde_json::from_str(&r.content[0].as_text().unwrap().text).unwrap();
    let (name, g) = by.unwrap();
    assert_eq!(name, "s");
    assert_ne!(g, old_gen);
    assert_ne!(v["pid"].as_i64().unwrap(), old_pid, "next call must hit the new process");
    assert!(!alive(old_pid as i32), "old process still alive");
    reg.write().await.shutdown(Duration::from_secs(2)).await;
}

/// (4) serialize_calls still holds after a restart (the call lock is shared
/// across sessions), and an in-flight serialized call on the old session
/// does not wedge the lock for the new one.
#[tokio::test]
async fn serialize_calls_holds_across_restart() {
    require_python!();
    let f = Fake::new("serrs");
    let mut cfg = f.config("legacy", &[("FAKE_EXTRA_TOOLS", "1"), ("FAKE_SLOW_SECS", "2")]);
    cfg.serialize_calls = true;
    let reg: SharedRegistry = std::sync::Arc::new(tokio::sync::RwLock::new(MCPServerRegistry::new()));
    reg.write().await.initialize_from_config(&registry_config(&[("s", cfg)])).await.unwrap();
    // In-flight serialized call (holds the lock) on the old session.
    let r = reg.clone();
    let old = tokio::spawn(async move { loop_call(&r, "slow", Duration::from_secs(20)).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let g = reg.read().await.connection("s").unwrap().read().await.generation();
    assert!(loop_restart(&reg, "s", g).await.unwrap());
    let (_, old_res) = tokio::time::timeout(Duration::from_secs(5), old).await.expect("old call wedged").unwrap();
    eprintln!("old serialized call: {:?}", old_res.as_ref().map(|r| r.as_ref().map(|_| ())));
    let started = Instant::now();
    let ((_, a), (_, b)) = tokio::join!(
        loop_call(&reg, "slow", Duration::from_secs(15)),
        loop_call(&reg, "slow", Duration::from_secs(15))
    );
    let elapsed = started.elapsed();
    eprintln!("2 serialized 2s calls after restart took {elapsed:?}");
    a.unwrap().unwrap();
    b.unwrap().unwrap();
    assert!(elapsed >= Duration::from_millis(3800), "calls overlapped after restart: {elapsed:?}");
    assert!(elapsed < Duration::from_secs(8), "{elapsed:?}");
    reg.write().await.shutdown(Duration::from_secs(2)).await;
}

/// (5) Shutdown with in-flight calls (and one connection mid-restart):
/// bounded, in-flight calls end with an error, no processes left.
#[tokio::test]
async fn shutdown_with_inflight_calls_is_bounded_and_leaves_no_orphans() {
    require_python!();
    let a = Fake::new("sda");
    let z = Fake::new("sdz");
    let delay = slow_restart_file(&z);
    let _ = std::fs::remove_file(&delay);
    let reg: SharedRegistry = std::sync::Arc::new(tokio::sync::RwLock::new(MCPServerRegistry::new()));
    reg.write()
        .await
        .initialize_from_config(&registry_config(&[
            ("a", a.config("legacy", &[("FAKE_EXTRA_TOOLS", "1"), ("FAKE_SLOW_SECS", "60"), ("FAKE_GRANDCHILD", "1")])),
            ("z", z.config("legacy", &[("FAKE_START_DELAY_FILE", delay.to_str().unwrap())])),
        ]))
        .await
        .unwrap();
    let mut calls = Vec::new();
    for _ in 0..3 {
        let r = reg.clone();
        calls.push(tokio::spawn(async move {
            let t = Instant::now();
            let (_, res) = loop_call(&r, "slow", Duration::from_secs(90)).await;
            (res, t.elapsed())
        }));
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    // z: restart in progress (6s slow start) during shutdown.
    std::fs::write(&delay, "6").unwrap();
    let gz = reg.read().await.connection("z").unwrap().read().await.generation();
    let r = reg.clone();
    let restart = tokio::spawn(async move { loop_restart(&r, "z", gz).await });
    tokio::time::sleep(Duration::from_millis(800)).await;

    let grace = Duration::from_secs(2);
    let t = Instant::now();
    let conns = tokio::time::timeout(Duration::from_millis(500), async { reg.write().await.take_connections() })
        .await
        .expect("take_connections blocked by in-flight calls / restart");
    assert_eq!(conns.len(), 2);
    tokio::time::timeout(grace + Duration::from_secs(3), MCPServerRegistry::shutdown_connections(conns, grace))
        .await
        .expect("shutdown_connections exceeded its bound");
    let shut = t.elapsed();
    eprintln!("shutdown took {shut:?}");
    assert!(shut <= grace + Duration::from_millis(1500), "{shut:?}");
    for c in calls {
        let (res, el) = tokio::time::timeout(Duration::from_secs(5), c).await.expect("in-flight call hung").unwrap();
        eprintln!("in-flight call: {:?} after {el:?}", res.as_ref().map(|r| r.as_ref().map(|_| ()).map_err(|e| e.clone())));
        assert!(res.expect("not a timeout").is_err(), "in-flight call must end with an error");
    }
    let _ = std::fs::remove_file(&delay);
    let rr = tokio::time::timeout(Duration::from_secs(70), restart).await.expect("restart hung").unwrap();
    eprintln!("restart racing shutdown: {rr:?}");
    let mut pids: Vec<i32> = a.pids("start").into_iter().chain(a.pids("grand")).chain(z.pids("start")).collect();
    pids.sort();
    let s = wait_gone(&pids, &pids, Duration::from_secs(5)).await;
    assert!(s.is_empty(), "orphans: {s:?}");
    assert!(a.live_marked().is_empty() && z.live_marked().is_empty());
}

/// (6) End-to-end redaction via forwarded stderr for the new rules:
/// `pass` / passphrase / dsn / private keys and connection-string values are
/// masked (whole); benign values (and PASSTHROUGH / BYPASS_CACHE keys) kept.
#[tokio::test]
async fn stdio_stderr_redaction_new_rules_end_to_end() {
    require_python!();
    #[derive(Clone, Default)]
    struct Buf(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Buf {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let buf = Buf::default();
    let writer = buf.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .finish();
    let _second_dispatch = tracing::Dispatch::new(tracing_subscriber::registry());
    let _guard = tracing::subscriber::set_default(subscriber);

    let secrets: &[(&str, &str)] = &[
        ("DB_PASS", "dbpassVAL1"),
        ("SMTP_PASS", "smtpVAL2xx"),
        ("GPG_PASSPHRASE", "phraseVAL3"),
        ("SENTRY_DSN", "https://abcVAL4@o1.ingest.sentry.io/5"),
        ("SSH_PRIVATE", "privVAL5zz"),
        ("CONN", "Server=db;User=u;Password=pwVAL6;"),
        ("STORAGE", "DefaultEndpointsProtocol=https;AccountName=acct;AccountKey=akVAL7=="),
        ("OTHER_URL", "x;secret=scVAL8"),
        ("API_ENDPOINT", "host;key=kyVAL9"),
    ];
    let benign: &[(&str, &str)] = &[
        ("LOG_LEVEL", "info"),
        ("DEBUG", "true"),
        ("PORT", "8080"),
        ("EXTRA_PATH", "/usr/local/bin"),
        ("DATA_DIR", "/var/lib/thing"),
        ("PASSTHROUGH", "enabledpt"),
        ("BYPASS_CACHE", "yesbypass"),
    ];
    let keys: Vec<&str> = secrets.iter().chain(benign).map(|(k, _)| *k).collect();
    let echo = keys.join(",");
    let mut env: Vec<(&str, &str)> = secrets.iter().chain(benign).copied().collect();
    env.push(("FAKE_ECHO_ENV", &echo));
    let f = Fake::new("redact2");
    let mut conn = MCPConnection::new("red2".into(), f.config("legacy", &env));
    connect(&mut conn, Duration::from_secs(10)).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    conn.disconnect().await.unwrap();
    let logs = String::from_utf8_lossy(&buf.0.lock().unwrap()).to_string();
    let echoed: Vec<&str> = logs.lines().filter(|l| l.contains("mcp_stderr") && l.contains("echo ")).collect();
    for l in &echoed {
        eprintln!("log: {l}");
    }
    assert_eq!(echoed.len(), keys.len(), "not all echo lines forwarded: {logs}");
    for (k, v) in secrets {
        assert!(!logs.contains(v), "{k} value leaked: {logs}");
        // Masked whole: no fragment of the value remains on its line.
        let line = echoed.iter().find(|l| l.contains(&format!("echo {k}="))).unwrap();
        let tail = line.split_once(&format!("echo {k}=")).unwrap().1.trim();
        assert!(!tail.contains("VAL"), "{k} partially masked: {line}");
    }
    for (k, v) in benign {
        let line = echoed.iter().find(|l| l.contains(&format!("echo {k}="))).unwrap();
        assert!(line.contains(&format!("echo {k}={v} server=")), "{k} over-masked: {line}");
    }
    assert!(logs.contains("status: info level, port 8080, mode production, debug true, path /usr/local/bin"),
        "benign stderr line altered: {logs}");
}

// ---------------------------------------------------------------- review round C

/// Outcome of one attempt through the agent loop's current call pattern
/// (`execute_tool_with_retry` in `src/agentic/loop_engine.rs`).
#[derive(Debug)]
#[allow(dead_code)] // fields are read via Debug in assertion messages
enum Attempt {
    Ok(String),
    Failed(String),
    /// Timed out while still queued / waiting for the connection: no restart.
    NotDispatched,
    /// Dispatched, timed out; restart decision taken while holding the permit.
    TimedOut { server: String, generation: u64, restarted: Result<bool, String> },
}

/// Dispatch phase (route, wait for the call permit, fresh handle) bounded by
/// `per_call`; then only the call itself is timed by `per_call`. On a call
/// timeout, `restart_shared` runs while the permit is still held.
async fn loop_attempt(reg: &SharedRegistry, tool: &str, per_call: Duration) -> Attempt {
    let dispatch = async {
        let (name, conn) = reg.read().await.connection_for_tool(tool).ok_or_else(|| format!("{tool} not found"))?;
        // Separate statement: the connection read guard must not be held
        // while waiting for the permit (a restart needs the write lock).
        let permit_source = conn.read().await.call_handle().map_err(|e| e.to_string())?;
        let permit = permit_source.acquire().await;
        let handle = conn.read().await.call_handle().map_err(|e| e.to_string())?;
        Ok::<_, String>((name, permit, handle))
    };
    let (server, permit, handle) = match tokio::time::timeout(per_call, dispatch).await {
        Err(_) => return Attempt::NotDispatched,
        Ok(Err(e)) => return Attempt::Failed(e),
        Ok(Ok(d)) => d,
    };
    let call = handle.call_tool_permitted(&permit, tool.into(), serde_json::Map::new());
    let result = tokio::time::timeout(per_call, call).await;
    match result {
        Ok(Ok(r)) => Attempt::Ok(r.content[0].as_text().unwrap().text.clone()),
        Ok(Err(e)) => Attempt::Failed(e.to_string()),
        Err(_) => {
            let generation = handle.generation();
            let restarted = MCPServerRegistry::restart_shared(reg, &server, Some(generation))
                .await
                .map_err(|e| e.to_string());
            drop(permit);
            Attempt::TimedOut { server, generation, restarted }
        }
    }
}

/// C1: with `serialize_calls`, time spent queued behind another call does
/// not count toward the per-call timeout, and a call that times out while
/// still queued never restarts the server.
#[tokio::test]
async fn serialize_calls_queue_wait_is_not_a_call_timeout() {
    require_python!();
    let f = Fake::new("serq");
    let mut cfg = f.config("legacy", &[("FAKE_EXTRA_TOOLS", "1"), ("FAKE_SLOW_SECS", "3")]);
    cfg.serialize_calls = true;
    let reg: SharedRegistry = std::sync::Arc::new(tokio::sync::RwLock::new(MCPServerRegistry::new()));
    reg.write().await.initialize_from_config(&registry_config(&[("s", cfg)])).await.unwrap();
    let gen0 = reg.read().await.connection("s").unwrap().read().await.generation();

    // B runs 3s; A queued behind it with a 2s per-call timeout → never
    // dispatched, no restart.
    let r = reg.clone();
    let b = tokio::spawn(async move { loop_attempt(&r, "slow", Duration::from_secs(10)).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let a = loop_attempt(&reg, "slow", Duration::from_secs(2)).await;
    assert!(matches!(a, Attempt::NotDispatched), "{a:?}");
    let b = b.await.unwrap();
    assert!(matches!(&b, Attempt::Ok(t) if t.starts_with("slow-done")), "{b:?}");
    let gen1 = reg.read().await.connection("s").unwrap().read().await.generation();
    assert_eq!(gen1, gen0, "server restarted");
    assert_eq!(f.pids("start").len(), 1, "single process start");

    // B again (3s); A queued with a 4s per-call timeout: waits ~2.7s in the
    // queue, then its own 3s call fits the 4s budget → succeeds (~5.7s total).
    let r = reg.clone();
    let b = tokio::spawn(async move { loop_attempt(&r, "slow", Duration::from_secs(10)).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let started = Instant::now();
    let a = loop_attempt(&reg, "slow", Duration::from_secs(4)).await;
    let elapsed = started.elapsed();
    assert!(matches!(&a, Attempt::Ok(t) if t.starts_with("slow-done")), "{a:?} after {elapsed:?}");
    assert!(elapsed > Duration::from_secs(4), "queue wait not observed: {elapsed:?}");
    assert!(matches!(b.await.unwrap(), Attempt::Ok(_)));
    assert_eq!(f.pids("start").len(), 1);
    reg.write().await.shutdown(Duration::from_secs(2)).await;
}

/// C1 (minor): the permit of a timed-out call is held through the restart
/// decision, so the next queued call goes to the new session only.
#[tokio::test]
async fn serialize_calls_next_call_waits_for_restart_decision() {
    require_python!();
    let f = Fake::new("serrd");
    let mut cfg = f.config("legacy", &[("FAKE_EXTRA_TOOLS", "1"), ("FAKE_SLOW_SECS", "30")]);
    cfg.serialize_calls = true;
    let reg: SharedRegistry = std::sync::Arc::new(tokio::sync::RwLock::new(MCPServerRegistry::new()));
    reg.write().await.initialize_from_config(&registry_config(&[("s", cfg)])).await.unwrap();
    let r = reg.clone();
    let first = tokio::spawn(async move { loop_attempt(&r, "slow", Duration::from_secs(1)).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    // Queued behind the wedged call; dispatched after the restart.
    let next = loop_attempt(&reg, "info", Duration::from_secs(15)).await;
    let first = first.await.unwrap();
    let Attempt::TimedOut { generation, restarted, .. } = first else { panic!("{first:?}") };
    assert_eq!(restarted, Ok(true));
    let Attempt::Ok(text) = next else { panic!("{next:?}") };
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    let starts = f.pids("start");
    assert_eq!(starts.len(), 2);
    assert_eq!(v["pid"].as_i64(), Some(starts[1] as i64), "next call must reach the restarted server");
    assert_ne!(reg.read().await.connection("s").unwrap().read().await.generation(), generation);
    reg.write().await.shutdown(Duration::from_secs(2)).await;
}

/// C2: a failed restart moves the server to `failed_servers` (status Failed,
/// retryable), instead of leaving it "connected" with no tools.
#[tokio::test]
async fn failed_restart_marks_server_failed_and_retryable() {
    require_python!();
    use agentic_loop::mcp_servers_registry::model::ServerStatus;
    let f = Fake::new("rsfail");
    let mode_file = std::env::temp_dir().join(format!("{}.mode", f.marker));
    let _ = std::fs::remove_file(&mode_file);
    let config = registry_config(&[("x", f.config("legacy", &[("FAKE_MODE_FILE", mode_file.to_str().unwrap())]))]);
    let reg: SharedRegistry = std::sync::Arc::new(tokio::sync::RwLock::new(MCPServerRegistry::new()));
    reg.write().await.initialize_from_config(&config).await.unwrap();
    assert!(reg.read().await.servers.contains_key("x"));
    // The server's command now exits immediately.
    std::fs::write(&mode_file, "dead").unwrap();
    let res = tokio::time::timeout(Duration::from_secs(30), MCPServerRegistry::restart_shared(&reg, "x", None))
        .await
        .expect("restart unbounded");
    let _ = std::fs::remove_file(&mode_file);
    let err = res.expect_err("restart of a dead server must fail").to_string();
    let g = reg.read().await;
    assert!(!g.servers.contains_key("x"), "still registered as connected");
    assert!(g.find_server_for_tool("info").await.is_none());
    let statuses = g.get_all_server_names_and_statuses().await.unwrap();
    let x = statuses.iter().find(|s| s.server_name == "x").unwrap();
    assert!(matches!(&x.server_status, ServerStatus::Failed(e) if *e == err), "{:?}", x.server_status);
    let retry: Vec<_> = g.retryable_failed(&config).into_iter().map(|(n, _)| n).collect();
    assert_eq!(retry, vec!["x".to_string()]);
    drop(g);
    // And the retry path brings it back once the command works again.
    let probes = MCPServerRegistry::probe_servers(reg.read().await.retryable_failed(&config)).await;
    assert_eq!(reg.write().await.commit_probe_results(probes), vec!["x".to_string()]);
    assert_eq!(reg.read().await.find_server_for_tool("info").await.as_deref(), Some("x"));
    reg.write().await.shutdown(Duration::from_secs(2)).await;
}

// ---------------------------------------------------------------- round C (tester)

/// Outcome of one attempt using the agent loop's two-phase pattern
/// (`src/agentic/loop_engine.rs` `execute_tool_call`): the dispatch phase
/// (route, wait for the call permit, take a handle on the current session)
/// and the call phase are each bounded by `within`.
enum Two {
    Ok(CallToolResultAlias),
    Failed(String),
    NotDispatched,
    TimedOut { server: String, generation: u64, permit: agentic_loop::mcp_connection::CallPermit },
}

async fn loop_call2(reg: &SharedRegistry, tool: &str, within: Duration) -> Two {
    let dispatch = async {
        let routed = reg.read().await.connection_for_tool(tool);
        let (name, conn) = routed.ok_or_else(|| format!("tool {tool} not found"))?;
        let permit_source = conn.read().await.call_handle().map_err(|e| e.to_string())?;
        let permit = permit_source.acquire().await;
        let handle = conn.read().await.call_handle().map_err(|e| e.to_string())?;
        Ok::<_, String>((name, permit, handle))
    };
    match tokio::time::timeout(within, dispatch).await {
        Err(_) => Two::NotDispatched,
        Ok(Err(e)) => Two::Failed(e),
        Ok(Ok((server, permit, handle))) => {
            let call = handle.call_tool_permitted(&permit, tool.into(), serde_json::Map::new());
            match tokio::time::timeout(within, call).await {
                Ok(Ok(r)) => Two::Ok(r),
                Ok(Err(e)) => Two::Failed(e.to_string()),
                Err(_) => Two::TimedOut { server, generation: handle.generation(), permit },
            }
        }
    }
}

fn text_of(r: &CallToolResultAlias) -> String {
    r.content.first().unwrap().as_text().unwrap().text.clone()
}

/// C1: with `serialize_calls`, a call that times out while queued behind a
/// running call is "not dispatched" and causes no restart (generation and
/// process count unchanged). The dispatched call's timeout restarts the
/// server while still holding the permit; a call queued during that restart
/// reaches the NEW process.
#[tokio::test]
async fn serialize_calls_queued_timeout_does_not_restart_and_next_call_hits_new_process() {
    require_python!();
    let f = Fake::new("qto");
    let delay = slow_restart_file(&f);
    let _ = std::fs::remove_file(&delay);
    let mut cfg = f.config(
        "legacy",
        &[("FAKE_EXTRA_TOOLS", "1"), ("FAKE_SLOW_SECS", "30"), ("FAKE_START_DELAY_FILE", delay.to_str().unwrap())],
    );
    cfg.serialize_calls = true;
    let reg: SharedRegistry = std::sync::Arc::new(tokio::sync::RwLock::new(MCPServerRegistry::new()));
    reg.write().await.initialize_from_config(&registry_config(&[("s", cfg)])).await.unwrap();
    let conn = reg.read().await.connection("s").unwrap();
    let gen0 = conn.read().await.generation();
    let old_pid = info(&*conn.read().await).await["pid"].as_i64().unwrap();

    // A: dispatched, will time out after 2s (holds the permit).
    let r = reg.clone();
    let a = tokio::spawn(async move { loop_call2(&r, "slow", Duration::from_secs(2)).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    // B: queued behind A; times out in the dispatch phase.
    let b = loop_call2(&reg, "info", Duration::from_millis(700)).await;
    assert!(matches!(b, Two::NotDispatched), "queued call must be NotDispatched");
    assert_eq!(conn.read().await.generation(), gen0, "queued timeout changed generation");
    assert_eq!(f.pids("start").len(), 1, "queued timeout restarted the server");
    // D: queued behind A (routed while the tools are listed) with a budget
    // long enough to outlast A's timeout + the restart.
    let r = reg.clone();
    let d = tokio::spawn(async move {
        let t = Instant::now();
        (loop_call2(&r, "info", Duration::from_secs(10)).await, t.elapsed())
    });

    let Two::TimedOut { server, generation, permit } = a.await.unwrap() else { panic!("A must time out") };
    assert_eq!((server.as_str(), generation), ("s", gen0));
    assert_eq!(f.pids("start").len(), 1, "no restart before A's decision");
    // Restart decision (slow start: 2s) while holding A's permit, like the loop.
    std::fs::write(&delay, "2").unwrap();
    let r = reg.clone();
    let decision = tokio::spawn(async move {
        let res = MCPServerRegistry::restart_shared(&r, "s", Some(generation)).await;
        drop(permit);
        res
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    // C: a NEW call issued while the restart runs (informational).
    let t = Instant::now();
    let c = loop_call2(&reg, "info", Duration::from_secs(10)).await;
    let c_desc = match &c {
        Two::Ok(r) => format!("Ok({})", text_of(r)),
        Two::Failed(e) => format!("Failed({e})"),
        Two::NotDispatched => "NotDispatched".into(),
        Two::TimedOut { .. } => "TimedOut".into(),
    };
    eprintln!("new call issued during restart -> {c_desc} after {:?}", t.elapsed());
    assert!(decision.await.unwrap().unwrap(), "A's timeout restarted the server");
    let (dres, del) = d.await.unwrap();
    let Two::Ok(dr) = dres else { panic!("queued call D did not complete") };
    let v: serde_json::Value = serde_json::from_str(&text_of(&dr)).unwrap();
    eprintln!("queued D after {del:?}: pid {} (old {old_pid})", v["pid"]);
    assert_ne!(v["pid"].as_i64().unwrap(), old_pid, "queued call hit the old process");
    assert_eq!(f.pids("start").len(), 2, "exactly one restart");
    let _ = std::fs::remove_file(&delay);
    reg.write().await.shutdown(Duration::from_secs(2)).await;
}

/// C1: dropping a call future while it is queued for the permit, or while it
/// holds the permit mid-call, does not leak the permit.
#[tokio::test]
async fn serialize_calls_cancelled_futures_do_not_leak_permit() {
    require_python!();
    let f = Fake::new("leak");
    let mut cfg = f.config("legacy", &[("FAKE_EXTRA_TOOLS", "1"), ("FAKE_SLOW_SECS", "2")]);
    cfg.serialize_calls = true;
    let reg: SharedRegistry = std::sync::Arc::new(tokio::sync::RwLock::new(MCPServerRegistry::new()));
    reg.write().await.initialize_from_config(&registry_config(&[("s", cfg)])).await.unwrap();

    // A holds the permit for ~2s.
    let r = reg.clone();
    let a = tokio::spawn(async move { loop_call2(&r, "slow", Duration::from_secs(10)).await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    // Several queued futures dropped while waiting for the permit.
    for _ in 0..3 {
        let _ = tokio::time::timeout(Duration::from_millis(100), loop_call2(&reg, "info", Duration::from_secs(10))).await;
    }
    let r = reg.clone();
    let queued = tokio::spawn(async move { loop_call2(&r, "info", Duration::from_secs(10)).await });
    let queued2 = tokio::spawn({
        let r = reg.clone();
        async move { loop_call2(&r, "info", Duration::from_secs(10)).await }
    });
    queued2.abort(); // aborted task while queued
    assert!(matches!(a.await.unwrap(), Two::Ok(_)));
    let t = Instant::now();
    assert!(matches!(tokio::time::timeout(Duration::from_secs(3), queued).await.expect("queued call stuck").unwrap(), Two::Ok(_)));
    eprintln!("queued call done {:?} after A", t.elapsed());

    // Future dropped mid-call (holding the permit).
    let _ = tokio::time::timeout(Duration::from_millis(300), loop_call2(&reg, "slow", Duration::from_secs(10))).await;
    // Task aborted mid-call.
    let r = reg.clone();
    let mid = tokio::spawn(async move { loop_call2(&r, "slow", Duration::from_secs(10)).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    mid.abort();
    let _ = mid.await;
    let t = Instant::now();
    let next = loop_call2(&reg, "info", Duration::from_secs(1)).await;
    eprintln!("call after mid-call cancellations: {:?}", t.elapsed());
    assert!(matches!(next, Two::Ok(_)), "permit leaked after mid-call cancellation");
    reg.write().await.shutdown(Duration::from_secs(2)).await;
}

/// C2: a failed restart moves the server to `failed_servers` (status Failed
/// with an error, connection gone, no orphan), it becomes retryable, and the
/// retry path (probe outside the lock + commit) recovers it once the command
/// works again.
#[tokio::test]
async fn failed_restart_marks_server_failed_and_retry_recovers_it() {
    require_python!();
    use agentic_loop::mcp_servers_registry::model::ServerStatus;
    let f = Fake::new("frst");
    let mode_file = std::env::temp_dir().join(format!("{}.mode", f.marker));
    let _ = std::fs::remove_file(&mode_file);
    let config = registry_config(&[(
        "s",
        f.config("legacy", &[("FAKE_MODE_FILE", mode_file.to_str().unwrap()), ("DB_PASS", "dbpass_frst_77")]),
    )]);
    let reg: SharedRegistry = std::sync::Arc::new(tokio::sync::RwLock::new(MCPServerRegistry::new()));
    reg.write().await.initialize_from_config(&config).await.unwrap();
    let gen0 = reg.read().await.connection("s").unwrap().read().await.generation();
    std::fs::write(&mode_file, "dead").unwrap();
    let t = Instant::now();
    let err = MCPServerRegistry::restart_shared(&reg, "s", Some(gen0)).await.expect_err("restart must fail");
    eprintln!("failed restart after {:?}: {err}", t.elapsed());
    assert!(!err.to_string().contains("dbpass_frst_77"));
    {
        let g = reg.read().await;
        assert!(g.connection("s").is_none(), "failed server still registered as connected");
        let st = g.get_all_server_names_and_statuses().await.unwrap();
        let s = st.iter().find(|s| s.server_name == "s").unwrap();
        match &s.server_status {
            ServerStatus::Failed(e) => {
                assert!(!e.is_empty());
                assert!(!e.contains("dbpass_frst_77"));
            }
            other => panic!("expected Failed, got {other:?}"),
        }
        assert_eq!(g.retryable_failed(&config).len(), 1, "failed restart must be retryable");
        assert!(g.find_server_for_tool("info").await.is_none());
    }
    // Calls now fail fast with "not found".
    assert!(matches!(loop_call2(&reg, "info", Duration::from_secs(1)).await, Two::Failed(_)));
    let starts = f.pids("start");
    let s = wait_gone(&starts, &starts, Duration::from_secs(5)).await;
    assert!(s.is_empty(), "left behind after failed restart: {s:?}");

    // Still failing: a retry refreshes the error, stays failed.
    let entries = reg.read().await.retryable_failed(&config);
    let probes = MCPServerRegistry::probe_servers(entries).await;
    assert!(reg.write().await.commit_probe_results(probes).is_empty());
    assert!(reg.read().await.failed_servers.contains_key("s"));

    // Command works again: the retry recovers it.
    std::fs::remove_file(&mode_file).unwrap();
    let entries = reg.read().await.retryable_failed(&config);
    let probes = MCPServerRegistry::probe_servers(entries).await;
    assert_eq!(reg.write().await.commit_probe_results(probes), vec!["s".to_string()]);
    assert!(!reg.read().await.failed_servers.contains_key("s"));
    assert!(matches!(loop_call2(&reg, "info", Duration::from_secs(5)).await, Two::Ok(_)));
    reg.write().await.shutdown(Duration::from_secs(2)).await;
}

/// C3: redaction rules of round C through the public `redact_secrets`.
#[test]
fn redaction_round_c_cases() {
    use agentic_loop::mcp_config::redact::redact_secrets;
    let env = |pairs: &[(&str, &str)]| MCPServerConfig {
        command: Some("srv".into()),
        env: pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        ..Default::default()
    };
    // Sensitive-looking names with benign values: kept.
    let cfg = env(&[("AUTH_ENABLED", "true"), ("SESSION_TIMEOUT", "3600"), ("KEY_FILE", "/etc/x/key.pem"),
                    ("TOKEN_REFRESH", "false"), ("BYPASS", "bypass=1")]);
    let msg = "auth true, session 3600s, key /etc/x/key.pem, refresh false, flag bypass=1";
    assert_eq!(redact_secrets(msg, &cfg), msg);
    // Secret pairs in values (any key): masked whole.
    for v in ["Server=db;Uid=u;Pwd=pwC1xyz;", "https-ish;sig=sigC2xyz", "a;token=tokC3xyz", "x&access_token=atC4xyz",
              "Host=h;Pass=passC5xyz"] {
        let cfg = env(&[("CONN", v)]);
        let r = redact_secrets(&format!("conn: {v} end"), &cfg);
        assert!(!r.contains("C1xyz") && !r.contains("C2xyz") && !r.contains("C3xyz") && !r.contains("C4xyz") && !r.contains("C5xyz"),
            "leaked {v}: {r}");
        assert!(r.contains("conn: ") && r.ends_with(" end"), "{r}");
    }
    // `pass=` only at a pair boundary: `bypass=1` / `nopass=x` not a secret pair.
    let cfg = env(&[("FLAGS", "bypass=1234"), ("OPTS", "mode=nopass=abcd")]);
    let msg = "flags bypass=1234 opts mode=nopass=abcd";
    assert_eq!(redact_secrets(msg, &cfg), msg);
}

/// Informational: values under sensitive keys that are pure digits / booleans
/// / absolute paths are NOT masked by design. Prints what happens to a
/// numeric password so the trade-off is visible.
#[test]
fn redaction_numeric_secret_under_sensitive_key_is_not_masked_informational() {
    use agentic_loop::mcp_config::redact::redact_secrets;
    let cfg = MCPServerConfig {
        command: Some("srv".into()),
        env: [("DB_PASSWORD".to_string(), "86753091".to_string()), ("API_KEY".to_string(), "123456789012345678901234".to_string())].into(),
        ..Default::default()
    };
    let r = redact_secrets("pw=86753091 key=123456789012345678901234", &cfg);
    eprintln!("numeric secrets under sensitive keys -> {r}");
}

/// A call issued while its server is restarting is routed to it (the last
/// known tool list stays published), waits for the restart (within the
/// dispatch bound) and reaches the new session — no instant "tool not found".
#[tokio::test]
async fn call_during_restart_waits_and_reaches_new_session() {
    require_python!();
    let z = Fake::new("cdr");
    let delay = slow_restart_file(&z);
    let _ = std::fs::remove_file(&delay);
    let reg: SharedRegistry = std::sync::Arc::new(tokio::sync::RwLock::new(MCPServerRegistry::new()));
    reg.write()
        .await
        .initialize_from_config(&registry_config(&[("z", z.config("legacy", &[("FAKE_START_DELAY_FILE", delay.to_str().unwrap())]))]))
        .await
        .unwrap();
    std::fs::write(&delay, "2").unwrap();
    let r = reg.clone();
    let restart = tokio::spawn(async move { MCPServerRegistry::restart_shared(&r, "z", None).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    // Mid-restart: z still lists its tools.
    assert_eq!(reg.read().await.find_server_for_tool("info").await.as_deref(), Some("z"));
    let a = loop_attempt(&reg, "info", Duration::from_secs(10)).await;
    let _ = std::fs::remove_file(&delay);
    assert!(restart.await.unwrap().unwrap(), "restart failed");
    let Attempt::Ok(text) = a else { panic!("{a:?}") };
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    let starts = z.pids("start");
    assert_eq!(starts.len(), 2);
    assert_eq!(v["pid"].as_i64(), Some(starts[1] as i64), "call must reach the new session");
    reg.write().await.shutdown(Duration::from_secs(2)).await;
}
