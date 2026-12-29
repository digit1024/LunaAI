"""
Luna AI Quick Setup – interactive, opinionated configuration for server + thin_ui.
"""
from __future__ import annotations

import json
import getpass
import os
import sys
from pathlib import Path
from typing import Any

from . import ollama, paths
from .profile_creator import (
    add_or_update_profile,
    build_model_preset,
    build_profile,
    load_config,
)
from .server_config import merge_server_into_config, write_thin_ui_server_config, thin_ui_connect_host
from .mcp_config import (
    RETIRED_SERVER_IDS,
    load_mcp_catalog,
    load_mcp_config,
    merge_mcp_servers,
    save_mcp_config,
)
from .deps import commands_required_for_mcp_catalog, ensure_commands
from .systemd_setup import install_user_service
from .skills_install import install_self_config_skill
from .prompts import (
    get_personas,
    install_system_prompt,
    install_persona_as_profile_prompt,
    get_persona_path,
)
from .luna_features import (
    custom_enabled_mcp,
    enabled_mcp_for_selection,
    finalize_full_luna_config,
    chat_backend_needs_embedding_key_prompt,
)

_INVALID_CHOICE = "  Invalid choice."


def _project_root() -> Path:
    return Path(__file__).resolve().parents[1]


def _load_catalog() -> dict[str, Any]:
    # Project root = directory containing the quick_setup package (e.g. quick_setup/)
    root = _project_root()
    catalog_path = root / "catalog" / "providers_models.json"
    if not catalog_path.exists():
        raise FileNotFoundError(f"Catalog not found: {catalog_path}")
    with open(catalog_path) as f:
        return json.load(f)


def _sample_data_root() -> Path:
    root = _project_root()
    sample_dir = root / "sample_data"
    if sample_dir.is_dir():
        return sample_dir
    return root


def _ask_provider(catalog: dict[str, Any]) -> tuple[str, dict[str, Any]]:
    providers = catalog.get("providers", {})
    choices = list(providers.keys())
    print("\n  Provider:")
    for i, pid in enumerate(choices, 1):
        p = providers[pid]
        print(f"    {i}. {p.get('label', pid)}")
    while True:
        raw = input(f"  Choose (1–{len(choices)}) [1]: ").strip() or "1"
        try:
            idx = int(raw)
            if 1 <= idx <= len(choices):
                return choices[idx - 1], providers[choices[idx - 1]]
        except ValueError:
            pass
        print(_INVALID_CHOICE)


def _ask_model(provider: dict[str, Any]) -> tuple[str, int | None]:
    models = provider.get("models", [])
    default_id = provider.get("default_model_id", models[0]["id"] if models else "")
    print("\n  Model (suggested default: fast & cheap, not slowest):")
    for i, m in enumerate(models, 1):
        note = " [default]" if m.get("id") == default_id else ""
        print(f"    {i}. {m.get('label', m['id'])} – {m.get('note', '')}{note}")
    while True:
        raw = input(f"  Choose (1–{len(models)}) [{default_id}]: ").strip()
        if not raw:
            return default_id, next((m.get("context_window") for m in models if m.get("id") == default_id), None)
        try:
            idx = int(raw)
            if 1 <= idx <= len(models):
                m = models[idx - 1]
                return m["id"], m.get("context_window")
        except (ValueError, KeyError):
            pass
        print(_INVALID_CHOICE)


def _ask_api_key(provider_label: str) -> str:
    print(f"\n  API key for {provider_label}:")
    return getpass.getpass("  Key (hidden): ").strip()


def _subscription_signin(provider_id: str) -> str:
    """
    Sign-in check for subscription backends (`"auth": "subscription"`).
    No API key is required; these use vendor OAuth (vendored from IronClaw,
    see docs/subscription_providers.md). Returns an optional long-lived token
    to store in the profile's api_key field (claude_pro only — the others
    reuse vendor CLI logins or sign in on the first message).
    """
    home = Path.home()
    print(f"\n  Subscription provider: {provider_id} (no API key needed)")

    if provider_id == "claude_pro":
        if os.environ.get("ANTHROPIC_OAUTH_TOKEN", "").strip():
            print("  ✓ ANTHROPIC_OAUTH_TOKEN is set — it will be used.")
            return ""
        creds = home / ".claude" / ".credentials.json"
        if creds.exists() or sys.platform == "darwin":
            where = str(creds) if creds.exists() else "macOS Keychain"
            print(f"  ✓ Found Claude Code login ({where}) — nothing to paste.")
            print("    Luna renews that token itself and writes the rotated pair back,")
            print("    so it keeps working on a headless host.")
        else:
            print("  No Claude Code credentials found here. Any of these works:")
            print("    - sign in with `claude login` on this host (or copy its")
            print("      ~/.claude/.credentials.json here) — Luna renews it for you;")
            print("    - `claude setup-token` on a machine with a browser (~1 year),")
            print("      pasted below;")
            print("    - a regular Anthropic API key (sk-ant-api03…, per-token billing).")
        raw = getpass.getpass(
            "  Paste a setup-token / API key (blank to use the Claude Code login): "
        ).strip()
        if raw:
            print("  ✓ Stored in this profile's preset (api_key field).")
        return raw

    if provider_id == "chatgpt_plus":
        auth = home / ".codex" / "auth.json"
        mode = None
        if auth.exists():
            try:
                data = json.loads(auth.read_text())
                mode = data.get("auth_mode")
                if mode is None and (data.get("tokens") or {}).get("access_token"):
                    mode = "chatgpt"  # older Codex files omit auth_mode
            except (OSError, ValueError):
                mode = None
        if mode == "chatgpt":
            print(f"  ✓ Found Codex CLI ChatGPT login ({auth}) — it will be reused.")
        elif mode == "apiKey":
            print(f"  ⚠ {auth} is in API-key mode — subscription needs a ChatGPT login.")
            print("    Run `codex login` (choose ChatGPT), or sign in on first message.")
        else:
            print("  No Codex CLI ChatGPT login here. That's fine: on the first message")
            print("  Luna prints a one-time device code — open it on your phone, no")
            print("  browser needed on this host. Sessions persist automatically.")
        return ""

    print("  Unknown subscription provider — configure sign-in manually per docs.")
    return ""


def _ask_personality() -> str:
    personas = get_personas()
    ids = list(personas.keys())
    print("\n  Personality (system prompt):")
    for i, pid in enumerate(ids, 1):
        print(f"    {i}. {personas[pid]}")
    while True:
        raw = input(f"  Choose (1–{len(ids)}) [1]: ").strip() or "1"
        try:
            idx = int(raw)
            if 1 <= idx <= len(ids):
                return ids[idx - 1]
        except ValueError:
            pass
        print(_INVALID_CHOICE)


def _ask_temperature() -> float:
    raw = input("\n  Temperature [0.3]: ").strip() or "0.3"
    try:
        v = float(raw)
        if 0 <= v <= 2:
            return v
    except ValueError:
        pass
    return 0.3


def _ask_max_tokens(default: int) -> int:
    raw = input(f"  Max tokens [{default}]: ").strip() or str(default)
    try:
        return max(1, int(raw))
    except ValueError:
        return default


def _suggest_profile_name(persona_id: str, model_id: str) -> str:
    m = model_id.replace("/", "_").replace(":", "_").split("-")[0][:12]
    return f"{persona_id}_{m}"


def _ask_profile_name(suggested: str) -> str:
    raw = input(f"\n  Profile name [{suggested}]: ").strip() or suggested
    return raw.strip() or suggested


def _clamp_port(port: int) -> int:
    """Ensure port is in valid range 1-65535."""
    return max(1, min(65535, port))


def _ask_server() -> tuple[str, int, str]:
    print("\n  Server API (Luna backend):")
    host = input("  Host [127.0.0.1]: ").strip() or "127.0.0.1"
    port_raw = input("  Port [8080]: ").strip() or "8080"
    try:
        port = _clamp_port(int(port_raw))
        if port != int(port_raw):
            print("  Port adjusted to valid range 1-65535.")
    except ValueError:
        port = 8080
    api_key = input("  Server API key (blank = generate): ").strip()
    return host, port, api_key


def _ask_public_address(current: dict[str, Any]) -> tuple[str, int]:
    """Address for `cosmic_llm --pair`, which checks it in detail. Blank = none."""
    print("\n  Public address of this server, if it has one with HTTPS (reverse proxy, tunnel).")
    print("  Used to connect your phone with a QR code.")
    known = current.get("public_host", "")
    while True:
        host = input(f"  Name, e.g. luna.example.com [{known or 'none'}]: ").strip() or known
        if not any(c in host for c in "/@[] "):
            break
        print("  Only the name, without https://, a path or a user name.")
    if not host:
        return "", 443
    default_port = current.get("public_port", 443)
    raw = input(f"  Public port [{default_port}]: ").strip()
    return host, int(raw) if raw.isdigit() else default_port


def _mcp_catalog_path() -> Path:
    return _project_root() / "catalog" / "mcp_servers.json"


def _catalog_mcp_ids() -> set[str]:
    return {s["id"] for s in load_mcp_catalog(_mcp_catalog_path()).get("servers", []) if "id" in s}


def _ask_mcp_servers_from_catalog() -> list[str]:
    """Returns the selected catalog ids."""
    catalog_path = _mcp_catalog_path()
    if not catalog_path.exists():
        print("  MCP catalog not found at", catalog_path, "– skipping MCP server selection.")
        return []
    catalog = load_mcp_catalog(catalog_path)
    servers = catalog.get("servers", [])
    if not servers:
        print("  MCP catalog is empty – skipping MCP server selection.")
        return []
    print("\n  MCP servers (no-setup only; pick by number, comma-separated or 'all'):")
    for i, s in enumerate(servers, 1):
        print(f"    {i}. {s.get('label', s.get('id', ''))} – {s.get('note', '')}")
    raw = input("  Which to add? [all]: ").strip().lower() or "all"
    if raw == "all":
        selected_ids = list(dict.fromkeys([s["id"] for s in servers if "id" in s]))
    else:
        selected_ids = []
        for part in raw.split(","):
            part = part.strip()
            try:
                idx = int(part)
                if 1 <= idx <= len(servers) and "id" in servers[idx - 1]:
                    selected_ids.append(servers[idx - 1]["id"])
            except ValueError:
                pass
        selected_ids = list(dict.fromkeys(selected_ids))  # dedupe
    return selected_ids


def _ask_full_luna() -> bool:
    raw = input(
        "\n  Enable memory RAG, deep sleep, and auto conversation titles? [Y/n]: "
    ).strip().lower()
    return raw not in ("n", "no")


def _ask_embedding_api_key() -> str:
    print("\n  Memory embeddings use OpenAI-compatible API (text-embedding-3-small).")
    return getpass.getpass("  OpenAI API key for embeddings (hidden): ").strip()


def _print_setup_summary(
    *,
    profile_name: str,
    feature_summary: dict[str, Any],
    systemd_installed: bool,
) -> None:
    print("\n  —— Setup summary ——")
    print(f"  Default profile:     {profile_name}")
    mcp_list = feature_summary.get("enabled_mcp") or []
    if mcp_list:
        print(f"  MCP enabled in policy: {', '.join(mcp_list)}")
    else:
        print("  MCP enabled in policy: (none)")
    print(
        "  Memory RAG (embedding):",
        "on" if feature_summary.get("embedding_on") else "off",
    )
    print(
        "  Deep sleep:          ",
        "on" if feature_summary.get("deep_sleep_on") else "off",
    )
    print(
        "  Auto titles:         ",
        "on" if feature_summary.get("title_summary_on") else "off",
    )
    print(f"\n  Config:    {paths.config_toml_path()}")
    print(f"  Thin UI:   {paths.thin_ui_server_config_path()}")
    print(f"  MCP JSON:  {paths.mcp_config_path()}")
    print(f"  Skills:    {paths.skills_dir()}")
    if systemd_installed:
        print(f"  Systemd:   {paths.luna_server_service_path()}")
        print("  Run at boot (no login): loginctl enable-linger $USER")
        print("  Check service: systemctl --user status luna-server.service")
    if feature_summary.get("deep_sleep_on"):
        print("  Test deep sleep:  cosmic_llm --deep-sleep")
    print("\n  Connect: run luna-thin (or: cargo run -p luna_thin_ui from LunaAI repo).")
    print("  Connect your phone: cosmic_llm --pair (shows a QR code with your API key)")
    print("  Done.")


def _ensure_toml() -> None:
    """Ensure the 'toml' package is available; try to install if missing."""
    try:
        import toml  # noqa: F401
        return
    except ImportError:
        pass
    print("  Python package 'toml' required for writing config. Installing...")
    import subprocess
    r = subprocess.run(
        [sys.executable, "-m", "pip", "install", "toml"],
        capture_output=True,
        text=True,
        timeout=60,
    )
    if r.returncode == 0:
        print("  ✓ toml installed")
        return
    print("  Could not install toml. Run: pip install toml")
    print("  Then run this setup again.")
    sys.exit(1)


def run() -> None:
    print("  Luna AI Quick Setup")
    print("  —————————————————")
    _ensure_toml()
    # Ensure commands needed for MCP (uvx, npx) are installed
    required = commands_required_for_mcp_catalog()
    print("\n  Checking dependencies (uvx, npx for MCP):")
    all_ok, msgs = ensure_commands(required, install=True)
    for m in msgs:
        print(m)
    # Load catalog early so missing file fails before any other prompts (F7)
    catalog = _load_catalog()
    if not all_ok:
        print("  Some tools are missing. You can still continue; MCP servers that need them will fail until installed.")
        if input("  Continue anyway? [Y/n]: ").strip().lower() in ("n", "no"):
            sys.exit(1)
    sample_root = _sample_data_root()

    # 1) Provider & model & API key (subscription providers: OAuth sign-in check)
    local_ollama = ollama.detect()
    ollama_provider = ollama.chat_provider(*local_ollama) if local_ollama else None
    if ollama_provider:
        catalog["providers"]["ollama"] = ollama_provider
    provider_id, provider = _ask_provider(catalog)
    model_id, context_window = _ask_model(provider)
    is_subscription = provider.get("auth") == "subscription"
    if is_subscription:
        api_key = _subscription_signin(provider_id)
    elif provider.get("auth") == "none":
        api_key = ""
        model_id, context_window = ollama.prepare_model(
            provider["base_url"], model_id, context_window
        )
    else:
        api_key = _ask_api_key(provider.get("label", provider_id))
    backend = provider.get("backend", provider_id)
    reasoning_effort = next(
        (m.get("reasoning_effort") for m in provider["models"] if m["id"] == model_id), None
    )
    if not api_key and provider.get("auth") not in ("none", "subscription"):
        print("  Warning: API key is empty; this profile may fail until you add a key to config.")
    endpoint = provider.get("endpoint", "")

    # 2) Personality
    persona_id = _ask_personality()
    temperature = _ask_temperature()
    # Cloud models count their thinking towards this limit; local contexts are small.
    max_tokens = _ask_max_tokens(4000 if backend == "ollama" else 16000)
    profile_name = _ask_profile_name(_suggest_profile_name(persona_id, model_id))

    # Install system prompt (global) from persona; set prompts if we created the file
    prompts: list[str] = []
    persona_path = get_persona_path(persona_id, sample_root)
    if persona_path.exists():
        install_system_prompt(persona_path.read_text(encoding="utf-8"))
        install_persona_as_profile_prompt(persona_id, profile_name, sample_root)
        prompts = [f"profiles/{profile_name}.md"]
    else:
        print("  Warning: Persona file not found (sample_data/personas); profile will have no per-profile prompt.")

    # 3) Create model preset + profile (config refinement shape)
    preset_name = profile_name
    preset = build_model_preset(
        backend=backend,
        model=model_id,
        endpoint=endpoint.strip() or "https://api.openai.com/v1/chat/completions",
        api_key=api_key,
        temperature=temperature,
        max_tokens=max_tokens,
        context_window_size=context_window,
        reasoning_effort=reasoning_effort,
    )
    profile = build_profile(
        model_preset_name=preset_name,
        prompts=prompts,
        tools_policy="default",
        hidden=False,
        summarize_threshold=0.7,
        context_window_size=context_window,
    )
    add_or_update_profile(
        profile_name,
        profile,
        set_default=True,
        preset_name=preset_name,
        preset=preset,
    )
    print(f"\n  Profile '{profile_name}' and model preset '{preset_name}' written to config.toml.")

    # 4) Server
    host, port, server_api_key = _ask_server()
    public_host, public_port = _ask_public_address(load_config().get("server", {}))
    server_options: dict[str, Any] = {}
    if backend == "ollama":
        server_options["stream_timeout_secs"] = ollama.STREAM_TIMEOUT_SECS
        print("  Note: without a GPU, the first reply can take several minutes.")
    server_api_key = merge_server_into_config(
        host=host,
        port=port,
        api_key=server_api_key,
        public_host=public_host,
        public_port=public_port,
        **server_options,
    )
    thin_ui_path = write_thin_ui_server_config(host=host, port=port, api_key=server_api_key)
    connect_host = thin_ui_connect_host(host)
    print("  Server section written to config.toml.")
    print(f"  Thin UI configured: {thin_ui_path} → {connect_host}:{port} (run luna-thin to connect).")
    print(f"  Server API key: {server_api_key}")
    if host.strip() == "0.0.0.0":
        print("  (Thin UI uses localhost → same-machine only; for remote access edit server_config.toml host.)")
        print("  WARNING: binding 0.0.0.0 exposes the privileged agent on the LAN — keep api_key secret.")

    # 4b) Install self_config skill (for the embedded skills tool)
    ok, msg = install_self_config_skill(_project_root())
    if ok:
        print(f"  {msg}")
    else:
        print("  ", msg)

    # 5) MCP (from catalog: no-setup servers only)
    selected_ids = _ask_mcp_servers_from_catalog()
    retired = [sid for sid in RETIRED_SERVER_IDS if sid in load_mcp_config().get("mcpServers", {})]
    if selected_ids or retired:
        mcp_config = merge_mcp_servers(
            selected_catalog_ids=selected_ids,
            cosmic_llm_dir=paths.cosmic_llm_dir(),
            catalog_path=_mcp_catalog_path(),
            merge=True,
        )
        save_mcp_config(mcp_config)
        print("  mcp_config.json written.")
        for sid in retired:
            print(f"  Removed MCP server '{sid}': its tools are now built into Luna.")
    else:
        print("  Skipped MCP servers.")

    # 5b) Full Luna: tools_policy enabled_mcp + embedding + deep_sleep + titles
    full_luna = _ask_full_luna()
    embedding_api_key: str | None = None
    local_embedding: dict[str, Any] | None = None
    if full_luna and chat_backend_needs_embedding_key_prompt(backend):
        if local_ollama:
            base, models = local_ollama
            names = ollama.embedding_models(models)
            if names:
                local_embedding = ollama.ask_embedding(base, names)
            else:
                print("\n  Tip: for local memory search, run `ollama pull bge-m3` and re-run setup.")
        if not local_embedding:
            embedding_api_key = _ask_embedding_api_key()
        if not local_embedding and not embedding_api_key:
            print(
                "  Warning: No embedding API key; memory RAG will stay off "
                "(set [embedding] in config.toml or OPENAI_API_KEY)."
            )

    enabled_mcp = enabled_mcp_for_selection(
        [*selected_ids, *custom_enabled_mcp(load_config(), _catalog_mcp_ids())]
    )
    feature_summary = finalize_full_luna_config(
        profile_name=profile_name,
        enabled_mcp=enabled_mcp,
        chat_api_key=api_key,
        chat_backend=backend,
        full_luna=full_luna,
        embedding_api_key=embedding_api_key,
        local_embedding=local_embedding,
    )
    if enabled_mcp:
        print(f"  tools_policies.default.enabled_mcp = {enabled_mcp}")
    if feature_summary.get("embedding_on"):
        print("  [embedding] enabled for memory RAG.")
    if feature_summary.get("embedding_changed"):
        print("  The embedding model changed. Rebuild the memory index once: cosmic_llm --reorganize-memories")
    if feature_summary.get("deep_sleep_on"):
        print(f"  [deep_sleep] enabled (profile={profile_name}).")
    if feature_summary.get("title_summary_on"):
        print("  [title_summary] enabled for auto titles.")
    elif full_luna:
        print("  Auto titles left off: with Ollama they would hold up chat replies.")

    # 6) User systemd: install service, enable and start
    installed_binary = Path("/usr/bin/cosmic_llm")
    dev_binary = _project_root().parent / "target" / "release" / "cosmic_llm"
    # Prefer installed binary when running from /usr/share (deb install); else dev if present
    if _project_root().resolve().parts[:3] == ("/", "usr", "share"):
        default_binary = installed_binary
    else:
        default_binary = dev_binary if dev_binary.exists() else installed_binary
    systemd_installed = False
    if input("\n  Install Luna server in user systemd (enable + start)? [Y/n]: ").strip().lower() not in ("n", "no"):
        binary_raw = input(f"  Path to cosmic_llm binary [{default_binary}]: ").strip() or str(default_binary)
        ok, msg = install_user_service(Path(binary_raw))
        systemd_installed = ok
        if ok:
            print(" ", msg)
        else:
            print("  ", msg)
            print("  You can install later: systemctl --user enable luna-server.service && systemctl --user start luna-server.service")

    _print_setup_summary(
        profile_name=profile_name,
        feature_summary=feature_summary,
        systemd_installed=systemd_installed,
    )


def main() -> None:
    run()


if __name__ == "__main__":
    main()
