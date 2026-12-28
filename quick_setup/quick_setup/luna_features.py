"""
Full Luna feature blocks: tools_policy enabled_mcp, embedding, deep_sleep, title_summary.
Authoritative enabled_mcp is set here in finalize_full_luna_config (after MCP selection).
"""
from __future__ import annotations

from pathlib import Path
from typing import Any

from . import paths
from .mcp_config import RETIRED_SERVER_IDS
from .profile_creator import load_config, save_config

# Align with src/config/mod.rs defaults
EMBEDDING_ENDPOINT = "https://api.openai.com/v1/embeddings"
EMBEDDING_MODEL = "text-embedding-3-small"
EMBEDDING_DIMENSIONS = 1536
# Embedded tools that a policy grants through enabled_mcp, like MCP servers.
EMBEDDED_SCOPES = ["filesystem", "skills"]

# Baseline command whitelist for the embedded shell tool. Commands here are
# matched on basename; interpreters/indirection are rejected by the built-in
# default-deny policy regardless of this list.
DEFAULT_SHELL_ALLOW_COMMANDS = [
    "ls", "cat", "pwd", "grep", "wc", "touch", "find", "echo", "mkdir", "rmdir",
    "cp", "mv", "rm", "chmod", "chown", "git", "ps", "df", "du", "whoami",
    "head", "tail", "sort", "uniq", "curl", "wget", "sqlite3", "flatpak",
    "systemctl", "cargo",
]


def build_embedded_tools_config() -> dict[str, Any]:
    """Embedded tools (formerly external MCP servers)."""
    return {
        "filesystem": {
            "enabled": True,
            "allowed_directories": [str(paths.home())],
        },
        "skills": {
            "enabled": True,
            "folder": str(paths.skills_dir()),
        },
        "shell": {
            "enabled": True,
            "allow_commands": list(DEFAULT_SHELL_ALLOW_COMMANDS),
        },
        "time": {
            "enabled": True,
            "local_timezone": "local",
        },
    }



def enabled_mcp_for_selection(selected_ids: list[str]) -> list[str]:
    """Deduped ids for tools_policies.default.enabled_mcp: embedded scopes, then MCP servers."""
    out: list[str] = []
    seen: set[str] = set()
    for sid in [*EMBEDDED_SCOPES, *selected_ids]:
        if sid and sid not in seen:
            seen.add(sid)
            out.append(sid)
    return out


def custom_enabled_mcp(data: dict[str, Any], catalog_ids: set[str]) -> list[str]:
    """
    Servers the user enabled by hand, so re-running setup keeps them on. Catalog
    servers are left out: the wizard asks about those each time.
    """
    policy = (data.get("tools_policies") or {}).get("default") or {}
    return [
        sid
        for sid in policy.get("enabled_mcp") or []
        if sid not in catalog_ids and sid not in RETIRED_SERVER_IDS
    ]


def merge_tools_policy_enabled_mcp(
    data: dict[str, Any],
    enabled_mcp: list[str],
) -> None:
    """Ensure tools_policies.default exists and set enabled_mcp."""
    if "tools_policies" not in data:
        data["tools_policies"] = {}
    if "default" not in data["tools_policies"]:
        data["tools_policies"]["default"] = {
            "enabled_mcp": [],
            "enabled_tools": ["*"],
            "disabled_tools": [],
        }
    policy = data["tools_policies"]["default"]
    policy["enabled_mcp"] = enabled_mcp
    policy.setdefault("enabled_tools", ["*"])
    policy.setdefault("disabled_tools", [])


def build_embedding_config(
    *,
    api_key: str,
) -> dict[str, Any]:
    """OpenAI-compatible embedding section; enabled=true."""
    return {
        "enabled": True,
        "endpoint": EMBEDDING_ENDPOINT,
        "model": EMBEDDING_MODEL,
        "dimensions": EMBEDDING_DIMENSIONS,
        "api_key": api_key,
    }


def embedding_api_key_from_chat(
    chat_api_key: str,
    chat_backend: str,
    embedding_api_key: str | None = None,
) -> str:
    """
    Resolve embedding API key: explicit embedding key, or the chat key when chat is OpenAI itself.
    Embeddings go to api.openai.com, so other providers' keys (DeepSeek and OpenRouter
    included, although their chat API is OpenAI-compatible) must never be reused.
    """
    if embedding_api_key and embedding_api_key.strip():
        return embedding_api_key.strip()
    if chat_backend == "openai":
        return chat_api_key.strip()
    return ""


def chat_backend_needs_embedding_key_prompt(chat_backend: str) -> bool:
    """Every chat provider except OpenAI itself needs a separate OpenAI embeddings key."""
    return chat_backend != "openai"


def drop_misdirected_embedding(data: dict[str, Any], chat_api_key: str, chat_backend: str) -> None:
    """
    Remove an [embedding] section holding another provider's chat key. Earlier versions
    of setup wrote these for DeepSeek and OpenRouter, sending that key to OpenAI.
    """
    embedding = data.get("embedding") or {}
    foreign_keys = {
        preset.get("api_key")
        for preset in (data.get("model_presets") or {}).values()
        if not str(preset.get("endpoint", "")).startswith("https://api.openai.com/")
    }
    if chat_backend != "openai":
        foreign_keys.add(chat_api_key)
    key = embedding.get("api_key")
    if key and key in foreign_keys and embedding.get("endpoint") == EMBEDDING_ENDPOINT:
        del data["embedding"]


def build_deep_sleep_config(profile_name: str) -> dict[str, Any]:
    return {
        "enabled": True,
        "profile": profile_name,
    }


def build_title_summary_config(profile_name: str) -> dict[str, Any]:
    return {
        "title_generation_profile": profile_name,
    }


def finalize_full_luna_config(
    *,
    profile_name: str,
    enabled_mcp: list[str],
    chat_api_key: str,
    chat_backend: str,
    full_luna: bool = True,
    embedding_api_key: str | None = None,
    local_embedding: dict[str, Any] | None = None,
    config_path: Path | None = None,
) -> dict[str, Any]:
    """
    Patch config.toml after MCP selection: tools policy, optional full Luna blocks.
    local_embedding (endpoint, model, dimensions, api_key) replaces the OpenAI default.
    Returns a summary dict for the CLI (embedding_on, deep_sleep_on, enabled_mcp).
    """
    data = load_config(config_path)
    merge_tools_policy_enabled_mcp(data, enabled_mcp)
    data["embedded_tools"] = build_embedded_tools_config()

    summary: dict[str, Any] = {
        "enabled_mcp": enabled_mcp,
        "embedding_on": False,
        "embedding_changed": False,
        "deep_sleep_on": False,
        "title_summary_on": False,
    }

    drop_misdirected_embedding(data, chat_api_key, chat_backend)
    if full_luna:
        emb_key = embedding_api_key_from_chat(
            chat_api_key, chat_backend, embedding_api_key
        )
        old = data.get("embedding") or {}
        if local_embedding:
            data["embedding"] = {"enabled": True, **local_embedding}
        elif emb_key:
            data["embedding"] = build_embedding_config(
                api_key=emb_key,
            )
        if local_embedding or emb_key:
            summary["embedding_on"] = True
            # Vectors of different models are not comparable.
            summary["embedding_changed"] = bool(old.get("enabled")) and any(
                old.get(k) != data["embedding"][k] for k in ("model", "dimensions")
            )
        data["deep_sleep"] = build_deep_sleep_config(profile_name)
        summary["deep_sleep_on"] = True
        if chat_backend == "ollama":
            # Ollama usually serves one request at a time, so generating a title
            # (minutes, with a thinking model) would hold up the reply itself.
            data.pop("title_summary", None)
        else:
            data["title_summary"] = build_title_summary_config(profile_name)
            summary["title_summary_on"] = True

    save_config(data, config_path)
    return summary
