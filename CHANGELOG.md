# Changelog

## Unreleased

## 1.0.3 — 2026-12-31

- **Mobile 1.0.3: Luna can use the phone.** Off until you turn it on under Settings
  > Phone control. She can set alarms and timers, open apps, maps and web pages
  (these after a question), and prepare calls, messages and calendar entries. If
  you allow it one by one, she can also look up contacts, the calendar, the
  notifications shown and where you are. It works for messages sent from that phone and needs this
  version of the server; a tools policy that lists its tools needs `phone` and
  `phone_read`. See `docs/phone_tools.md`
- **Mobile 1.0.3: Luna can be the phone's digital assistant.** Choose her under
  Settings > Phone assistant. The assistant gesture, for example a long press on
  the power button, then opens a new chat in voice mode. A locked phone has to be
  unlocked first. Luna does not read the screen and does not listen for a wake
  word; this part needs no permission. She can also continue the last chat instead
  of starting a new one
- **Mobile 1.0.3: the loudness of the working sound can be set** under Settings >
  Voice Mode, from very quiet to clearly louder than before
- Mobile 1.0.3: a chat that is opened while Luna still answers in it is shown as
  such, and changing a voice setting no longer cuts off what is being read
- Mobile 1.0.3: voice mode starts by itself after a missing API key was entered
  from its error screen, and does not start when the app is left meanwhile

## 1.0.2 — 2026-12-30

- Security: fixes for `zbus` and `zvariant` in the desktop app (RUSTSEC-2026-0740,
  RUSTSEC-2026-0741), and a malformed start of an answer can no longer stop a reply
  from a Claude or ChatGPT subscription (RUSTSEC-2026-0733)
- The Debian packages ask for glibc 2.39 (Ubuntu 24.04, Debian 13), which they
  always needed, and the desktop app shows its real version
- **Mobile 1.0.2: voice mode reads the whole answer on a small OpenRouter
  balance.** OpenRouter reserves the highest possible cost of every running
  request and refuses the next one with "retry later" (402). The app now waits,
  tries again and then asks for one part at a time, instead of switching to the
  phone's voice. When the credit has really run out, voice mode says so.
- **Mobile 1.0.2: answers sound like one speech, not like single sentences.**
  Online voices now get text in a few large pieces instead of one request per
  sentence. A piece is put together at the last moment at which its sound still
  arrives in time; the app learns how fast the service and the voice are. A very
  short first sentence takes the next one along. Captions still follow the
  sentences, and after an interruption Luna is told only what was really heard
- Mobile 1.0.2: Luna pauses between list items and after headings
- The server needs much less memory: listing conversations, which clients do after
  every reply, no longer loads all their messages
- Replies start sooner and leave less memory behind: the table for counting tokens
  is built once instead of several times per message
- `cosmic_llm --pair` shows a QR code in the terminal that connects the phone app.
  Set the server's public address with `public_host` in `[server]`, or use
  `--local` on your own network. The setup wizard asks for the address
- `GET /api/pairing` returns that address (never the key) to signed-in clients
- Android: the app is now `io.github.digit1024.luna`. It installs next to the old
  one instead of updating it; uninstall that one and enter the connection again
- Android: the phone and watch apps no longer fall back to an unencrypted
  connection, which sent the API key in plain text. For a server without HTTPS,
  turn on "Allow unencrypted connection" on the phone's connection screen; the
  watch has no such switch
- Android: release builds start without a server address and key, and hide the
  key while you type it
- Android: voice mode says who receives your recordings and asks for consent
- Android: nothing runs in the background all the time any more. The foreground
  service is on only while Luna answers or voice mode is on, and has a Stop button;
  voice mode now works with the screen off. Back in the app, it reconnects and
  reloads the open chat
- Android: asks for permission to show notifications with the first message
- Android: the server API key is stored encrypted; a saved one is moved over
- Android: Retry in voice mode works after a setup error, and leaving the chat
  screen always turns the microphone off
- Android: the phone app is called "Luna AI", as on Google Play
- Android: adaptive launcher icon, and a proper notification icon
- `luna-quick-setup` detects a running local Ollama and offers its installed
  tool-capable models, checking that the context size is large enough for Luna
- Setup can use a local Ollama embedding model for memory search
- Setup no longer reuses a DeepSeek or OpenRouter key for memory embeddings,
  which sent it to OpenAI; re-running setup removes such a key from the config
- Setup no longer installs the `cosmic-llm-memory` MCP server, whose tools are
  built into Luna; re-running setup removes it from `mcp_config.json`
- Setup's model lists are up to date; several defaults had been shut down by
  their vendors (OpenAI, DeepSeek, OpenRouter). Google AI Pro is no longer
  offered: Google ended Gemini CLI access for consumer plans in June 2026
- Requests follow what current models require: `max_completion_tokens` for
  OpenAI, no `temperature` and support for thinking blocks on Claude, thought
  signatures and function names on Gemini tool calls
- Re-running setup keeps MCP servers you enabled yourself
- Ollama replies now stream
- `--reorganize-memories` also re-embeds attachments, and handles a changed
  embedding size; the server warns at startup when a rebuild is needed

## Android 1.0.1

- The app starts with one picture: the Luna moon on the background of your own
  theme, from the first moment until the server answers. Before Android 12 the
  first moment follows the system's light or dark mode instead
- The connecting screen names the server, says when it tries again or gives up,
  and leads to the connection settings at any time
- Status and navigation bar icons can be read in every theme
- Connect by scanning the pairing QR code of your server, or paste the code. The
  app shows the address and asks before it connects. The camera is used for
  nothing else and its picture stays on the phone
- The app starts without a server in every build and contacts nothing before you
  enter one. The port is 443 unless you change it
- Voice mode no longer loses the beginning of an answer. The first sentence is
  requested before the rest, a busy speech service gets more tries, and a part it
  still fails to speak is read by the phone's own voice. If that is not possible
  either, voice mode says so. No other online service is used
- Voice mode: the late end of an interrupted answer no longer silences the next
  one, and the first answer of a new chat is not cut off when the chat loads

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
