"""Explicit external role authority. Loading preferences never authorizes execution."""

from __future__ import annotations

from pathlib import Path
from typing import Any

from role_config import compare_profile, validate_role_configuration
from validate_installed import read_json, safe_path


PREFERENCES = {
    "testing.coverage": ("minimal", "moderate", "extensive"),
    "reports.format": ("md", "html"),
    "observability.cmux": ("auto", "on", "off"),
}


def load_global_state(project: Path, global_state: Path) -> dict[str, Any]:
    """Read the manager-selected state and resolve only supported project preferences."""
    project = project.resolve(strict=True)
    if not global_state.is_absolute() or ".." in global_state.parts:
        raise ValueError("--global-state requires an absolute path without '..'")
    root = global_state.resolve(strict=True)
    if root != global_state or any(path.is_symlink() for path in (global_state, *global_state.parents)):
        raise ValueError("--global-state must be canonical without symlink components")
    if not root.is_dir() or root.is_relative_to(project):
        raise ValueError("--global-state must be a directory outside the project")
    documents = {}
    for name in ("config", "adapters", "preflight"):
        filename = name + ".json"
        if safe_path(root, filename).stat().st_nlink != 1:
            raise ValueError(f"Global {filename} must be a single-link regular file")
        documents[name] = read_json(root, filename)
    relative = ".agents/trip-explorer/config.json"
    local = read_json(project, relative) if safe_path(project, relative).exists() else {}
    config = documents["config"]
    sources = {key: "global" for key in ("roles", "profiles", "adapters", "preflight")}
    for setting, choices in PREFERENCES.items():
        section, key = setting.split(".")
        override = local.get(section, {})
        if not isinstance(override, dict):
            raise ValueError(f"Invalid project {section} preferences")
        source = "project" if key in override else "global"
        group = override if source == "project" else config.get(section, {})
        if not isinstance(group, dict) or group.get(key) not in choices:
            if setting == "observability.cmux" and isinstance(group, dict) and key not in group:
                sources[setting] = "unset"
                continue
            raise ValueError(f"Select {source} {setting} from {', '.join(choices)}")
        config[section] = {key: group[key]}
        sources[setting] = source
    documents["sources"] = sources
    return documents


def load_global_role(project: Path, role: str, global_state: Path) -> tuple[dict[str, Any], dict[str, Any]]:
    """Return runner-ready copies only for a matching built-in profile."""
    from workflow_doctor import observe_runtime

    documents = load_global_state(project, global_state)
    config, adapters, proof = (documents[name] for name in ("config", "adapters", "preflight"))
    errors = validate_role_configuration(config, adapters, proof, proof_role=role)
    if errors:
        raise RuntimeError("Invalid global roles. Correct configuration or repeat preflight: " + "; ".join(errors))
    profile_id = config["roles"][role]["profile"]
    profile = dict(config["profiles"][profile_id], id=profile_id)
    adapter_id = profile["adapter"]
    adapter = adapters["adapters"][adapter_id]
    if adapter["kind"] != "builtin-cli":
        raise RuntimeError(f"{profile_id}: manual runtime qualification required")
    runtime = observe_runtime(project, adapter_id, adapter, external=True)
    comparison = compare_profile(profile_id, profile, adapter, runtime, proof["receipts"], strict=True)
    if comparison["status"] != "matches":
        fields = ", ".join(comparison["missing"] + comparison["drift"])
        raise RuntimeError(f"{profile_id}: check {fields} and repeat affected profile preflight before dispatch")
    return profile, dict(adapter, id=adapter_id, executable=runtime["cli_executable"])
