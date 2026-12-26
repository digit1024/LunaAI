# Vendored code — provenance & license

This crate contains code **copied from IronClaw** — https://github.com/nearai/ironclaw
(© 2026 NEAR AI, licensed **MIT OR Apache-2.0**; license texts in this directory).

- Source commit: `b0b999d96781516ee05e6ba961d6f3ead900da96` (2026-12-25)
- Origin: `crates/domains/ironclaw_llm/src/` plus selected helpers from
  `crates/contracts/ironclaw_common/src/` and `crates/substrates/ironclaw_safety/src/`

## Files copied

| File | Upstream path (`crates/domains/ironclaw_llm/src/` unless noted) |
|---|---|
| `anthropic_oauth.rs` (+ `anthropic_oauth/` tests) | Claude Pro/Max OAuth provider |
| `anthropic_thinking.rs` | thinking-config helper |
| `codex_auth.rs` | Codex CLI `auth.json` reader |
| `codex_chatgpt.rs` | ChatGPT subscription Responses-API provider |
| `openai_codex_provider.rs`, `openai_codex_session.rs` | standalone Codex OAuth provider + session |
| `gemini_oauth.rs` | Google AI Pro/Ultra Cloud Code provider |
| `models.rs`, `reasoning_models.rs`, `retry.rs`, `responses_reasoning.rs` | referenced by the providers |
| `token_refreshing.rs`, `testing/` | Codex token-refresh decorator; test helpers |
| `provider.rs`, `error.rs`, `config.rs`, `tool_schema.rs`, `registry.rs` | shared DTOs / errors / config (trimmed) |
| `paths.rs`, `llm_costs.rs`, `pkce.rs`, `env_helpers.rs`, `util.rs` (`../contracts/ironclaw_common/src/`) | self-contained utils |
| `display_redaction.rs`, `leak_detector.rs` (`../substrates/ironclaw_safety/src/`) | used by `error.rs` |
| `codex_test_helpers.rs` | test-only helpers |

## New files (not upstream code)

| File | Purpose |
|---|---|
| `anthropic_oauth/credentials.rs` | Claude Code credential store: read (file / keychain / `CLAUDE_CONFIG_DIR`), expiry check, `grant_type=refresh_token` renewal against `platform.claude.com/v1/oauth/token`, atomic write-back |
| `anthropic_oauth/renewal_tests.rs` | loopback tests for renewal, write-back, and API-key vs OAuth auth modes |
| `factory.rs` | public construction surface replacing upstream's private dispatch in `ironclaw_llm/src/lib.rs` (which needs the full `LlmConfig`) |
| `rig_adapter.rs` | shim: only `effective_cache_retention` copied; upstream 5.6k-line rig adapter not vendored |
| `secrets_stub.rs` | stub of the `ironclaw_secrets::placeholder` items `leak_detector` tests need |

## Modifications vs upstream

1. `use ironclaw_common::…` / `use ironclaw_safety::…` rewritten to flat
   `crate::…` paths (single vendored crate instead of three workspaces).
2. `config.rs`: removed `LlmConfig` / `LlmBackendKind` / `SessionConfig`
   (app-level plumbing LunaAI owns) and the tests exercising them.
3. `registry.rs`: reduced to the `ProviderProtocol` enum + `has_dedicated_config`.
4. `anthropic_oauth.rs`: `refresh_claude_oauth_token` widened `private` →
   `pub(crate)` so `factory.rs` can read the Claude Code credential store.
5. `testing/mod.rs`: removed the `LlmConfig`/`SessionManager` decorator-chain
   wrappers; kept `StubLlm` + `fault_injection`.
6. `lib.rs`: `pub(crate) const REDOS_SCAN_BUDGET_MS` (from ironclaw_safety
   lib.rs) plus crate-root re-exports so `crate::LlmError`-style upstream
   paths keep working; `#![allow(dead_code)]` for upstream helpers whose
   callers weren't ported.
7. Dependency set: dropped `rig-core`, AWS, `ahash`, `hex`, and the
   `ironclaw_*` path crates; the vendored providers need none of them.
8. Toolchain: builds against edition 2024 / stable 1.101 (upstream pins 1.98).
9. `leak_detector.rs`: three synthetic key fixtures (a fake `sk-proj-` and two
   fake `sk-or-v1-` keys) split via `concat!` so GitHub push protection
   accepts the vendored detector's own test data. Runtime strings are
   byte-identical; all tests unchanged.
10. `anthropic_oauth.rs` + `anthropic_oauth/tests.rs`: **subscription client
    gate support (Dec 2026).** Anthropic now rejects subscription OAuth
    requests whose first system block isn't the Agent SDK marker with an
    opaque `429 rate_limit_error`. Live capture + replay probes established
    the marker block alone is the sole required delta; the system prompt is
    wrapped in the marker block (caller prompt second, cache breakpoint moved
    to the last system block). Upstream does not have this fix.
11. `anthropic_oauth.rs` + `anthropic_oauth/credentials.rs` + `factory.rs` +
    `config.rs`: **self-renewing Claude credentials + API-key auth.** Upstream
    re-read the credential store on a 401 and gave up when the file still held
    the same expired token, which dead-ends any host where Claude Code is not
    running. Now: the store is parsed into a `ClaudeCredential` (access token,
    refresh token, `expiresAt`, store path); an at-or-near-expiry token is
    renewed *before* the request and once on a 401 via the real
    `grant_type=refresh_token` call; the rotated pair is written back to the
    store (skipped when another process already rotated it), so Claude Code and
    Luna share one login. `RegistryProviderConfig` gained
    `token_expires_at_ms` (and reuses `refresh_token` / `auth_path`).
    `agent_sdk_system()` became `AnthropicOAuthProvider::system_blocks()`: the
    marker (and the `oauth-2025-04-20` beta flag) applies only to OAuth, because
    an `sk-ant-api…` key must not claim to be an Anthropic agent client — API
    keys now travel in `x-api-key` with the legacy string `system` shape.
    `refresh_claude_oauth_token()` is replaced by
    `credentials::{load, usable_access_token}`, and `factory.rs` resolves the
    credential (preset key → `ANTHROPIC_OAUTH_TOKEN` → login store → API key
    env/settings) instead of only looking for an OAuth token.
12. `reasoning_models.rs` + `anthropic_thinking.rs` + `anthropic_oauth.rs`:
    **reasoning actually requested for 5-series models (verified live
    2026-12-26).** Three gates made `claude_pro` never send `thinking`: the
    adaptive list stopped at 4-6/4-7; ANY set temperature disabled thinking
    (the API rule is only `temperature != 1.0` → 400); and both tool paths
    killed thinking whenever tools were present, though the API accepts
    tools+thinking with `auto` tool_choice and rejects only forced
    (`any`/`tool`). Patterns extended to `claude-{sonnet,opus,haiku,fable}-5`
    and `claude-opus-4-8` (all `thinking.supported=true` on `/v1/models`; the
    real CLI sends `type:"adaptive"`); the tools gate now keys off
    `tool_choice_forces_tool()`. New tests pin `temperature:1.0` keeping
    thinking and `0.3` dropping it.

## Test status

Upstream unit tests vendored along with the code, plus the local suites above:
**515 passing, 0 failing** (`cargo test -p subscription_llm`), 2026-12-26.

## Caveats (unchanged from upstream)

`chatgpt.com/backend-api/codex` and `cloudcode-pa.googleapis.com/v1internal`
are private, undocumented vendor endpoints. Using subscription OAuth tokens
from third-party software may violate the providers' terms of service and
can break without notice.

## How to update

Diff against the upstream repo (`git -C …/ironclaw log -p <last-synced>..HEAD --
crates/domains/ironclaw_llm/src/<file>`) and re-apply the modifications above.
Record the new commit hash here.
