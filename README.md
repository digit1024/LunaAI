<div align="center">
  <br>
  <h1>🌙 Luna AI</h1>

  <p><strong>Your brilliant AI companion for desktop and mobile!</strong></p>
  
  <p>A modern, native application that brings powerful AI conversations to your desktop, phone, and tablet with seamless MCP integration.</p>
</div>

## ✨ What is Luna AI?

Luna AI is your intelligent companion that combines the power of modern AI with the beauty of native integration. Available on desktop and mobile, Luna brings you:

- 🤖 **Smart Conversations** - Real-time streaming responses that feel natural and engaging
- 📱 **Mobile & Desktop** - Use Luna on your phone, tablet, or desktop - all in sync
- 🔧 **MCP Superpowers** - Connect to tools and services through Model Context Protocol
- 🎨 **Beautiful Interface** - Native design that feels right at home
- 💾 **Memory Management** - Save, organize, and revisit your conversations
- 🔌 **Flexible Backends** - Support for multiple AI providers and local models

## 🚀 What Can Luna Do?

### 🎯 Core Features
- **Real-time Chat**: Watch responses stream in with smooth, non-blocking UI
- **Cross-Platform**: Desktop and mobile apps that sync seamlessly
- **Voice Mode**: Speech recognition and text-to-speech for hands-free conversations
- **Conversation History**: Never lose a brilliant idea - save and search all your chats
- **MCP Integration**: Connect to external tools, APIs, and services
- **File Attachments**: Share documents and images directly in conversations
- **Keyboard Shortcuts**: Navigate like a pro with efficient keyboard controls (desktop)
- **Thin desktop client** (`luna-thin`): COSMIC UI with selectable/copyable chat text — see [luna_thin_ui/README.md](luna_thin_ui/README.md)

### 🔧 MCP Magic
Luna ships a curated set of no-setup MCP servers out of the box:
- **Shell** – Run whitelisted shell commands (`ls`, `git`, `cargo`, …)
- **Filesystem** – Read and write files in your home directory
- **Fetch** – Retrieve any URL and get clean markdown output
- **Search** – Search the web with no API key required
- **Skills** – Agent skill system: give Luna reusable tools / playbooks
- **MarkItDown** – Convert PDFs, Word docs, and URLs to markdown
- **Luna Memory** – Persistent conversation history + semantic recall
- **Custom Tools**: Extend Luna's capabilities with your own MCP servers
- **Concurrent tool calls**: tool calls may run concurrently across conversations, including calls to the same stdio server. For stateful servers that can't handle overlapping requests, set `"serialize_calls": true` on the entry so its calls run one at a time. Time spent waiting in that queue doesn't count toward the tool-call timeout, and a call that times out while still queued doesn't restart the server; a call that times out after being sent restarts it (once), and the next queued call goes to the restarted server. If a restart fails, the server is shown as failed and retried in the background.
- **Remote MCP servers** (Streamable HTTP): add `"url"` (and optional `"headers"`, values support `${env:VAR}`) to an entry in `mcp_config.json` — see [docs/sample_mcp_config.json](docs/sample_mcp_config.json). Notes:
  - TLS for remote servers uses the bundled webpki root certificates; corporate / self-signed CAs are not supported yet.
  - Update the desktop and mobile clients together with the server so new server statuses display correctly.

### 💡 Examples of What You Can Do

```bash
# Ask Luna to help with programming
"Write a Rust function that sorts a vector of integers"

# Get real-time information
"What's the current weather in Warsaw?"

# File management
"Read the contents of my project's README file"

# Email tasks
"Send an email to my team about the project update"

# Web research
"Find the latest news about AI developments"

# Task management
"Add 'fix the bug in login module' to my todo list"
```

## 🔌 Supported Backends

Luna AI supports multiple AI providers, giving you flexibility and choice:

### 🌐 Cloud Providers
- **OpenAI** – GPT-5, GPT-4.1, and other OpenAI models
- **Anthropic** – Claude Sonnet / Opus 4.x
- **Google** – Gemini 2.5 Flash / Pro
- **DeepSeek** – DeepSeek Chat V3.2 / Reasoner
- **OpenRouter** – 100+ models through a single API key

### 💻 Local Models
- **Ollama** – Run local models like Llama, Mistral, Phi, and more
- **Any OpenAI-compatible endpoint** – point Luna at any local or self-hosted API

### 🔧 Configuration
Run the interactive setup wizard to configure everything in one go:
```bash
cd quick_setup && pip install -e . && luna-quick-setup
```
Full config reference: [quick_setup/docs/QUICK_SETUP.md](quick_setup/docs/QUICK_SETUP.md)

## 🛠️ Installation

### Desktop Application

#### Building from Source
```bash
git clone https://github.com/digit1024/LunaAI.git
cd LunaAI
./install-deps.sh          # install build dependencies (Pop OS / Ubuntu)
unset ARGV0 && cargo build --release
```

#### Quick Setup (recommended first step)
```bash
cd quick_setup
pip install -e .
luna-quick-setup           # interactive one-shot configuration
```

#### Running
```bash
unset ARGV0 && cargo run --release
```

#### Running as Server
The main binary **is** the server: `cargo run --release` starts the HTTP/WebSocket server (default `127.0.0.1:8080`, configured via `[server]` in `config.toml`) that mobile apps and other clients connect to.

```bash
unset ARGV0 && cargo run --release
```

> **Security notes:** the server speaks plaintext HTTP/WS (no built-in TLS) and
> requires `[server].api_key` (≥ 32 characters; startup refuses empty/weak keys).
> Keep the default loopback bind, or terminate TLS with a reverse proxy
> (caddy/nginx/cloudflared) before exposing it on a network. Failed auth
> attempts are rate-limited per IP (HTTP 429).

Additional CLI modes: `--config PATH` (override config file), `--deep_sleep` (run one memory-maintenance cycle and exit), `--reorganize_memories` (rebuild memory vectors; requires `[embedding]` enabled).

#### Remote MCP with OAuth

Remote MCP servers that require a sign-in (Linear, Notion, GitHub, …) use
OAuth 2.1 (authorization code + PKCE). The Luna server keeps the tokens
(`<data_dir>/cosmic_llm/mcp_tokens.json`, mode 0600) and clients never see
them. The **client** opens the browser, and the provider redirects back to it.
The client then relays the callback to the server over the api_key-authenticated
API.

```jsonc
// mcp_config.json
"linear": {
  "type": "http",
  "url": "https://mcp.linear.app/mcp",
  "display_name": "Linear",
  "auth": {}                      // optional: marks it as OAuth up front
}
```

Most providers support dynamic client registration, so `auth` can stay empty.
For a provider that needs a pre-registered app, set
`"auth": {"client_id": "...", "client_secret": "${env:LINEAR_SECRET}", "scope": "read write"}`.
A pre-registered client can sign in through the desktop loopback or paste flow.
To sign in from the mobile app, register `luna://oauth/callback` with the
provider and add `"redirect_uris": ["luna://oauth/callback"]`.
`[mcp_oauth]` in `config.toml` sets the loopback port (default `33418`, redirect
`http://127.0.0.1:33418/callback`) and the sign-in timeout.

A remote server reports one of these statuses in `GET /api/mcp-servers` and in
the `mcp_server_updated` WebSocket event:
- `connected`
- `needs_auth`: sign-in required
- `authorizing`: sign-in in progress
- `auth_expired`: the session was rejected; cached tools are still listed, reconnect
- `failed`
- `disabled`

Signing in with nothing but curl (the paste flow):

```bash
KEY=your-api-key; S=http://127.0.0.1:8080
# 1. Start: returns authorization_url, redirect_uri, flow_id, issuer, expires_at
curl -s -X POST -H "x-api-key: $KEY" -H 'content-type: application/json' \
  -d '{"redirect_kind":"paste"}' $S/api/mcp-servers/linear/oauth/start
# 2. Open authorization_url in a browser and sign in. The browser ends on
#    http://127.0.0.1:33418/callback?code=...&state=... ("can't connect" is fine).
# 3. Paste that address-bar URL back:
curl -s -X POST -H "x-api-key: $KEY" -H 'content-type: application/json' \
  -d '{"callback_url":"http://127.0.0.1:33418/callback?code=...&state=...&iss=..."}' \
  $S/api/mcp-servers/oauth/complete      # → the server entry, "status": "connected"
```

Other endpoints:
- `POST /api/mcp-servers/{name}/oauth/cancel`
- `POST /api/mcp-servers/{name}/oauth/disconnect`: forget the tokens, back to `needs_auth`
- `POST /api/mcp-servers/{name}/restart`

If the agent tries a tool whose server needs a sign-in (`needs_auth` / `auth_expired`), the call is not made. The model is told to ask the user to sign in, and the conversation gets an `mcp_auth_required` WebSocket event (`{conversation_id, server, display_name, tool, status}`, once per server per run). The apps show it as an "Authorize <server> to continue" card.

`redirect_kind` is `loopback` for desktop (the client listens on the redirect
port), `app` for mobile (`luna://oauth/callback`), or `paste`.

#### Adding servers from the apps

Remote MCP servers can also be added, edited and removed through the API
(this is what the desktop and mobile apps use). Changes are written to
`mcp_config.json`: unknown keys and `${env:VAR}` references are kept, saves are
atomic, and a new file is created with mode 0600. Header values and client
secrets are stored in that file but never returned. Each server connects right
away (→ `connected`, `needs_auth` or `failed`). URLs must be `https` (plain
`http` only for `localhost` / `127.0.0.1` / `[::1]`). URLs that resolve to
private, link-local, CGNAT or unique-local addresses are rejected unless
`[mcp_oauth] allow_private_mcp_urls = true`.

- `POST /api/mcp-servers/probe {url, headers?}` → `{result: no_auth|oauth|needs_headers|not_mcp|unreachable, tools?, tool_count?, issuer?, scopes?, dcr_supported?, needs_client_id?, suggested_name, suggested_display_name, error?}`. Nothing is saved.
- `POST /api/mcp-servers {name, url, display_name?, headers?, auth?: {client_id?, client_secret?, scope?}, enable_for_profiles?: [...]}` → `201` with the server entry plus `profiles_with_access` and `profiles_without_access`. `name` is `[a-z0-9_-]{1,48}`. `enable_for_profiles` grants each listed profile's tools policy access to the server. The grant is stored on the server entry as `"tools_policies": [...]` and works in addition to `enabled_mcp`. A policy shared by several profiles grants all of them.
- `PATCH /api/mcp-servers/{name} {display_name?, disabled?, url?, headers?}` → the entry. `headers` is merged: a string value sets a header and `null` removes it. `url` and `headers` can only be changed on http servers.
- `DELETE /api/mcp-servers/{name}` → `204`. This disconnects the server, cancels a pending sign-in, deletes its stored OAuth tokens, and removes it from the config.
- `GET /api/mcp-gallery` → curated presets (`[{id, display_name, url, auth, description, docs_url, needs_client_id?, client_id_hint?, header_hint?, installed}]`).

Errors are `{error, code}`. The codes are `invalid_name`, `name_taken`, `invalid_url`,
`url_not_allowed`, `invalid_headers`, `env_reference_not_allowed` (`${env:...}` is only
allowed in hand-written config entries), `unknown_profile`, `not_found`, `not_editable`
(a server defined outside `mcp_config.json`, or url/headers on a stdio server) and
`config_write_failed`.

#### Thin desktop client (COSMIC)
```bash
unset ARGV0 && cargo run -p luna_thin_ui
```

### Mobile App

The mobile app is available in the `mobile_app/` directory. Built with Flutter, it connects to the desktop server via WebSocket.

See the [Mobile App README](mobile_app/README.md) for installation instructions.

## 🏗️ Architecture

Luna AI is built with modern technologies:

- **Desktop**: Rust with COSMIC desktop framework for native integration
- **Mobile**: Flutter for cross-platform mobile support (Android, iOS)
- **Server Mode**: HTTP/WebSocket server for multi-device access
- **tokio**: Async runtime for smooth performance
- **MCP Protocol**: Tool calling and external service integration
- **Real-time Streaming**: Live response updates across all platforms

## 📸 Screenshots

### 🖥️ Desktop

<div align="center">
  <img src="res/screenshots/desktop_conversation.png" alt="Desktop Conversation" width="800"/>
  <p><em>Beautiful conversations on the COSMIC desktop</em></p>

  <img src="res/screenshots/desktop_history.png" alt="Desktop Conversation History" width="800"/>
  <p><em>Manage and revisit your conversation history</em></p>
  
  <img src="res/screenshots/desktop_settings.png" alt="Desktop Settings" width="800"/>
  <p><em>Configure your AI backends and preferences</em></p>

  <img src="res/screenshots/desktop_mcp.png" alt="Desktop MCP Integration" width="800"/>
  <p><em>Powerful MCP tool integration and configuration</em></p>
</div>

### 📱 Mobile

<div align="center">
  <img src="res/screenshots/mobile_conversation.png" alt="Mobile Conversation" width="400"/>
  <p><em>Chat with Luna on the go</em></p>

  <img src="res/screenshots/mobile_conversation_mode.png" alt="Mobile Voice Mode" width="400"/>
  <p><em>Voice mode for hands-free conversations</em></p>
  
  <img src="res/screenshots/mobile_settings.png" alt="Mobile Settings" width="400"/>
  <p><em>Mobile settings and configuration</em></p>
</div>

## 🤝 Contributing

We welcome contributions! Whether it's bug reports, feature requests, or code contributions, feel free to:
- Open an issue
- Submit a pull request
- Join the discussion

## 📄 License

MIT License - Feel free to use, modify, and distribute!

---

<div align="center">
  <p><strong>Ready to experience intelligent desktop computing?</strong></p>
  <p>Clone the repo and start chatting with Luna today! 🚀</p>
</div>
