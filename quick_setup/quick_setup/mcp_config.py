"""
MCP configuration: build mcp_config.json from catalog (no-setup servers only).
"""
from __future__ import annotations

import json
from pathlib import Path
from typing import Any

from . import paths

# Earlier versions of setup installed this history/memory server. The Luna server
# now has the same tools built in.
RETIRED_SERVER_IDS = ("cosmic-llm-memory",)


def _expand_value(value: str, cosmic_llm_dir: Path) -> str:
    if "{{HOME}}" in value:
        value = value.replace("{{HOME}}", str(paths.home()))
    if "{{COSMIC_LLM_DIR}}" in value:
        value = value.replace("{{COSMIC_LLM_DIR}}", str(cosmic_llm_dir))
    return value


def load_mcp_catalog(catalog_path: Path | None = None) -> dict[str, Any]:
    """Load catalog/mcp_servers.json. Returns { servers: [ { id, label, command, args, env, note }, ... ] }."""
    if catalog_path is None:
        catalog_path = Path(__file__).resolve().parents[1] / "catalog" / "mcp_servers.json"
    if not catalog_path.exists():
        return {"servers": []}
    with open(catalog_path) as f:
        data = json.load(f)
    return data


def build_servers_from_catalog(
    selected_ids: list[str],
    cosmic_llm_dir: Path | None = None,
    catalog_path: Path | None = None,
) -> dict[str, Any]:
    """
    Build mcpServers dict from catalog for given server ids.
    Expands {{HOME}} and {{COSMIC_LLM_DIR}} in args and env values.
    """
    data_dir = cosmic_llm_dir or paths.cosmic_llm_dir()
    catalog = load_mcp_catalog(catalog_path)
    entries = {s["id"]: s for s in catalog.get("servers", []) if "id" in s}
    servers: dict[str, Any] = {}
    for sid in selected_ids:
        if sid not in entries:
            continue
        e = entries[sid]
        args = [ _expand_value(a, data_dir) if isinstance(a, str) else a for a in e.get("args", []) ]
        env = { k: _expand_value(v, data_dir) for k, v in e.get("env", {}).items() }
        servers[sid] = {
            "command": e.get("command", ""),
            "args": args,
            "env": env,
        }
    return servers


def load_mcp_config(config_path: Path | None = None) -> dict[str, Any]:
    """Load mcp_config.json. Returns { mcpServers: {} } if missing."""
    from . import paths
    path = config_path or paths.mcp_config_path()
    if not path.exists():
        return {"mcpServers": {}}
    with open(path) as f:
        return json.load(f)


def save_mcp_config(
    config: dict[str, Any],
    config_path: Path | None = None,
) -> None:
    """Write mcp_config.json."""
    from . import paths
    path = config_path or paths.mcp_config_path()
    path.parent.mkdir(parents=True, exist_ok=True)
    with open(path, "w") as f:
        json.dump(config, f, indent=2)


def merge_mcp_servers(
    selected_catalog_ids: list[str],
    cosmic_llm_dir: Path | None = None,
    catalog_path: Path | None = None,
    config_path: Path | None = None,
    merge: bool = True,
) -> dict[str, Any]:
    """
    Build mcp_config with servers from catalog (selected_ids). If merge=True, load
    existing mcp_config, add only missing servers and drop retired ones.
    """
    data_dir = cosmic_llm_dir or paths.cosmic_llm_dir()
    servers = build_servers_from_catalog(
        selected_catalog_ids,
        cosmic_llm_dir=data_dir,
        catalog_path=catalog_path,
    )
    if merge:
        current = load_mcp_config(config_path)
        existing = {
            name: cfg
            for name, cfg in current.get("mcpServers", {}).items()
            if name not in RETIRED_SERVER_IDS
        }
        for name, cfg in servers.items():
            if name not in existing:
                existing[name] = cfg
        current["mcpServers"] = existing
        return current
    return {"mcpServers": servers}
