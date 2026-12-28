# Subscription providers (Claude Pro · ChatGPT Plus · Google AI Pro)

> **Google AI Pro/Ultra no longer works here.** Since 18 June 2026 Google
> [doesn't serve](https://developers.google.com/gemini-code-assist/docs/deprecations)
> consumer plans through the Gemini CLI login that `google_ai_pro` uses, so quick
> setup doesn't offer it. Use a Gemini API key instead; `gemini-helium` has a free
> tier. The backend remains for existing Gemini Code Assist Standard/Enterprise seats.

Luna can use your existing **consumer subscriptions** for chat instead of
per-token API keys. These backends speak the same OAuth flows the vendors'
own CLIs use (vendored from [IronClaw](https://github.com/nearai/ironclaw) —
see `subscription_llm/VENDORED.md`):

| Backend name       | Needs                                    | Sign-in on first use            | Token lifetime on this host |
|--------------------|------------------------------------------|---------------------------------|------------------------------|
| `claude_pro`       | Claude Pro/Max login **or** an API key   | none                            | auto-refreshing, indefinite  |
| `chatgpt_plus`     | ChatGPT Plus/Pro                         | device code (phone browser OK)  | auto-refreshing, indefinite  |
| `google_ai_pro`    | Gemini Code Assist Standard/Enterprise   | URL + paste redirect            | auto-refreshing, indefinite  |

Claude's short-lived login token is renewed by Luna itself (see
"Renewing a Claude login" below), so a server no longer needs Claude Code to be
run there. `claude setup-token` (≈1 year) and a plain Anthropic API key
(`sk-ant-api…`) work too.

No `endpoint` is used by these backends (vendor URLs are built in). Embeddings/memory RAG still
need a regular OpenAI-compatible API key — subscription tokens are chat-only.

## Renewing a Claude login (what `claude_pro` reads)

`claude_pro` resolves a credential in this order and logs which one it used
(`credential_source=…`):

1. **preset `api_key`** — either an Anthropic API key (`sk-ant-api…`, sent as
   `x-api-key`, billed per token) or a subscription token (`sk-ant-oat…`, e.g.
   from `claude setup-token`). A pasted subscription token keeps the login
   store's refresh token, so even a stale paste renews itself.
2. **`ANTHROPIC_OAUTH_TOKEN`** environment variable.
3. **The Claude Code login on this host** — `~/.claude/.credentials.json`
   (or `$CLAUDE_CONFIG_DIR`, or the macOS keychain item). Luna reads the
   `refreshToken` there and runs the same grant Claude Code does
   (`POST https://platform.claude.com/v1/oauth/token`), then writes the rotated
   pair back to that file so Claude Code keeps working. Refresh tokens rotate on
   every use, so this write-back is what makes sharing a login safe.
4. **`ANTHROPIC_API_KEY`**, then `env.ANTHROPIC_API_KEY` from
   `~/.claude/settings.json` (the `apiKeyHelper` command is never executed).

Renewal happens *before* a request when the store says the token is expired, and
once mid-flight on a 401. If renewal still fails the turn retries with a
"Subscription login needs refreshing" error — run `claude login` on the host and
the next message picks it up, **no server restart needed** (Luna drops the
cached provider and re-reads the store).

## Setup via quick_setup (recommended)

```bash
cd quick_setup && python -m quick_setup.main
```

Pick one of the two "… (subscription, no API key)" providers. The wizard
detects existing vendor CLI logins (`~/.codex/auth.json`,
`~/.claude/.credentials.json`), explains what
will happen, and for `claude_pro` offers to paste a `setup-token` value.
It writes a preset like:

```toml
[model_presets.luna_chatgpt]
backend = "chatgpt_plus"
model = "default"          # auto-detects the best model your plan allows
max_tokens = 4000
```

## Manual config

```toml
# Claude — no api_key needed if Claude Code is logged in on this host (Luna
# renews that login itself). Alternatives: a `claude setup-token` value, or a
# regular Anthropic API key (billed per token).
[model_presets.luna_claude]
backend = "claude_pro"
model = "claude-sonnet-5-6"
api_key = ""                 # or "sk-ant-oat01-…" / "sk-ant-api03-…"

# ChatGPT — pick "default" to auto-detect, or pin e.g. "gpt-6.2-sol"
[model_presets.luna_chatgpt]
backend = "chatgpt_plus"
model = "default"

# Google — Code Assist Standard/Enterprise seats only
[model_presets.luna_gemini]
backend = "google_ai_pro"
model = "gemini-2.5-flash"
```

Then reference the preset from a profile (`model_preset = "luna_chatgpt"`).

## Sign-in on a headless host (Raspberry Pi / VPS)

None of the flows require a browser **on the host**:

- **ChatGPT** — the best story. On the first message after starting the
  server, it prints:
  ```
  1. Open this URL in any browser:   https://auth.openai.com/codex/device
  2. Enter this code:                XXXX-XXXX
  ```
  Approve on your phone; the session is stored under
  `~/.ironclaw/openai_codex_session.json` (override dir with
  `IRONCLAW_BASE_DIR`) and refreshes itself forever after.
  Alternative: run `codex login` on your laptop and
  `scp ~/.codex/auth.json pi:.codex/auth.json` — Luna reuses and refreshes it.

- **Google** — first message prints an auth URL. Open it anywhere; the
  redirect will "fail" to load on your laptop's localhost, so copy the full
  redirect URL from the address bar and paste it into the terminal.
  Credentials land in `~/.gemini/oauth_creds.json` and auto-refresh.
  Alternative: copy an existing `~/.gemini/oauth_creds.json` from a machine
  where you signed into the Gemini CLI.

- **Claude** — Luna renews the login store by itself, so either of these works:
  - `claude login` on the Pi (run it once from an SSH session with a browser
    hand-off, or `scp ~/.claude/.credentials.json pi:.claude/.credentials.json`
    from a machine where you are signed in). Luna refreshes the pair and writes
    it back.
  - Or run `claude setup-token` once on any machine with a browser (≈1-year
    token) and paste it into the preset `api_key` (above):
  ```ini
  # ~/.config/systemd/user/luna.service.d/claude.conf
  [Service]
  Environment=ANTHROPIC_OAUTH_TOKEN=sk-ant-oat01-...
  ```
  Or point a profile at a normal API key instead (`sk-ant-api03-…` in
  `api_key`, `ANTHROPIC_API_KEY`, or Claude Code's `settings.json`).

## Long-running service notes

- The server does **not** prompt for sign-in at boot; the flow triggers on
  the first chat message of a profile that uses a subscription backend.
  Until you complete it, requests fail with a `Config` error that says what
  to do. A credential that goes stale **later** is different: Luna renews it,
  drops the cached provider, and retries — the next message picks up a
  `claude login` / `codex login` you ran in the meantime.
- 429 / quota windows from the vendors map onto Luna's transient errors, so
  the agentic loop's backoff-and-retry handles them. A hard "quota
  exhausted" surfaces as a rate-limit with a 30 s hint.
- Build note for the Pi: TLS is rustls — `cargo build --release` needs no
  `libssl-dev`.

## Caveats (same as upstream IronClaw)

`chatgpt.com/backend-api/codex` and `cloudcode-pa.googleapis.com/v1internal`
are **private, undocumented endpoints**. Using subscription tokens from
third-party software may violate the providers' terms and can break without
notice. Keep API-key backends configured as a fallback profile.

### Anthropic's client gate (Dec 2026) — how `claude_pro` passes it

Anthropic rejects subscription-token requests that don't look like the
Agent SDK: the API answers `429 rate_limit_error` with an unhelpful
`"message":"Error"` when the **first system block** isn't the Agent SDK
marker sentence. Verified by capturing live Claude Code traffic through a
localhost relay (kept at `tools/cc_capture_proxy.py`) and replay-probing
which fields are load-bearing — the marker alone is the only required
delta; the caller's real system prompt can follow it as block #2. Luna's
vendored copy prepends that marker automatically
(`subscription_llm::anthropic_oauth::AnthropicOAuthProvider::system_blocks`);
upstream IronClaw
predates the gate and fails with a fake-looking 429. Expect maintenance if
Anthropic tightens the gate — the durable fallback is a `claude_cli`
bridge (spawn the real CLI, like OpenClaw) or a plain API-key profile.

## Updating the vendored code

`subscription_llm/VENDORED.md` records the pinned upstream commit and every
local modification; re-diff against `nearai/ironclaw` when refreshing.
`cargo test -p subscription_llm` runs the vendored upstream tests plus the
local renewal / auth-mode suites.
