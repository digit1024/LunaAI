# Luna Memory Architecture

Luna uses **three complementary memory layers**. Quick setup enables all of them by default (“Full Luna”).

## Layers

| Layer | Mechanism | Config | When active |
|-------|-----------|--------|-------------|
| **Curated facts** | `store_memory` / `search_memory` tools + SQLite `memory` table | Always (internal tools) | Every agent run with tools allowed |
| **Semantic recall (RAG)** | `memory_rag` injects relevant memories into context | `[embedding] enabled = true` | Server startup + each message when embedding provider works |
| **Conversation history** | `search_history`, `list_conversations`, `get_conversation_messages` tools | Always (internal tools) | Every agent run with tools allowed |
| **Background maintenance** | Deep sleep cycle (summarize, evaluate, extract memories) | `[deep_sleep] enabled = true`, `profile = "..."`; optional `summarize_prompt`, `evaluate_prompt`, `extract_prompt` | Server background loop |
| **Conversation compaction** | On-demand + auto threshold history summarization | `[conversation_compact] system_prompt`, `max_tokens` (optional) | When compact is triggered manually or by context threshold |

```mermaid
flowchart LR
  subgraph ingest [Write path]
    Tools[store_memory tool]
    DS[deep_sleep extract]
    Tools --> DB[(memory table)]
    DS --> DB
    DB --> Vec[memory_vec sqlite-vec]
    Emb[embedding API]
    Emb --> Vec
  end
  subgraph recall [Read path]
    RAG[memory_rag inject]
    Vec --> RAG
    KW[search_memory FTS]
    DB --> KW
    HIST[search_history tools]
  end
```

## Embedding (`[embedding]`)

Quick setup writes (when Full Luna is enabled):

```toml
[embedding]
enabled = true
endpoint = "https://api.openai.com/v1/embeddings"
model = "text-embedding-3-small"
dimensions = 1536
api_key = "..."   # OpenAI key; reused from chat only when chat is OpenAI too
```

- Creates `memory_vec` virtual table (dimension must match `dimensions`).
- **Memory RAG** builds a query from recent user turns, embeds it, searches `memory_vec`, injects top memories into the prompt.
- **Attachment RAG** uses the same embedding provider for large document chunks (`search_attachment_chunks`).
- **Local embeddings:** point `endpoint` at Ollama (`http://127.0.0.1:11434/v1/embeddings`), e.g. `model = "bge-m3"`, `dimensions = 1024`, `api_key = ""`. Quick setup offers this when Ollama has an embedding model.
- **Changing the model or `dimensions`** makes existing vectors unusable; run `--reorganize-memories` once.
- Fallback: `OPENAI_API_KEY` env if `api_key` is absent (an empty string sends no key).

Manual maintenance:

```bash
cosmic_llm --reorganize-memories   # re-embed all memories and attachment chunks (embedding must be enabled)
```

## Deep sleep (`[deep_sleep]`)

Three LLM steps per cycle: **summarize** new conversations → **evaluate** existing memories (KEEP / UPDATE / DELETE) → **extract** new memories. Re-embeds stored memories when embedding is active.

```toml
[deep_sleep]
enabled = true
profile = "your_default_profile"   # LLM used for all three steps (required when enabled)
# interval_hours = 24
# memory_batch_size = 20   # memories per step-2 LLM call; large values need more output tokens
# max_conversations_per_run = 50
# inter_call_delay_secs = 2

# Optional: override system prompts (omit to use built-in defaults below)
# summarize_prompt = "..."
# evaluate_prompt = "..."
# extract_prompt = "..."
```

Use TOML triple-quoted strings for multi-line prompts.

### Default prompts

**Step 1 — `summarize_prompt`**

```
Summarize the key outcomes of this conversation in 2-5 bullet points. Focus on: decisions made, facts revealed, user preferences expressed, technical details discussed, things the user asked to remember. Be specific and factual. Skip greetings and small talk. Output ONLY the bullet points, no preamble.
```

**Step 2 — `evaluate_prompt`**

```
You are a memory maintenance assistant. You are given a digest of recent conversations and a batch of existing long-term memories. For EACH memory, decide:
- KEEP: still accurate, no changes needed
- UPDATE: conversation digest reveals corrected/updated info (provide new content + importance 1-10)
- DELETE: contradicted, outdated, or now irrelevant (provide reason)

Respond ONLY with a JSON array, no markdown fences:
[{"id": 42, "action": "keep"}, {"id": 17, "action": "update", "content": "...", "importance": 8}, {"id": 5, "action": "delete", "reason": "..."}]
```

**Step 3 — `extract_prompt`**

```
You are a memory extraction assistant. You are given a digest of recent conversations and the current set of long-term memories.

Identify NEW facts, preferences, or knowledge from the digest that are NOT already covered by existing memories. Focus on: user preferences, technical setup, important people/projects, events or places where the user has been, decisions made or things the user asked to remember.

If this is a generic conversation then maybe it's not relevant to create new memories ( like generic knowledge question), but if the converastion is about event or place then its' relevant to store memory. When the digest contains notable information, prefer suggesting 1-5 new memory candidates. Return empty array [] only when there is truly nothing new or the digest is just small talk.

Do NOT duplicate existing memories. Respond ONLY with a JSON array, no markdown fences or preamble:
[{"content": "...", "category": "optional", "importance": 1-10}]
```

Each step also sends a structured **user message** (conversation text, digest, or memory list). Only the system prompts above are configurable.

**Step 2 output budget:** evaluate calls auto-raise `max_tokens` when `memory_batch_size × ~48` exceeds the profile preset (e.g. 184 memories needs ~9k completion tokens). If you still see `length_truncated`, lower `memory_batch_size` (default **20**) or raise `[model_presets.*] max_tokens`.

Manual run:

```bash
cosmic_llm --deep-sleep
```

## History tools

`search_history`, `list_conversations` and `get_conversation_messages` are built into the server. They replace the `cosmic-llm-memory` MCP server (`mcp_luna_history`) that older versions of quick setup installed; re-running setup removes it from `mcp_config.json`, and the binary in `~/.local/share/cosmic_llm/bin/` can be deleted.

## Tools policy

```toml
[tools_policies.default]
enabled_mcp = ["filesystem", "fetch", "skills", "markitdown"]
enabled_tools = ["*"]
disabled_tools = []
```

Glob patterns supported (`mem*`, `*` for all connected servers). Quick setup uses **explicit ids** from your MCP picker.

## Database

| Table / object | Purpose |
|----------------|---------|
| `memory` | Curated fact rows (content, category, importance) |
| `memory_fts` | FTS5 index for keyword `search_memory` |
| `memory_vec` | Vector index (when embedding enabled) |
| `deep_sleep_state` | Last run timestamps / checkpoints |
| `conversations` / `messages` | Full chat history (also used by the history tools) |

## Quick setup defaults

`luna-quick-setup` / `python -m quick_setup.main`:

1. MCP catalog servers → `mcp_config.json`
2. Full Luna → default **on** → `[embedding]`, `[deep_sleep]`, `[title_summary]`
3. `finalize_full_luna_config` → `enabled_mcp` matches selection

See [QUICK_SETUP.md](QUICK_SETUP.md) for the full flow.
