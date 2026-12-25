# Remote (HTTP) MCP Servers — Implementation Plan

**Scope agreed:** Streamable HTTP transport only · auth = static headers **and** OAuth · this is a plan, not code.

## 0. Current state (verified)

| Concern | Location | Today |
|---|---|---|
| SDK dependency | `Cargo.toml:108`, `agentic-loop/Cargo.toml:35` | `rust-mcp-sdk = { version = "2", default-features = false, features = ["client", "stdio"] }` |
| User config struct | `src/config/mod.rs:249` | `MCPServerConfig { command: String, args: Vec<String>, env: HashMap }` |
| Engine config struct | `agentic-loop/src/mcp_config/model.rs:5` | identical shape |
| Config glue | `src/server/mod.rs:325` `convert_mcp_config` | round-trips user→engine config **via JSON**, so both structs must serialize identically |
| Transport hard-coded | `agentic-loop/src/mcp_connection/mod.rs:73` | `StdioTransport::create_with_server_launch(...)` |
| Env expansion | `src/config/mod.rs:1172` `expand_env_vars` | expands `command`, `args`, `env` only |
| Downstream usage | `mcp_servers_registry/*` | uses `Arc<dyn McpClient>` — transport-agnostic, **no changes needed** |

**Key insight:** `connect()` builds a concrete client but immediately erases it into
`client: Option<Arc<dyn McpClient + Send + Sync>>`. `update_tools`, `call_tool`, `restart`,
and the whole registry run off that trait object. So switching transport is **local to
`connect()`** — everything after it is already generic.

## 1. SDK capabilities available (rust-mcp-sdk 2.1.0 / rust-mcp-transport 2.0.1)

**Streamable HTTP client** (feature `streamable-http`):
```rust
// returns Arc<ClientRuntime> — same concrete type as stdio create_client
let opts = StreamableTransportOptions {
    mcp_url: url,
    request_options: RequestOptions {
        custom_headers: Option<HashMap<String,String>>,          // static auth headers
        request_header_provider: Option<RequestHeaderProvider>,   // per-request, for rotating tokens
        request_timeout, retry_delay, max_retries, ..default
    },
};
let client = client_runtime::with_transport_options(client_details, opts, handler, None);
client.start().await?;
```
`RequestHeaderProvider = Arc<dyn Fn(&payload:&str) -> Option<HeaderMap> + Send + Sync>` — sync,
per outgoing POST. Use it for live token refresh (see §6).

**OAuth** (feature `auth` = `url` + `jsonwebtoken/aws_lc_rs` + `reqwest`):
```rust
let auth = McpAuthConfig::builder()
    .server_url(url).scope(..).client_id(..).client_secret(..)
    .redirect_uri("http://127.0.0.1:PORT/callback")   // required for auth-code flow
    .client_metadata_url(..)                           // CIMD (preferred)
    .resource(..).application_type("desktop")
    .token_store(Arc<dyn TokenStore>)                  // persistence backend
    .build()?;                                          // -> McpAuthClient

auth.discover_metadata().await?;      // RFC 9728 PRM + authorization-server metadata
auth.register().await?;               // DCR (deprecated by SDK; CIMD preferred)
auth.get_auth_headers().await?;       // HashMap -> "Authorization: Bearer <t>", auto-refreshes
```
- `authenticate()` = **client-credentials** only (non-interactive).
- **Authorization-code + PKCE** (what Claude-style interactive login needs) is manual:
  1. `let pkce = generate_pkce_params();`
  2. `let url = auth.build_authorization_url(&pkce, Some(scope), Some(state)).await?;`
  3. app opens browser, runs a local HTTP listener, captures `?code=..&state=..`
  4. `auth.complete_authorization_code_flow(code, pkce.code_verifier).await?;`
- `TokenStore` trait (default `InMemoryTokenStore`): `get_access_token` / `get_refresh_token` /
  `set_tokens` / `clear` / `needs_refresh`, all keyed by `issuer`. In-memory = you re-login every launch.

## 2. Protocol caveat — RESOLVED (was overstated)

Earlier concern: SDK 2.1.0 speaks stateless MCP `2026-07-28` with no `initialize` handshake, and
"legacy servers requiring init first may reject `tools/list` with `-32602`." **Live probing (see
Compatibility findings below) disproves this for current remote servers**: DeepWiki, Context7,
Cloudflare and browser-use all returned `200 + tools` to the SDK's exact wire. The `-32602` cases are
**old stdio servers** (e.g. `mcp-shell-server`) and **non-MCP HTTP endpoints**, not mainstream hosted
MCP. Keep a clear error for genuinely incompatible endpoints, but do not gate the design on it.

---

## Phase A — Static-header remote servers (shippable first, unblocks most remote MCP)

### A1. Enable features (both Cargo.toml files, keep them identical)
```toml
rust-mcp-sdk = { version = "2", default-features = false,
                 features = ["client", "stdio", "streamable-http"] }
```
Pulls `reqwest`. Do it in `Cargo.toml` **and** `agentic-loop/Cargo.toml`. Run `cargo update -p rust-mcp-sdk`? No — features only; rebuild lock.

### A2. Extend config shape — **backward compatible, JSON-round-trip-safe**
Add optional fields; keep `command` so existing stdio configs parse unchanged. **Change `command` to `Option<String>`** so a remote entry need not carry it. Apply **identically** to both structs (`src/config/mod.rs:249` and `agentic-loop/src/mcp_config/model.rs:5`):
```rust
#[derive(Debug, Deserialize, Clone, Serialize)]
pub struct MCPServerConfig {
    #[serde(default)]
    pub command: Option<String>,          // stdio
    #[serde(default)]
    pub args: Vec<String>,                // stdio
    #[serde(default)]
    pub env: HashMap<String, String>,     // stdio
    #[serde(default)]
    pub url: Option<String>,              // remote
    #[serde(default, rename = "type")]
    pub transport: Option<String>,        // "streamable_http" | absent
    #[serde(default)]
    pub headers: HashMap<String, String>, // remote auth/config headers
}
```
Add a resolver (engine struct) so `connect()` doesn't re-derive it:
```rust
pub enum McpTransport { Stdio, StreamableHttp }
impl MCPServerConfig {
    pub fn transport(&self) -> Result<McpTransport, String> {
        match (self.url.as_deref(), self.command.as_deref()) {
            (Some(_), _) => Ok(McpTransport::StreamableHttp),
            (None, Some(_)) => Ok(McpTransport::Stdio),
            (None, None) => Err("server needs `command` (stdio) or `url` (remote)".into()),
        }
    }
}
```
`url` present ⇒ remote wins. This is the documented precedence.

**Test breakage to fix:** `agentic-loop/src/mcp_config/mod.rs:83,89` assert `.command == "npx"` → update to `.command.as_deref() == Some("npx")`. Same for `sample_config.json` if it stays.

### A3. User config format (Claude-style, documented)
```jsonc
"mcpServers": {
  "local":  { "command": "npx", "args": ["-y", "some/server"], "env": {} },
  "remote": { "type": "streamable_http", "url": "https://api.example.com/mcp",
              "headers": { "Authorization": "Bearer ${env:EXAMPLE_TOKEN}" } }
}
```

### A4. Branch `connect()` on transport
In `agentic-loop/src/mcp_connection/mod.rs:55`, replace the fixed stdio block:
- `debug!` currently logs `command = %self.config.command` → log a transport-appropriate field (`url` vs `command`); handle `Option`.
- Stdio branch: existing `StdioTransport::create_with_server_launch(...)` (unwrap `command`).
- Http branch: build `StreamableTransportOptions` with `mcp_url` + `custom_headers: Some(self.config.headers.clone())` (or `None` if empty), call `client_runtime::with_transport_options(client_details, opts, SimpleClientHandler, None)`.
- Both yield `Arc<ClientRuntime>`; assign to `self.client` as today. Wrap transport errors in `AgenticLoopError::MCPConnectionError` (existing variant — no new error type needed for A).
- Keep the existing `SimpleClientHandler`; its `handle_process_error` (stderr) is stdio-only and simply unused over HTTP — harmless.

### A5. Env expansion for new fields
`src/config/mod.rs:1172 expand_env_vars`: also expand `url` and every `headers` value (tokens live here). `${env:VAR}` mechanism already exists.

### A6. Restart / lifecycle
`restart()` calls `disconnect()` then `connect()`. For HTTP that tears down and rebuilds the
transport — correct behavior, **no change needed** beyond §A4. `disconnect()`'s `shut_down()` is on the trait object, transport-agnostic.

**Gate for Phase A:** a streamable-HTTP config connects, lists tools, calls a tool, restarts. Land this before OAuth.

---

## Phase B — OAuth (the heavy lift)

Interactive OAuth means owning a browser + local callback loop + persistent token store. Split it:

### B1. Enable `auth` feature
```toml
features = ["client", "stdio", "streamable-http", "auth"]
```

### B2. Persistent `TokenStore`
Default `InMemoryTokenStore` forces re-login each launch. Implement a `FileTokenStore` (JSON under the same dir as `mcp_config.json` — `dirs::data_dir()/cosmic_llm/mcp_tokens.json`) keyed by issuer; **prefer OS keyring if a crate is already in the tree** (check, else file with `0600` perms). Implement all 5 trait methods + persist refresh token.

### B3. Per-server auth config
Extend config with an optional `auth` block (serde default) so it survives the JSON round-trip:
```rust
#[derive(Debug, Default, Deserialize, Clone, Serialize)]
pub struct McpAuthConfigJson {
    #[serde(default)] pub client_id: Option<String>,
    #[serde(default)] pub scope: Option<String>,
    #[serde(default)] pub redirect_uri: Option<String>,   // else default to 127.0.0.1 loopback
    #[serde(default)] pub client_metadata_url: Option<String>, // CIMD
    #[serde(default)] pub use_client_credentials: bool,   // non-interactive path
}
// add: #[serde(default)] pub auth: Option<McpAuthConfigJson>
```
(`client_secret` from env only, `${env:..}`, never committed.)

### B4. Non-interactive path first (low risk)
For servers supporting client-credentials: build `McpAuthClient`, `discover_metadata()`,
`authenticate()`, then `get_auth_headers()` → feed into `custom_headers` in §A4's http branch.
No browser. Ship this before the interactive flow.

### B5. Interactive authorization-code + PKCE flow
Needs a loopback HTTP server + browser open. Design as a module `mcp_connection/oauth_flow.rs`:
1. Reserve a `127.0.0.1:0` listener; `redirect_uri` = its callback path.
2. `generate_pkce_params()`; store `state`.
3. `build_authorization_url(...)`; open browser (`webbrowser` crate) or **emit the URL to the UI** for the user to click (fits the thin-client model in `luna_thin_ui`).
4. Await callback, validate `state`, extract `code`.
5. `complete_authorization_code_flow(code, code_verifier)`.
6. Persist via `FileTokenStore`.
7. Hand headers to the transport (B6).

**Decision needed:** who owns the browser UX — CLI auto-open vs. surface-URL-to-UI. Given `luna_thin_ui`, surfacing the URL is likely the fit; confirm.

### B6. Live token refresh over a long-lived connection
`custom_headers` is frozen at build time. Two options:
- **Simple:** on a `401`/auth error surfaced from `call_tool`, mark server failed and `restart()` → §B5 re-auth. Fewer moving parts; a call hiccups.
- **Seamless:** use `request_header_provider` (per-POST hook). It's **sync**, but `get_auth_headers` is **async** — so cache the current token in an `Arc<RwLock<Option<String>>>` refreshed on a timer/background task, and have the provider read the cache (never block). More code; use only if mid-session expiry is common.
Recommend starting with **Simple**; upgrade to Seamless if refresh churn shows up.

---

## Compatibility findings (probed live, 2026-12-24)

Verified with a byte-faithful reproduction of `rust-mcp-sdk` 2.1.0's streamable client wire:
`POST`, header `mcp-protocol-version: 2026-07-28` + `mcp-method: tools/list`, body
`tools/list` with `_meta` = `{io.modelcontextprotocol/protocolVersion, clientCapabilities, clientInfo}`,
**no `initialize` handshake**.

**Protocol is NOT the blocker. `2026-07-28` stateless works as-is against real servers:**
- `mcp.deepwiki.com/mcp` → **200 + tools**, no auth
- `mcp.context7.com/mcp` → **200 + tools**, no auth
- `docs.mcp.cloudflare.com/mcp` → **200 + tools**, no auth
- `api.browser-use.com/v3/mcp` → **200 + tools** (needs key to call, but list is open)

⚠️ My first crude probe (bare `tools/list`, no `_meta`/no `mcp-method` header) got 400s from these;
the SDK always injects `_meta` + `Mcp-Method` (`client_runtime.rs:181`, `standard_header_provider`), so
ignore any "-32602 on 2026-07-28" worry from §2 — those were probe artifacts. **Update §2.**

**Auth IS the gate — three tiers:**

| Tier | Meaning | Servers (probed) | Unlocked by |
|---|---|---|---|
| **No auth** | works the instant Phase A ships | DeepWiki, Context7, Cloudflare (docs), browser-use (list) | **Phase A** |
| **Static bearer/token** | `Authorization: Bearer <key>` in the config's `headers` | Apify (API token), PostHog (PAT), Stripe (secret key), Slack-style | **Phase A** (`headers` field) |
| **OAuth** | returns 401 + `resource_metadata`; needs auth-code+PKCE | GitHub Copilot, Notion, Linear, Atlassian, Figma, Supabase, Neon, Vercel, Zapier, PayPal, GitLab, Monday, ElevenLabs, Cloudflare (observability) | **Phase B** |

**Phase B is easier than feared for these servers** — every probed OAuth server advertises:
- `grant_types`: `authorization_code` + `refresh_token`
- **`registration_endpoint` present → Dynamic Client Registration (DCR) works**, so **no manual
  pre-registration of a `client_id`** is required; the SDK's `register()` path (deprecated-but-functional) applies.
- PKCE `S256` (GitLab also `plain`; Supabase also `plain`).
- GitHub & Stripe's `/.well-known/oauth-authorization-server` returned 404 at that exact path — their
  AS metadata lives elsewhere (GitHub uses `github.com/login/oauth/...`, Stripe uses `access.stripe.com/mcp` docs);
  discover via the resource's `resource_metadata` URL rather than hard-coding.

**Practical sequencing consequence:** Phase A (static `headers`) already unlocks a large, genuinely
useful set — the no-auth trio + Apify/PostHog/Stripe keys. Ship A, validate against DeepWiki/Context7
(no key needed) in CI, then OAuth for the SaaS accounts.

## Phase C — Plumbing, tests, docs

### C1. Server/UI surface
- `src/server/mod.rs:325` `convert_mcp_config` needs **no change** (JSON round-trip carries new fields automatically once both structs match).
- Audit the MCP status/config UI (search `luna_thin_ui` for mcp) to display transport type and an "Authorize" affordance for OAuth servers.

### C2. Validation & errors
- `transport()` resolver error when neither `command` nor `url` present → map into init flow so the server lands in `failed_servers` with a clear message (registry already stores these).
- Optional: pre-validate config on load.

### C3. Tests
- Unit: config parses stdio (no `url`) and remote (with `url`), `transport()` precedence, `${env:}` in `url`/`headers`.
- Integration (gated `#[ignore]`, mirror existing style): point at a real `@modelcontextprotocol/server-everything` HTTP or a local streamable server; assert tools/list + a call.
- OAuth: unit-test `FileTokenStore` round-trip; the interactive flow is hard to auto-test — test the non-interactive client-credentials path against a fake token endpoint (`httpmock`/wiremock if already available).

### C4. Docs
Update any MCP config docs with the remote + auth schema and the protocol-version caveat (§2).

## Suggested PR sequence
1. **PR#1 (Phase A):** features + config struct + `transport()` resolver + `connect()` branch + env expansion + test fixes. → static-header remote servers work.
2. **PR#2 (B1–B4):** `auth` feature + `FileTokenStore` + client-credentials (non-interactive).
3. **PR#3 (B5–B6):** interactive auth-code + PKCE (loopback + browser/URL-surface) + refresh strategy.
4. **PR#4 (C):** UI affordances, remaining tests, docs.

## Open decisions (now grounded in the tree)
- **Token persistence:** `keyring` is **not** currently a dependency; `reqwest` 0.13 already is. Default to the file-backed `FileTokenStore` (`0600`, no new dep). Add `keyring` only if the user wants OS-secure storage (extra dependency).
- **Interactive OAuth UX:** `webbrowser = "1.2.4"` **is** already a `luna_thin_ui` dependency, and there's a dedicated MCP page (`luna_thin_ui/src/ui/pages/mcp_servers.rs`) rendering `MCPServerInfo`/`MCPServerStatus`. The client is where the browser lives, not `agentic-loop`/server. So: server exposes "needs auth" status → thin UI opens the `build_authorization_url` URL with `webbrowser`. This confirms §B5's surface-URL-to-UI approach and gives a natural place for an **Authorize** button per server.
- **Refresh:** simple restart-on-401 (recommended) vs per-request header provider.

## UI integration notes (Phase C1)
- `MCPServerStatus` DTO (`luna_thin_ui/src/server/dto.rs:305`) currently has `Connected` / `Failed`. Add a `NeedsAuth` variant so OAuth servers render an actionable state, and wire an "Authorize" action → server starts §B5 flow → returns URL → UI opens browser.
