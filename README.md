<p align="center">
  <img src="res/luna_icon.png" alt="Luna" width="110"/>
</p>

<h1 align="center">Luna AI</h1>

<p align="center">
  A self-hosted AI companion for your desktop, phone, and watch.<br/><br/>
  <a href="https://github.com/digit1024/LunaAI/actions/workflows/check.yml"><img src="https://github.com/digit1024/LunaAI/actions/workflows/check.yml/badge.svg" alt="Check & Audit"/></a>
</p>

Luna is an AI assistant you run on your own hardware. One Rust server holds the
conversations, the memory, and the tools; a native COSMIC desktop app, an Android
app, and a Wear OS watch app connect to it over WebSocket. She answers with
whatever model you point her at — a paid API, a local Ollama instance, or the
Claude / ChatGPT subscription you already pay for.

Along the way she picks up habits: remembering things you told her weeks ago,
reading your files, poking at services through MCP plugins, running tasks on a
schedule, and talking with you hands-free. You can interrupt her mid-sentence
and she'll stop.

<p align="center">
  <img src="res/screenshots/desktop_chat.png" alt="Luna on the COSMIC desktop" width="800"/>
</p>

## What Luna does

### Conversation & memory

- Streaming chat with markdown, inline tool calls, and selectable, copyable text.
- Conversation history with search and auto-generated titles. Start on the
  desktop, continue on the phone.
- Long-term memory: she stores facts worth keeping and recalls them by keyword
  or by meaning (sqlite-vec embeddings over an OpenAI-compatible embeddings API).
- **Deep sleep** — a background maintenance pass where an LLM summarizes recent
  chats, prunes stale memories, and extracts new ones. Runs on a timer, or once
  on demand with `--deep_sleep`.
- Long conversations get compacted instead of falling off the context cliff.

### Voice mode

Full-screen voice on the phone: an orb that listens, thinks, and speaks, with
streaming speech and live captions. Barge-in works the way it should — just
start talking and she stops, no button needed. Echo cancellation keeps the
loudspeaker from counting as an interruption, a **Lock** button freezes
interruptions for noisy rooms, and both recognition and voice follow the
language you're speaking.

<p align="center">
  <a href="https://youtube.com/shorts/TOp28K2xNQQ">
    <img src="res/screenshots/voice_mode_preview.jpg" alt="Luna voice mode: the listening orb" width="280"/>
  </a>
  <br/>
  <em>Watch voice mode in action on <a href="https://youtube.com/shorts/TOp28K2xNQQ">YouTube Shorts</a></em>
</p>

### Plugins (MCP)

File tools, agent **skills**, a whitelisted shell, and a clock are compiled in;
configure them under `[embedded_tools]` in `config.toml`
([sample](docs/sample_config.toml)). On top of that, Luna ships a curated set of
no-setup MCP servers: **fetch**, keyless web **search**, **MarkItDown** (PDFs and
Word docs → markdown), and her own conversation-history server.

> **Upgrading?** Remove `filesystem` and `skills` from `mcp_config.json`, but keep
> both names in the policy's `enabled_mcp`. The file tools stay off until
> `[embedded_tools.filesystem] allowed_directories` is set.

Remote servers speak Streamable HTTP, with static-header auth or full OAuth 2.1
+ PKCE (Linear, Notion, GitHub, …). There's a gallery of a dozen presets, or
paste any URL — Luna probes it and tells you what she found. Tokens stay on the
server, never in the clients; when a tool needs a sign-in, the chat grows an
"Authorize to continue" card instead of failing silently.

Per-profile tool policies decide which profile sees which tools. Calls run
concurrently, with a `serialize_calls` option for stateful servers. The full
remote-server and OAuth reference lives in [docs/REMOTE_MCP.md](docs/REMOTE_MCP.md).

### Scheduled tasks

"Every weekday at 6:00, triage my inbox and summarize." Tasks run on the server
— daily, weekdays, or once, timezone-aware — and survive restarts. Run now,
pause, edit, or delete them from any client; each run lands in its own chat you
can open and continue.

### Attachments & files

Drop in images, PDFs, and documents. Text is extracted; large documents get
chunk-indexed for semantic search. An optional vision side-model describes
images so even text-only models can "see" them, and Luna can publish generated
images back into the chat. Typing `@file:src/main.rs:1-40` or `@folder:docs`
inlines workspace files straight into the message.

### Sub-agents

`spawn_worker` lets Luna hand a long job to a worker with its own turn budget.
Nesting depth and which profiles a worker may run under are configurable — the
model can't escalate its own permissions.

## Models

Bring API keys for **OpenAI**, **Anthropic**, **Google Gemini**, **DeepSeek**,
**OpenRouter**, **Ollama**, or any OpenAI-compatible endpoint.

Or skip the per-token billing: the `claude_pro` and `chatgpt_plus`
backends sign in with the consumer subscription you already have and renew
their own tokens. See
[docs/subscription_providers.md](docs/subscription_providers.md).

**Profiles** pair a model preset with a tools policy and system prompts
(personas: Luna, Vera, Jude), so "research" and "coding" can be different brains
with different permissions.

## The clients

- **Desktop** — `luna-thin`, native COSMIC (Rust / iced): selectable chat text,
  markdown, history, settings, plugin and task management, keyboard shortcuts
  (Ctrl+N new chat, Ctrl+Enter send).
  See [luna_thin_ui/README.md](luna_thin_ui/README.md).
- **Android** — Flutter: 12 colour themes, voice mode, scheduled tasks, plugin
  management, and a notification when a reply lands while you're away.
  See [mobile_app/README.md](mobile_app/README.md).

## Getting started

Prebuilt packages are on the [Releases page](https://github.com/digit1024/LunaAI/releases):
`.deb` packages for the server, setup wizard, and desktop client (x86_64), and
a signed APK for the phone. Or build from source:

You'll need Linux (the dependency script targets Pop!_OS / Ubuntu), Rust, and
Python 3.10+. The MCP catalog uses `npx` and `uvx`; the wizard installs `uv` if
it's missing.

```bash
git clone https://github.com/digit1024/LunaAI.git
cd LunaAI
./install-deps.sh
unset ARGV0 && cargo build --release
```

(The `unset ARGV0` dance is only needed if your environment exports `ARGV0` —
some proxies do, and it breaks cargo.)

Then run the one-shot wizard. It configures the provider (API key or
subscription sign-in), persona, server key, MCP catalog, memory and deep sleep,
and optionally a systemd user service:

```bash
cd quick_setup && pip install -e . && luna-quick-setup
```

Run the server and the desktop client:

```bash
unset ARGV0 && cargo run --release         # HTTP/WS server on 127.0.0.1:8080
unset ARGV0 && cargo run -p luna_thin_ui   # desktop client, in another terminal
```

If you let the wizard set up systemd, `systemctl --user start luna-server`
replaces the first command.

For the phone, `flutter run` from `mobile_app/` (or `./deploy_mobile.sh`); for
the watch, `./deploy_wear.sh`. On Debian-ish systems you can also build `.deb`
packages for the server, wizard, and desktop client with
`./packaging/build_debs.sh` — see [packaging/README.md](packaging/README.md).

### Connect your phone

The server can show a QR code that fills in the phone app's connection settings.
Tell it once which address the phone can reach it at, in the `[server]` section
of `~/.local/share/cosmic_llm/config.toml`:

```toml
public_host = "luna.example.com"   # your reverse proxy or tunnel; no https://
# public_port = 443
# public_tls = true
```

Then run this on the server and scan the code with the app:

```bash
cosmic_llm --pair
```

It only reads the config, so a running server is not disturbed, and changing
`public_host` needs no restart. **The code contains your API key: don't
photograph or share it.** The link inside is described in
[docs/pairing.md](docs/pairing.md).

On a headless server, run it over SSH as the user Luna runs as. The `.deb`
package installs the binary as `/usr/bin/cosmic_llm`; a source build leaves it in
the repository:

```bash
ssh -t you@server /usr/bin/cosmic_llm --pair
ssh -t you@server proj/LunaAI/target/release/cosmic_llm --pair   # source build
```

Not sure which one is running? `systemctl --user cat luna-server` shows it in
`ExecStart` (`luna-server` is the service the wizard installs). If that line has
`--config PATH`, add the same to the `--pair` command.

| Option | |
|---|---|
| `--host`, `--port`, `--tls true\|false` | Another address, this time only |
| `--local` | Connect over the local network. **Unencrypted**, so only on a network you trust; the server must listen on it (`host = "0.0.0.0"`) |
| `--show-key` | Also print the key and the link, to paste instead of scan |

### A word on server security

The server speaks plaintext HTTP/WS — there is no built-in TLS. An
`[server].api_key` of at least 32 characters is required (startup refuses weak
keys), and failed auth attempts are rate-limited per IP. Keep the default
loopback bind, or terminate TLS with a reverse proxy (caddy, nginx, cloudflared)
before exposing it to a network. The phone connects over your LAN or a tunnel.

Other CLI modes: `--pair` (see above), `--config PATH`, `--deep_sleep` (one memory-maintenance cycle),
`--reorganize_memories` (rebuild memory vectors; needs `[embedding]` enabled).

## Screenshots

### Desktop

| Plugins — gallery, OAuth sign-in, per-profile access | Scheduled tasks |
|---|---|
| ![Desktop plugins](res/screenshots/desktop_plugins.png) | ![Desktop scheduled tasks](res/screenshots/desktop_scheduled_tasks.png) |

### Mobile

| Chat | Themes | Plugins | Scheduled tasks |
|---|---|---|---|
| ![Mobile chat](res/screenshots/mobile_chat.jpeg) | ![Mobile themes](res/screenshots/mobile_themes.jpeg) | ![Mobile plugins](res/screenshots/mobile_plugins.jpeg) | ![Mobile scheduled tasks](res/screenshots/mobile_scheduled_tasks.jpeg) |

## Documentation

| Topic | Where |
|---|---|
| Full config reference | [docs/sample_config.toml](docs/sample_config.toml) |
| MCP config shape | [docs/sample_mcp_config.json](docs/sample_mcp_config.json) |
| Remote MCP servers & OAuth | [docs/REMOTE_MCP.md](docs/REMOTE_MCP.md) |
| Subscription providers | [docs/subscription_providers.md](docs/subscription_providers.md) |
| Memory & deep sleep | [docs/MEMORY.md](docs/MEMORY.md), [quick_setup/docs/MEMORY.md](quick_setup/docs/MEMORY.md) |
| Setup wizard details | [quick_setup/docs/QUICK_SETUP.md](quick_setup/docs/QUICK_SETUP.md) |
| Debian packaging | [packaging/README.md](packaging/README.md) |

## Architecture

```
luna-thin (COSMIC)  ─┐
Flutter phone app   ─┼─ WebSocket/HTTP ─→ cosmic_llm server ─→ LLM providers
Wear OS watch app   ─┘                    (Rust, axum, tokio) ─→ MCP servers
                                                            ─→ SQLite + sqlite-vec
```

The main binary **is** the server — there is no separate desktop GUI process
beyond `luna-thin`. Conversations, memories, and scheduled tasks live in SQLite;
the agentic tool loop lives in its own crate.

| Path | What's in it |
|---|---|
| `src/` | The server: HTTP/WS API, storage, memory & embeddings, MCP registry, embedded tools |
| `agentic-loop/` | Tool-calling loop library (MCP client on `rmcp`) |
| `subscription_llm/` | Consumer-subscription OAuth backends (Claude Pro / ChatGPT Plus / Google AI Pro) |
| `luna_thin_ui/` | COSMIC desktop client (`luna-thin`) |
| `mobile_app/` | Flutter phone app; `mobile_app/wear/` is the watch entry point |
| `quick_setup/` | The interactive setup wizard |
| `packaging/` | `.deb` build scripts |
| `docs/`, `res/` | Documentation and assets |

## Contributing

Issues and pull requests are welcome. Before sending a PR:

```bash
cargo test                              # workspace tests
cd quick_setup && python3 run_tests.py  # wizard tests
```

CI runs the checks plus a scheduled `cargo audit`.

## License

MIT — use it, fork it, ship it.
