# Subscription providers (Claude Pro · ChatGPT Plus · Google AI Pro)

Luna can use your existing **consumer subscriptions** for chat instead of
per-token API keys. These backends speak the same OAuth flows the vendors'
own CLIs use (vendored from [IronClaw](https://github.com/nearai/ironclaw) —
see `subscription_llm/VENDORED.md`):

| Backend name       | Needs                                    | Sign-in on first use            | Token lifetime on this host |
|--------------------|------------------------------------------|---------------------------------|------------------------------|
| `claude_pro`       | Claude Pro/Max + `claude setup-token`¹   | none (paste token once)         | ~1 year, then re-run setup-token |
| `chatgpt_plus`     | ChatGPT Plus/Pro                         | device code (phone browser OK)  | auto-refreshing, indefinite  |
| `google_ai_pro`    | Google AI Pro/Ultra                      | URL + paste redirect            | auto-refreshing, indefinite  |

¹ also works by having the `claude` CLI logged in on the same machine, but
its short-lived token only stays fresh while Claude Code actually runs there —
`setup-token` is the right choice for servers.

No `endpoint` is used by these backends (vendor URLs are built in), and
`api_key` is only meaningful for `claude_pro`. Embeddings/memory RAG still
need a regular OpenAI-compatible API key — subscription tokens are chat-only.

## Setup via quick_setup (recommended)

```bash
cd quick_setup && python -m quick_setup.main
```

Pick one of the three "… (subscription, no API key)" providers. The wizard
detects existing vendor CLI logins (`~/.codex/auth.json`,
`~/.claude/.credentials.json`, `~/.gemini/oauth_creds.json`), explains what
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
# Claude — token from `claude setup-token` (or leave api_key="" and rely on
# the ANTHROPIC_OAUTH_TOKEN env var / a local Claude Code login)
[model_presets.luna_claude]
backend = "claude_pro"
model = "claude-sonnet-5-6"
api_key = "sk-ant-oat01-..."

# ChatGPT — pick "default" to auto-detect, or pin e.g. "gpt-5.5"
[model_presets.luna_chatgpt]
backend = "chatgpt_plus"
model = "default"

# Google — model as usual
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

- **Claude** — no interactive flow. Run `claude setup-token` once on any
  machine with a browser (≈1-year token), then give it to the Pi via the
  preset `api_key` (above) or environment:
  ```ini
  # ~/.config/systemd/user/luna-server.service.d/claude.conf
  [Service]
  Environment=ANTHROPIC_OAUTH_TOKEN=sk-ant-oat01-...
  ```

## Long-running service notes

- The server does **not** prompt for sign-in at boot; the flow triggers on
  the first chat message of a profile that uses a subscription backend.
  Until you complete it, requests fail with a `Config` error that says what
  to do.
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
(`subscription_llm::anthropic_oauth::agent_sdk_system`); upstream IronClaw
predates the gate and fails with a fake-looking 429. Expect maintenance if
Anthropic tightens the gate — the durable fallback is a `claude_cli`
bridge (spawn the real CLI, like OpenClaw) or a plain API-key profile.

## Updating the vendored code

`subscription_llm/VENDORED.md` records the pinned upstream commit and every
local modification; re-diff against `nearai/ironclaw` when refreshing.
`cargo test -p subscription_llm` runs the 490 vendored upstream tests.
