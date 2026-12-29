"""
Tests for quick_setup modules. Use temp dirs to avoid touching real config.
"""
from __future__ import annotations

import json
import os
from pathlib import Path

import pytest


def _quick_setup_root() -> Path:
    """Project root (folder containing catalog/, sample_data/, quick_setup package)."""
    return Path(__file__).resolve().parents[1]


@pytest.fixture
def tmp_config_dir(tmp_path):
    """Temporary cosmic_llm-style dir for config.toml, mcp_config.json."""
    d = tmp_path / "cosmic_llm"
    d.mkdir()
    return d


@pytest.fixture
def monkeypatch_paths(tmp_path, tmp_config_dir, monkeypatch):
    """Patch paths to use tmp_path for project root and tmp_config_dir for cosmic_llm."""
    root = _quick_setup_root()
    # Only override cosmic_llm dir so config goes to tmp
    import quick_setup.paths as paths_mod
    original_cosmic = paths_mod.cosmic_llm_dir
    def fake_cosmic():
        return tmp_config_dir
    monkeypatch.setattr(paths_mod, "cosmic_llm_dir", fake_cosmic)
    monkeypatch.setattr(paths_mod, "config_toml_path", lambda: tmp_config_dir / "config.toml")
    monkeypatch.setattr(paths_mod, "mcp_config_path", lambda: tmp_config_dir / "mcp_config.json")
    monkeypatch.setattr(paths_mod, "system_prompt_path", lambda: tmp_config_dir / "system_prompt.md")
    monkeypatch.setattr(paths_mod, "profiles_dir", lambda: tmp_config_dir / "profiles")
    return tmp_config_dir


class TestPaths:
    def test_home(self):
        from quick_setup.paths import home
        assert home().is_dir()
        assert str(home()) == os.path.expanduser("~")

    def test_cosmic_llm_dir(self):
        from quick_setup.paths import cosmic_llm_dir
        d = cosmic_llm_dir()
        assert "cosmic_llm" in str(d)

    def test_config_toml_path(self):
        from quick_setup.paths import config_toml_path
        p = config_toml_path()
        assert p.name == "config.toml"
        assert p.parent.name == "cosmic_llm"


class TestProfileCreator:
    def test_build_model_preset(self):
        from quick_setup.profile_creator import build_model_preset
        p = build_model_preset(
            backend="openai",
            model="gpt-4",
            endpoint="https://api.openai.com/v1/chat/completions",
            api_key="sk-x",
            temperature=0.3,
            max_tokens=4000,
        )
        assert p["backend"] == "openai"
        assert p["model"] == "gpt-4"
        assert p["temperature"] == 0.3
        assert "context_window_size" not in p
        assert "reasoning" not in p
        p = build_model_preset(
            backend="openai", model="gpt-6-luna", endpoint="", api_key="", reasoning_effort="none"
        )
        assert p["reasoning"] == {"effort": "none"}

    def test_build_profile(self):
        from quick_setup.profile_creator import build_profile
        p = build_profile(
            model_preset_name="my_preset",
            prompts=["profiles/me.md"],
            tools_policy="default",
        )
        assert p["model_preset"] == "my_preset"
        assert p["prompts"] == ["profiles/me.md"]
        assert p["tools_policy"] == "default"
        assert "backend" not in p

    def test_build_profile_with_context_window(self):
        from quick_setup.profile_creator import build_profile
        p = build_profile(
            model_preset_name="p",
            context_window_size=128000,
        )
        assert p["context_window_size"] == 128000

    def test_load_save_config(self, tmp_config_dir):
        from quick_setup.profile_creator import load_config, save_config
        path = tmp_config_dir / "config.toml"
        save_config({"default": "p1", "profiles": {}}, config_path=path)
        data = load_config(path)
        assert data["default"] == "p1"
        assert "profiles" in data

    def test_add_or_update_profile(self, tmp_config_dir):
        from quick_setup.profile_creator import (
            load_config,
            add_or_update_profile,
            build_profile,
            build_model_preset,
        )
        path = tmp_config_dir / "config.toml"
        preset = build_model_preset(
            backend="openai",
            model="gpt-4",
            endpoint="https://api.openai.com/v1/chat/completions",
            api_key="k",
        )
        profile = build_profile(model_preset_name="p1", prompts=[], tools_policy="default")
        add_or_update_profile(
            "p1",
            profile,
            set_default=True,
            config_path=path,
            preset_name="p1",
            preset=preset,
        )
        data = load_config(path)
        assert data["default"] == "p1"
        assert "p1" in data["profiles"]
        assert data["profiles"]["p1"]["model_preset"] == "p1"
        assert "p1" in data["model_presets"]
        assert data["model_presets"]["p1"]["backend"] == "openai"
        assert "default" in data["tools_policies"]


class TestMcpConfig:
    def test_load_mcp_catalog(self):
        from quick_setup.mcp_config import load_mcp_catalog
        root = _quick_setup_root()
        path = root / "catalog" / "mcp_servers.json"
        if not path.exists():
            pytest.skip("catalog/mcp_servers.json not found")
        cat = load_mcp_catalog(path)
        assert "servers" in cat
        ids = [s["id"] for s in cat["servers"] if "id" in s]
        assert "markitdown" in ids
        assert "filesystem" not in ids and "skills" not in ids  # embedded
        assert "fetch" in ids

    def test_build_servers_from_catalog(self, tmp_config_dir):
        from quick_setup.mcp_config import build_servers_from_catalog, load_mcp_catalog
        root = _quick_setup_root()
        path = root / "catalog" / "mcp_servers.json"
        if not path.exists():
            pytest.skip("catalog/mcp_servers.json not found")
        servers = build_servers_from_catalog(
            ["fetch", "markitdown"],
            cosmic_llm_dir=tmp_config_dir,
            catalog_path=path,
        )
        assert "fetch" in servers
        assert "markitdown" in servers
        assert servers["fetch"]["command"] == "uvx"
        # {{HOME}} and {{COSMIC_LLM_DIR}} should be expanded (no placeholders left)
        assert "{{" not in str(servers["markitdown"]["args"])

    def test_merge_drops_retired_memory_server(self, tmp_config_dir):
        from quick_setup.mcp_config import merge_mcp_servers
        path = tmp_config_dir / "mcp_config.json"
        path.write_text(json.dumps({
            "mcpServers": {"cosmic-llm-memory": {"command": "x"}, "mine": {"command": "y"}}
        }))
        merged = merge_mcp_servers([], cosmic_llm_dir=tmp_config_dir, config_path=path)
        assert merged["mcpServers"] == {"mine": {"command": "y"}}


class TestDeps:
    def test_commands_required(self):
        from quick_setup.deps import commands_required_for_mcp_catalog
        assert "uvx" in commands_required_for_mcp_catalog()
        assert "npx" in commands_required_for_mcp_catalog()

    def test_find_command_existing(self):
        from quick_setup.deps import find_command
        # At least one of uvx or npx or python3 should be there
        found = find_command("python3") or find_command("uvx") or find_command("npx")
        assert found is not None

    def test_ensure_commands_no_install(self):
        from quick_setup.deps import ensure_commands
        all_ok, msgs = ensure_commands(["uvx", "npx"], install=False)
        assert isinstance(msgs, list)
        assert len(msgs) == 2
        # If both found, all_ok is True
        assert isinstance(all_ok, bool)


class TestPrompts:
    def test_get_personas(self):
        from quick_setup.prompts import get_personas
        p = get_personas()
        assert "luna" in p
        assert "vera" in p
        assert "jude" in p

    def test_get_persona_path(self):
        from quick_setup.prompts import get_persona_path
        root = _quick_setup_root() / "sample_data"
        path = get_persona_path("luna", root)
        assert path.name == "luna.md"
        assert "personas" in str(path)

    def test_install_system_prompt(self, tmp_path):
        from quick_setup.prompts import install_system_prompt
        target = tmp_path / "system_prompt.md"
        install_system_prompt("You are helpful.", system_prompt_path=target)
        assert target.read_text() == "You are helpful."


class TestMainHelpers:
    """Test main module helpers that don't need interactive input."""

    def test_load_catalog(self):
        from quick_setup.main import _load_catalog
        cat = _load_catalog()
        assert "providers" in cat
        assert "openai" in cat["providers"]

    def test_catalog_defaults_exist(self):
        from quick_setup.main import _load_catalog
        for pid, p in _load_catalog()["providers"].items():
            assert p["default_model_id"] in [m["id"] for m in p["models"]], pid
            assert all(m["context_window"] and m["label"] for m in p["models"]), pid

    def test_sample_data_root(self):
        from quick_setup.main import _sample_data_root
        root = _sample_data_root()
        assert root.is_dir()
        assert (root / "personas" / "luna.md").exists()

    def test_suggest_profile_name(self):
        from quick_setup.main import _suggest_profile_name
        name = _suggest_profile_name("luna", "gpt-4.1-mini")
        assert "luna" in name
        assert "gpt" in name or "4" in name

    def test_mcp_catalog_path(self):
        from quick_setup.main import _mcp_catalog_path
        p = _mcp_catalog_path()
        assert p.name == "mcp_servers.json"
        assert p.exists()


class TestOllama:
    TAGS = [
        {
            "name": "gemma3:4b",
            "details": {"family": "gemma3", "context_length": 131072},
            "capabilities": ["completion", "vision"],
        },
        {
            "name": "bge-m3:latest",
            "details": {"family": "bert", "context_length": 8192},
            "capabilities": ["embedding"],
        },
        {
            "name": "qwen3:4b",
            "details": {
                "family": "qwen3",
                "parameter_size": "4.0B",
                "quantization_level": "Q4_K_M",
                "context_length": 262144,
            },
            "capabilities": ["completion", "tools", "thinking"],
        },
    ]

    @pytest.mark.parametrize(
        ("host", "expected"),
        [
            ("", "http://127.0.0.1:11434"),
            ("0.0.0.0", "http://127.0.0.1:11434"),
            ("0.0.0.0:9999", "http://127.0.0.1:9999"),
            ("box.lan", "http://box.lan:11434"),
            ("https://box.lan/", "https://box.lan:443"),
            ("[::1]:11434", "http://[::1]:11434"),
            ("box:notaport", "http://127.0.0.1:11434"),
        ],
    )
    def test_base_url(self, monkeypatch, host, expected):
        from quick_setup import ollama
        monkeypatch.setenv("OLLAMA_HOST", host)
        assert ollama.base_url() == expected

    def test_offers_only_tool_capable_chat_models(self):
        from quick_setup import ollama
        p = ollama.build_provider("http://127.0.0.1:11434", self.TAGS)
        assert [m["id"] for m in p["models"]] == ["qwen3:4b"]
        assert p["default_model_id"] == "qwen3:4b"
        assert p["endpoint"] == "http://127.0.0.1:11434/v1/chat/completions"
        assert ollama.build_provider("http://x", self.TAGS[:2]) is None

    def test_old_ollama_without_capabilities(self):
        from quick_setup import ollama
        tags = [{k: v for k, v in m.items() if k != "capabilities"} for m in self.TAGS]
        p = ollama.build_provider("http://x", tags)
        assert [m["id"] for m in p["models"]] == ["gemma3:4b", "qwen3:4b"]

    def test_not_running(self, monkeypatch):
        from quick_setup import ollama
        monkeypatch.setenv("OLLAMA_HOST", "127.0.0.1:1")
        assert ollama.detect() is None

    def _fake_server(self, monkeypatch, contexts, fail_create=False):
        """contexts: model name -> context size it loads with."""
        from quick_setup import ollama
        calls = []

        def fake(url, payload=None, *, timeout):
            calls.append((url.rsplit("/", 1)[-1], payload))
            if url.endswith("/api/create") and fail_create:
                raise OSError("boom")
            if url.endswith("/api/ps"):
                return {"models": [{"name": n, "context_length": c} for n, c in contexts.items()]}
            return {}

        monkeypatch.setattr(ollama, "_request", fake)
        return calls

    def test_prepare_model_large_enough_does_not_ask(self, monkeypatch):
        from quick_setup import ollama
        self._fake_server(monkeypatch, {"qwen3:4b": 32768})
        assert ollama.prepare_model("http://x", "qwen3:4b", 262144) == ("qwen3:4b", 32768)

    def test_prepare_model_creates_variant(self, monkeypatch):
        from quick_setup import ollama
        calls = self._fake_server(monkeypatch, {"qwen3:4b": 4096, "qwen3:4b-luna-16k": 16384})
        monkeypatch.setattr("builtins.input", lambda _: "")
        assert ollama.prepare_model("http://x", "qwen3:4b", 262144) == ("qwen3:4b-luna-16k", 16384)
        created = [p for name, p in calls if name == "create"]
        assert created[0]["from"] == "qwen3:4b"
        assert created[0]["parameters"] == {"num_ctx": 16384}

    @pytest.mark.parametrize(("answer", "fail_create"), [("n", False), ("y", True)])
    def test_prepare_model_keeps_real_context(self, monkeypatch, answer, fail_create):
        from quick_setup import ollama
        self._fake_server(monkeypatch, {"qwen3:4b": 4096}, fail_create)
        monkeypatch.setattr("builtins.input", lambda _: answer)
        assert ollama.prepare_model("http://x", "qwen3:4b", 262144) == ("qwen3:4b", 4096)

    def test_embedding_models(self):
        from quick_setup import ollama
        assert ollama.embedding_models(self.TAGS) == ["bge-m3:latest"]

    def test_ask_embedding(self, monkeypatch):
        from quick_setup import ollama
        monkeypatch.setattr(ollama, "_request", lambda *a, **k: {"data": [{"embedding": [0.0] * 1024}]})
        monkeypatch.setattr("builtins.input", lambda _: "")
        assert ollama.ask_embedding("http://x", ["bge-m3:latest"]) == {
            "endpoint": "http://x/v1/embeddings",
            "model": "bge-m3:latest",
            "dimensions": 1024,
            "api_key": "",
        }
        monkeypatch.setattr("builtins.input", lambda _: "2")
        assert ollama.ask_embedding("http://x", ["bge-m3:latest"]) is None

    def test_build_embedding_broken_model(self, monkeypatch):
        from quick_setup import ollama
        monkeypatch.setattr(ollama, "_request", lambda *a, **k: {"data": []})
        assert ollama.build_embedding("http://x", "m") is None

    def test_profile_name_has_no_colon(self):
        from quick_setup.main import _suggest_profile_name
        assert _suggest_profile_name("luna", "qwen3:4b-luna-16k") == "luna_qwen3_4b"


class TestLunaFeatures:
    def test_enabled_mcp_for_selection(self):
        from quick_setup.luna_features import enabled_mcp_for_selection

        ids = enabled_mcp_for_selection(["fetch"])
        assert ids == ["filesystem", "skills", "fetch"]

    def test_enabled_mcp_for_selection_dedupes(self):
        from quick_setup.luna_features import enabled_mcp_for_selection

        ids = enabled_mcp_for_selection(["filesystem", "fetch", "fetch"])
        assert ids == ["filesystem", "skills", "fetch"]

    def test_custom_enabled_mcp_survives_rerun(self):
        from quick_setup.luna_features import custom_enabled_mcp, enabled_mcp_for_selection

        data = {"tools_policies": {"default": {
            "enabled_mcp": ["filesystem", "skills", "fetch", "cosmic-llm-memory", "mine"]
        }}}
        custom = custom_enabled_mcp(data, {"fetch", "search"})
        assert enabled_mcp_for_selection(["search", *custom]) == ["filesystem", "skills", "search", "mine"]
        assert custom_enabled_mcp({}, {"fetch"}) == []

    def test_finalize_full_luna_config(self, tmp_config_dir):
        from quick_setup.profile_creator import load_config, save_config
        from quick_setup.luna_features import finalize_full_luna_config

        path = tmp_config_dir / "config.toml"
        save_config({"default": "p1", "profiles": {"p1": {}}, "tools_policies": {"default": {}}}, path)
        summary = finalize_full_luna_config(
            profile_name="p1",
            enabled_mcp=["filesystem", "fetch"],
            chat_api_key="sk-chat",
            chat_backend="openai",
            full_luna=True,
            config_path=path,
        )
        data = load_config(path)
        assert data["tools_policies"]["default"]["enabled_mcp"] == [
            "filesystem",
            "fetch",
        ]
        assert data["embedded_tools"]["shell"]["enabled"] is True
        assert data["embedded_tools"]["time"]["enabled"] is True
        assert data["embedded_tools"]["skills"]["enabled"] is True
        assert data["embedded_tools"]["filesystem"]["allowed_directories"]
        assert data["embedding"]["enabled"] is True
        assert data["embedding"]["api_key"] == "sk-chat"
        assert data["deep_sleep"]["enabled"] is True
        assert data["deep_sleep"]["profile"] == "p1"
        assert data["title_summary"]["title_generation_profile"] == "p1"
        assert summary["embedding_on"] is True
        assert summary["deep_sleep_on"] is True

    def test_finalize_local_embedding(self, tmp_config_dir):
        from quick_setup.profile_creator import load_config, save_config
        from quick_setup.luna_features import build_embedding_config, finalize_full_luna_config

        path = tmp_config_dir / "config.toml"
        save_config({"embedding": build_embedding_config(api_key="sk-old")}, path)
        local = {"endpoint": "http://x/v1/embeddings", "model": "bge-m3", "dimensions": 1024, "api_key": ""}

        def finalize():
            return finalize_full_luna_config(
                profile_name="p1",
                enabled_mcp=[],
                chat_api_key="",
                chat_backend="ollama",
                local_embedding=local,
                config_path=path,
            )

        summary = finalize()
        assert load_config(path)["embedding"] == {"enabled": True, **local}
        assert summary["embedding_on"] and summary["embedding_changed"]
        assert "title_summary" not in load_config(path) and not summary["title_summary_on"]
        assert finalize()["embedding_changed"] is False

    def test_finalize_skips_full_luna_blocks(self, tmp_config_dir):
        from quick_setup.profile_creator import load_config, save_config
        from quick_setup.luna_features import finalize_full_luna_config

        path = tmp_config_dir / "config.toml"
        save_config({"tools_policies": {"default": {"enabled_mcp": []}}}, path)
        summary = finalize_full_luna_config(
            profile_name="p1",
            enabled_mcp=["fetch"],
            chat_api_key="sk-x",
            chat_backend="openai",
            full_luna=False,
            config_path=path,
        )
        data = load_config(path)
        assert data["tools_policies"]["default"]["enabled_mcp"] == ["fetch"]
        assert "embedding" not in data
        assert "deep_sleep" not in data
        assert summary["embedding_on"] is False

    def test_embedding_api_key_from_openai_backend(self):
        from quick_setup.luna_features import embedding_api_key_from_chat

        assert embedding_api_key_from_chat("sk-a", "openai") == "sk-a"
        assert embedding_api_key_from_chat("sk-a", "deepseek") == ""
        assert embedding_api_key_from_chat("sk-a", "openrouter") == ""
        assert embedding_api_key_from_chat("sk-a", "deepseek", "sk-emb") == "sk-emb"
        assert embedding_api_key_from_chat("sk-a", "anthropic", "sk-emb") == "sk-emb"

    def test_chat_backend_needs_embedding_key_prompt(self):
        from quick_setup.luna_features import chat_backend_needs_embedding_key_prompt

        assert chat_backend_needs_embedding_key_prompt("openai") is False
        assert chat_backend_needs_embedding_key_prompt("anthropic") is True
        assert chat_backend_needs_embedding_key_prompt("gemini") is True
        assert chat_backend_needs_embedding_key_prompt("deepseek") is True
        assert chat_backend_needs_embedding_key_prompt("openrouter") is True

    @pytest.mark.parametrize(
        ("embedding_key", "chat_key", "kept"),
        [
            ("sk-deepseek", "sk-deepseek", False),
            ("sk-deepseek", "sk-rotated", False),  # still used by another preset
            ("sk-openai", "sk-deepseek", True),
        ],
    )
    def test_finalize_removes_misdirected_key(self, tmp_config_dir, embedding_key, chat_key, kept):
        from quick_setup.profile_creator import load_config, save_config
        from quick_setup.luna_features import build_embedding_config, finalize_full_luna_config

        path = tmp_config_dir / "config.toml"
        save_config({
            "embedding": build_embedding_config(api_key=embedding_key),
            "model_presets": {
                "old": {"endpoint": "https://api.deepseek.com/chat/completions", "api_key": "sk-deepseek"},
                "oai": {"endpoint": "https://api.openai.com/v1/chat/completions", "api_key": "sk-openai"},
            },
        }, path)
        summary = finalize_full_luna_config(
            profile_name="p1",
            enabled_mcp=[],
            chat_api_key=chat_key,
            chat_backend="deepseek",
            embedding_api_key="",
            config_path=path,
        )
        assert ("embedding" in load_config(path)) is kept
        assert summary["embedding_on"] is False


class TestServerConfig:
    def test_merge_server_into_config(self, tmp_config_dir):
        from quick_setup.profile_creator import load_config
        from quick_setup.server_config import merge_server_into_config
        path = tmp_config_dir / "config.toml"
        merge_server_into_config(host="127.0.0.1", port=9090, api_key="secret", config_path=path)
        data = load_config(path)
        assert data["server"]["host"] == "127.0.0.1"
        assert data["server"]["port"] == 9090
        assert data["server"]["api_key"] == "secret"
        assert data["server"]["stream_timeout_secs"] == 300
        merge_server_into_config(api_key="secret", config_path=path, stream_timeout_secs=1800)
        assert load_config(path)["server"]["stream_timeout_secs"] == 1800

    def test_public_address_survives_a_new_setup(self, tmp_config_dir):
        from quick_setup.profile_creator import load_config
        from quick_setup.server_config import merge_server_into_config
        path = tmp_config_dir / "config.toml"
        merge_server_into_config(api_key="secret", config_path=path)
        assert "public_host" not in load_config(path)["server"]
        merge_server_into_config(
            api_key="secret", config_path=path, public_host="luna.example.com", public_port=8443
        )
        merge_server_into_config(api_key="secret", config_path=path)
        server = load_config(path)["server"]
        assert (server["public_host"], server["public_port"]) == ("luna.example.com", 8443)

    @pytest.mark.parametrize(
        "current, answers, expected",
        [
            ({}, [""], ("", 443)),
            ({}, ["https://x.example/", "x.example", ""], ("x.example", 443)),
            ({"public_host": "old.example", "public_port": 8443}, ["", ""], ("old.example", 8443)),
            ({}, ["x.example", "444"], ("x.example", 444)),
        ],
    )
    def test_ask_public_address(self, monkeypatch, current, answers, expected):
        from quick_setup.main import _ask_public_address
        replies = iter(answers)
        monkeypatch.setattr("builtins.input", lambda _: next(replies))
        assert _ask_public_address(current) == expected

    def test_write_thin_ui_server_config(self, tmp_path):
        from quick_setup.server_config import write_thin_ui_server_config
        path = tmp_path / "server_config.toml"
        write_thin_ui_server_config("localhost", 8080, "key", config_path=path)
        import toml
        data = toml.load(path)
        assert data["host"] == "localhost"
        assert data["port"] == 8080
