"""
Local Ollama: detect a running instance and offer its installed models as a provider.

Unlike the catalog providers, the model list is whatever the user has pulled, and
the usable context is what Ollama loads the model with (often 4096), not the
maximum the model advertises. Ollama silently truncates anything longer.
"""
from __future__ import annotations

import json
import os
from typing import Any
from urllib.parse import urlsplit
from urllib.request import ProxyHandler, Request, build_opener

DEFAULT_PORT = 11434
DETECT_TIMEOUT_SECS = 2
LOAD_TIMEOUT_SECS = 180

# Luna's prompt plus tool definitions do not fit comfortably in less.
RECOMMENDED_CONTEXT = 16384

# Limit for one whole reply. Reading Luna's ~4300-token prompt alone can take over
# 5 minutes on a CPU, longer than the server default of 300.
STREAM_TIMEOUT_SECS = 1800

# Families that only embed; used when Ollama is too old to report capabilities.
_EMBEDDING_FAMILIES = {"bert", "nomic-bert"}


def base_url() -> str:
    """Ollama base URL, honouring OLLAMA_HOST the way the ollama CLI does."""
    raw = os.environ.get("OLLAMA_HOST", "").strip()
    default = f"http://127.0.0.1:{DEFAULT_PORT}"
    if not raw:
        return default
    has_scheme = "://" in raw
    try:
        parts = urlsplit(raw if has_scheme else f"http://{raw}")
        port = parts.port
    except ValueError:
        return default
    host = parts.hostname or "127.0.0.1"
    if host in ("0.0.0.0", "::"):  # listen address, not one to connect to
        host = "127.0.0.1"
    if ":" in host:
        host = f"[{host}]"
    if port is None:
        port = {"http": 80, "https": 443}.get(parts.scheme, DEFAULT_PORT) if has_scheme else DEFAULT_PORT
    return f"{parts.scheme}://{host}:{port}{parts.path.rstrip('/')}"


def _request(url: str, payload: dict[str, Any] | None = None, *, timeout: float) -> dict[str, Any]:
    """GET (or POST when payload is given) JSON. Raises OSError / ValueError."""
    data = json.dumps(payload).encode() if payload is not None else None
    req = Request(url, data=data, headers={"Content-Type": "application/json"})
    # A system HTTP proxy must not swallow requests to localhost.
    with build_opener(ProxyHandler({})).open(req, timeout=timeout) as resp:
        body = json.loads(resp.read())
    if not isinstance(body, dict):
        raise ValueError("unexpected response from Ollama")
    return body


def list_models(base: str) -> list[dict[str, Any]] | None:
    """Installed models, or None when Ollama is not reachable."""
    try:
        return _request(f"{base}/api/tags", timeout=DETECT_TIMEOUT_SECS).get("models") or []
    except (OSError, ValueError):
        return None


def _is_usable(model: dict[str, Any]) -> bool:
    """Chat model with tool support: Luna always sends tools, Ollama rejects them otherwise."""
    capabilities = model.get("capabilities")
    if capabilities:
        return "completion" in capabilities and "tools" in capabilities
    return (model.get("details") or {}).get("family") not in _EMBEDDING_FAMILIES


def build_provider(base: str, models: list[dict[str, Any]]) -> dict[str, Any] | None:
    """Provider entry in catalog shape, or None when no installed model is usable."""
    entries = []
    for m in models:
        name = m.get("name")
        if not name or not _is_usable(m):
            continue
        details = m.get("details") or {}
        note = ", ".join(
            str(v) for v in (details.get("parameter_size"), details.get("quantization_level")) if v
        )
        entries.append({
            "id": name,
            "label": name,
            "context_window": details.get("context_length"),
            "note": note or "installed",
        })
    if not entries:
        return None
    return {
        "label": "Ollama (local, no API key)",
        "backend": "ollama",
        "auth": "none",
        "base_url": base,
        "endpoint": f"{base}/v1/chat/completions",
        "default_model_id": entries[0]["id"],
        "models": entries,
    }


def _is_embedding(model: dict[str, Any]) -> bool:
    capabilities = model.get("capabilities")
    if capabilities:
        return "embedding" in capabilities
    return (model.get("details") or {}).get("family") in _EMBEDDING_FAMILIES


def embedding_models(models: list[dict[str, Any]]) -> list[str]:
    return [m["name"] for m in models if m.get("name") and _is_embedding(m)]


def build_embedding(base: str, model: str) -> dict[str, Any] | None:
    """[embedding] settings for a local model, or None when it does not work."""
    endpoint = f"{base}/v1/embeddings"
    try:
        resp = _request(endpoint, {"model": model, "input": "test"}, timeout=LOAD_TIMEOUT_SECS)
        dimensions = len(resp["data"][0]["embedding"])
    except (OSError, ValueError, KeyError, IndexError, TypeError) as e:
        print(f"  Warning: {model} did not return an embedding: {e}")
        return None
    # An explicit empty key keeps the server from sending OPENAI_API_KEY to Ollama.
    return {"endpoint": endpoint, "model": model, "dimensions": dimensions, "api_key": ""}


def ask_embedding(base: str, names: list[str]) -> dict[str, Any] | None:
    """Offer installed embedding models for memory search. None = use OpenAI instead."""
    print("\n  Memory search can use a local Ollama embedding model (private, no API key):")
    for i, name in enumerate(names, 1):
        print(f"    {i}. {name}")
    other = len(names) + 1
    print(f"    {other}. OpenAI (needs an API key)")
    while True:
        raw = input(f"  Choose (1–{other}) [1]: ").strip() or "1"
        if raw.isdecimal() and 1 <= int(raw) <= other:
            break
        print("  Invalid choice.")
    if int(raw) == other:
        return None
    embedding = build_embedding(base, names[int(raw) - 1])
    if embedding:
        print(f"  ✓ {embedding['model']} works ({embedding['dimensions']} dimensions).")
    return embedding


def detect() -> tuple[str, list[dict[str, Any]]] | None:
    """(base URL, installed models) of a running Ollama, or None."""
    base = base_url()
    models = list_models(base)
    if models is None:
        print(f"\n  Ollama: not running at {base} (start it and re-run setup to use local models).")
        return None
    return base, models


def chat_provider(base: str, models: list[dict[str, Any]]) -> dict[str, Any] | None:
    """Say which chat models were found, and return a provider entry if any is usable."""
    provider = build_provider(base, models)
    if provider is None:
        print(f"\n  Ollama: found at {base}, but no installed chat model supports tools, which Luna needs.")
        print("  To use it, run e.g. `ollama pull qwen3:4b` and re-run setup.")
        return None
    usable = len(provider["models"])
    print(f"\n  ✓ Ollama found at {base} ({usable} usable model{'s' if usable != 1 else ''}).")
    skipped = [m["name"] for m in models if m.get("name") and not _is_usable(m) and not _is_embedding(m)]
    if skipped:
        print(f"    Not offered (no tool support): {', '.join(skipped)}")
    return provider


def loaded_context(base: str, model: str) -> int | None:
    """Load the model and return the context size Ollama actually gave it."""
    _request(f"{base}/api/generate", {"model": model, "stream": False}, timeout=LOAD_TIMEOUT_SECS)
    for m in _request(f"{base}/api/ps", timeout=DETECT_TIMEOUT_SECS).get("models") or []:
        if m.get("name") == model:
            return m.get("context_length")
    return None


def larger_context_name(model: str, context: int) -> str:
    """qwen3:4b -> qwen3:4b-luna-16k"""
    name = model if ":" in model.rsplit("/", 1)[-1] else f"{model}:latest"
    return f"{name}-luna-{context // 1024}k"


def prepare_model(base: str, model: str, max_context: int | None) -> tuple[str, int | None]:
    """
    Check the model loads and has room for Luna, offering a larger-context variant if not.
    Returns (model to use, its real context size or None when unknown).
    """
    print(f"\n  Loading {model} to check its context size...")
    try:
        context = loaded_context(base, model)
    except (OSError, ValueError) as e:
        print(f"  Warning: could not load {model}: {e}")
        return model, None
    if context is None:  # e.g. cloud models, or an Ollama too old to report it
        return model, None

    target = min(RECOMMENDED_CONTEXT, max_context or RECOMMENDED_CONTEXT)
    if context >= target:
        print(f"  ✓ Context size: {context} tokens.")
        return model, context

    variant = larger_context_name(model, target)
    print(f"  Ollama runs {model} with only {context} tokens of context. Luna's prompt and tools")
    print("  need more; Ollama silently cuts off what does not fit.")
    print(f"  Setup can create '{variant}' with {target} tokens. It shares the")
    print("  downloaded weights (almost no disk), but uses more memory when running.")
    if input("  Create it? [Y/n]: ").strip().lower() not in ("n", "no"):
        try:
            _request(
                f"{base}/api/create",
                {"model": variant, "from": model, "parameters": {"num_ctx": target}, "stream": False},
                timeout=LOAD_TIMEOUT_SECS,
            )
            variant_context = loaded_context(base, variant)
            print(f"  ✓ Using {variant} ({variant_context or target} tokens).")
            return variant, variant_context or target
        except (OSError, ValueError) as e:
            print(f"  Could not create or load {variant}: {e}")
    print(f"  Using {model} with {context} tokens. To raise it later, set OLLAMA_CONTEXT_LENGTH for")
    print("  the Ollama service and update context_window_size in config.toml.")
    return model, context
