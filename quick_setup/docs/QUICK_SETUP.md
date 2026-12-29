# Luna AI Quick Setup – Documentation

## Goal

One-shot, **opinionated** setup so a user can quickly start using **full Luna**: server (`config.toml`), thin UI, MCP tools enabled in policy, memory RAG (embeddings), deep sleep, and optional systemd.

## What gets configured

| Target | Content |
|--------|--------|
| `~/.local/share/cosmic_llm/config.toml` | `default`, `[model_presets.<name>]`, `[tools_policies.default]` with **enabled_mcp**, `[profiles.<name>]`, `[server]`, `[embedding]`, `[deep_sleep]`, `[title_summary]` (when full Luna is enabled) |
| `~/.local/share/cosmic_llm/system_prompt.md` | Global system prompt (from chosen persona) |
| `~/.local/share/cosmic_llm/profiles/<name>.md` | Per-profile prompt (same persona content) |
| `~/.config/luna_thin_ui/server_config.toml` | `host`, `port`, `api_key` for thin UI |
| `~/.local/share/cosmic_llm/mcp_config.json` | `mcpServers` from catalog |

## Flow (main CLI)

1. **Dependencies** – Check/install `uvx`, `npx`.
2. **Provider** – OpenAI, Claude, Gemini, DeepSeek, OpenRouter, plus subscription backends Claude Pro / ChatGPT Plus (no API key). A running local **Ollama** is detected (`OLLAMA_HOST` or `127.0.0.1:11434`) and added to the list.
3. **Model** – Pick from catalog; default from catalog `default_model_id`. For Ollama, the installed models that support tools.
4. **API key** – Hidden input; warns if empty. Skipped for Ollama, where setup instead loads the model and checks its real context size (see below). Subscription providers instead check for existing vendor CLI logins and walk you through sign-in / `claude setup-token` (see `docs/subscription_providers.md` in the repo).
5. **Personality** – Luna / Vera / Jude; installs system + profile prompts.
6. **Temperature / max tokens / profile name** – Writes preset + profile (tools policy placeholder).
7. **Server** – Host, port, API key; thin UI `server_config.toml`. Optional public address (`public_host`, `public_port`) for connecting the phone with `cosmic_llm --pair`; re-running setup keeps it.
8. **Skills** – Installs `self_config` skill for the embedded skills tool.
9. **MCP** – Pick catalog servers (`[all]` default).
10. **Full Luna** – Memory RAG + deep sleep + auto titles **`[Y/n]` default yes**; for non-OpenAI chat, offers a local Ollama embedding model or prompts for an OpenAI embedding API key.
11. **Finalize** – Sets `tools_policies.default.enabled_mcp` to the embedded `filesystem` and `skills` plus the selected server ids; writes `[embedding]`, `[deep_sleep]`, `[title_summary]` when full Luna is on.
12. **Systemd** – Optional user service install/start.
13. **Summary** – Checklist of profile, MCP policy, embedding/deep sleep, paths, smoke commands.

## Catalog (`catalog/providers_models.json`)

- **providers**: `openai`, `claude`, `gemini`, `deepseek`, `openrouter`, `claude_pro`, `chatgpt_plus`.
- Each has: `label`, `backend`, `endpoint`, `default_model_id`, `models[]` with `id`, `label`, `context_window`, `note`, and optionally `reasoning_effort` (written to the preset).
- **Before adding a model**, check that it accepts tools on the API Luna uses. OpenAI GPT-6.1 and later need the Responses API for tools, so they are not listed.
- DeepSeek/OpenRouter presets use `backend = "openai"` with provider-specific endpoint (Luna OpenAI client).
- Subscription entries carry `"auth": "subscription"`: the wizard skips the key prompt, probes `~/.codex`, `~/.claude` logins, and (Claude only) may store a long-lived `setup-token` in the preset `api_key`.

## Local Ollama (`ollama.py`)

Not in the catalog: the entry is built at run time from `/api/tags`.

- Only chat models with tool support are offered. Luna always sends tools, and Ollama rejects them for other models.
- Ollama often loads models with a 4096-token context regardless of what they support, and silently truncates longer input. Setup loads the chosen model, reads the real size from `/api/ps`, and if it is below 16384 offers to create a variant such as `qwen3:4b-luna-16k` (same weights, larger `num_ctx`). Remove it with `ollama rm`.
- `context_window_size` is set to the real size, so Luna compacts conversations in time.
- `stream_timeout_secs` is set to 1800 instead of 300: without a GPU, reading Luna's prompt alone can take over 5 minutes.
- Auto titles stay off: Ollama usually serves one request at a time, so they would delay the reply. Set `[title_summary]` to a cloud profile to use them.
- Installed embedding models (e.g. `bge-m3`) are offered for memory search whenever the chat provider would otherwise need a separate OpenAI key (anything except OpenAI). Setup runs the model once to get its dimensions. After switching embedding models, run `cosmic_llm --reorganize-memories`.

## Sample data (`sample_data/personas/`)

- **luna.md**, **vera.md**, **jude.md**

## Config shape (config refinement)

```toml
[model_presets.<preset_name>]
backend = "openai"
model = "gpt-6-luna"
endpoint = "https://api.openai.com/v1/chat/completions"
api_key = "..."
temperature = 0.3
max_tokens = 4000

[tools_policies.default]
enabled_mcp = ["filesystem", "fetch", "skills", "markitdown", "search"]
enabled_tools = ["*"]
disabled_tools = []

[profiles.<name>]
model_preset = "<preset_name>"
prompts = ["profiles/<name>.md"]
tools_policy = "default"
summarize_threshold = 0.7
hidden = false

[embedding]
enabled = true
endpoint = "https://api.openai.com/v1/embeddings"
model = "text-embedding-3-small"
dimensions = 1536
api_key = "..."

[deep_sleep]
enabled = true
profile = "<name>"
# summarize_prompt, evaluate_prompt, extract_prompt — optional; see MEMORY.md for defaults

[title_summary]
title_generation_profile = "<name>"
```

`enabled_mcp` lists **exact server ids** from your MCP selection (not `["*"]`), so skipped catalog servers stay disabled. Servers you enabled yourself stay enabled when you re-run setup.

## Server TOML shape

```toml
[server]
enabled = true
host = "0.0.0.0"
port = 8080
api_key = ""
stream_timeout_secs = 300
healthcheck_interval_secs = 30
wal_enabled = true
wal_autocheckpoint = 200
sqlite_busy_timeout_ms = 5000
```

## MCP catalog servers (`catalog/mcp_servers.json`)

| Server | Purpose |
|--------|--------|
| fetch | URL → markdown via `uvx mcp-server-fetch` |
| markitdown | PDF/Office/URL → markdown via `npx markitdown-mcp-npx` |
| search | Web search (no API key) via `uvx free-search-mcp` (DuckDuckGo / Mojeek / Startpage) |

Embedded tools (shell, time, filesystem, skills) are compiled into the server — they are not MCP servers.
Configure them under `[embedded_tools.*]` in `config.toml`. The file and skill tools also need
`"filesystem"` / `"skills"` in `enabled_mcp`; quick setup adds both and allows your home directory.

## Architecture (modular)

- **paths** – cosmic_llm and luna_thin_ui paths.
- **profile_creator** – Model preset + profile; initial `tools_policies.default` (enabled_mcp filled later).
- **luna_features** – `enabled_mcp_for_selection`, `finalize_full_luna_config` (embedding, deep_sleep, title_summary).
- **server_config** – `[server]` + thin_ui config.
- **mcp_config** – Catalog → `mcp_config.json`.
- **ollama** – Local Ollama detection, model list, context check.
- **prompts** – Personas and install helpers.
- **main** – Interactive flow and summary.

## Memory, embedding, and deep sleep

See **[MEMORY.md](MEMORY.md)** for how curated facts, vector RAG, history search, and deep sleep fit together.

## Notes

- **`[prompts]` in config.toml** – Not written; Luna defaults to `~/.local/share/cosmic_llm/system_prompt.md`.
- **Declining full Luna** – Skips `[embedding]` / `[deep_sleep]` / `[title_summary]` but still updates `enabled_mcp` when MCP was configured.
- **Non-OpenAI chat providers** – Embedding key must be OpenAI-compatible; setup prompts for it separately and never reuses the chat key, which would send it to OpenAI. This includes DeepSeek and OpenRouter.

## Running

```bash
cd quick_setup
pip install -e .
python -m quick_setup.main
# or
luna-quick-setup
```

Requires: Python 3.10+, `toml` (pip install toml).

After setup, verify server logs: MCP tools with `enabled_count > 0`, “Embedding enabled”, “Deep Sleep: enabled”. Optional: `cosmic_llm --deep-sleep`.
