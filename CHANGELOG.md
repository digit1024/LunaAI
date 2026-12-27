# Changelog

## 1.0.0 — 2026-12-27

First public release.

**Server** (Rust, `cosmic_llm`)
- HTTP/WebSocket API with api-key auth and per-IP rate limiting
- Conversations in SQLite: streaming chat, search, auto titles, compaction
- Long-term memory: keyword + semantic recall (sqlite-vec embeddings),
  deep-sleep background maintenance, memory browsing/editing from the apps
- Profiles: model preset + tools policy + personas (Luna, Vera, Jude)
- Backends: OpenAI, Anthropic, Gemini, DeepSeek, OpenRouter, Ollama, any
  OpenAI-compatible endpoint; consumer-subscription logins for Claude Pro,
  ChatGPT Plus, and Google AI Pro with self-renewing tokens
- MCP plugins: curated no-key stdio catalog, embedded whitelisted shell and
  clock, remote Streamable HTTP servers with static headers or OAuth 2.1 +
  PKCE, connector gallery, per-profile tool policies, concurrent calls
- Scheduled tasks: once / hourly / daily / weekly / monthly / cron, managed
  over HTTP from any client, runs land in their own chat
- Attachments: text extraction, chunk-indexed semantic search, optional
  vision side-model for text-only models, `@file:` / `@folder:` references
- `spawn_worker` sub-agents with depth and profile-escalation guards

**Clients**
- `luna-thin`: native COSMIC desktop app (selectable text, markdown, history,
  settings, plugin and task management, OAuth sign-in)
- Android (Flutter): chat, full-screen voice mode with barge-in interruption,
  echo cancellation, interruption lock, automatic language, configurable
  STT/TTS providers, 12 colour themes, memories, plugins, scheduled tasks
- Wear OS: voice-first watch app sharing the phone codebase

**Distribution**
- `.deb` packages: luna-ai-server, luna-ai-quick-setup, luna-thin-ui (x86_64)
- Signed release APK for Android
- `luna-quick-setup`: one-shot wizard (provider, persona, server, MCP, memory,
  optional systemd user service)
