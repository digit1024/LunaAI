# Curated MCP Servers (from awesome-mcp-servers)

Analysis of [awesome-mcp-servers](https://github.com/punkpeye/awesome-mcp-servers) with focus on **File Systems** and other high-value, low-friction servers for Luna AI quick_setup.

---

## File Systems (awesome-mcp-servers #file-systems)

| Server | No-setup? | Notes |
|--------|-----------|--------|
| **modelcontextprotocol/server-filesystem** | Yes | Replaced by the embedded file tools. |
| **microsoft/markitdown** | Yes | PDF/Office/URLs → Markdown. `npx -y markitdown-mcp-npx`. **In catalog.** |
| **j0hanz/filesystem-context-mcp-server** | Yes | Read-only exploration. |
| **efforthye/fast-filesystem-mcp** | Yes | Large files, streaming. |
| **Xuanwo/mcp-server-opendal** | Config | S3, GCS, etc. |
| **box / gdrive** | No | OAuth / API keys. |

---

## Other useful categories

### In quick_setup catalog (`catalog/mcp_servers.json`)

| id | Purpose | Command |
|----|---------|---------|
| fetch | URL → markdown | `uvx mcp-server-fetch` |
| markitdown | Files/URLs → markdown | `npx markitdown-mcp-npx` |
| search | Web search (no API key) | `uvx free-search-mcp` |

### Documented but not in catalog (need keys / setup)

| Server | Setup |
|--------|--------|
| Brave Search | `BRAVE_API_KEY` |
| GitHub | Token |
| Postgres / SQLite | Connection string |
| Official MCP memory (knowledge graph) | Separate from Luna's built-in memory |

---

## Catalog policy

- **In JSON:** No API keys, no OAuth, no connection strings.
- **Placeholders:** `{{HOME}}`, `{{COSMIC_LLM_DIR}}` expanded at setup time.
- **Policy wiring:** `finalize_full_luna_config` sets `enabled_mcp` to the embedded `filesystem` and `skills` plus the selected ids.

---

## Web Search options (no-API-key)

All options below work without any API keys or accounts. `free-search-mcp` is in the catalog as the default `search` server.

| Option | Command | Engines | Notes |
|--------|---------|---------|-------|
| **free-search-mcp** ✅ (catalog) | `uvx free-search-mcp` | DuckDuckGo, Mojeek, Startpage | Python; multi-engine parallel; FTS5 cache; v0.3.0 Jun 2026 |
| simple-web-search-mcp | `npx simple-web-search-mcp` | 9 engines (Brave, DDG, …) | Node; zero config; `--engines` flag |
| smart-web-search | `npx @mckenzeit/smart-web-search` | Bing, DDG, Brave, Yandex, Baidu | Auto-failover; JS page rendering via Jina fallback |
| mcp-web-search | Python package | DuckDuckGo, Bing, SearXNG | Self-hosted SearXNG option |

**Catalog policy:** `free-search-mcp` was chosen because it uses `uvx` (same as `shell` and `fetch`), needs no setup, and is actively maintained.

Optional API-key-based options (higher quality / quota):
- **Brave Search API** – 2,000 free queries/mo (`BRAVE_API_KEY`)
- **Tavily** – 1,000 free credits/mo, AI-tuned results (`TAVILY_API_KEY`)
- **Serper** (Google) – 2,500 free queries/mo (`SERPER_API_KEY`)

---

## References

- [awesome-mcp-servers](https://github.com/punkpeye/awesome-mcp-servers)
- [free-search-mcp](https://github.com/sweetcornna/free-search-mcp)
- [MEMORY.md](MEMORY.md) – embedding, deep sleep, RAG
