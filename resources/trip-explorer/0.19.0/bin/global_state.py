"""Explicit external role authority. Loading preferences never authorizes execution."""

from __future__ import annotations

from pathlib import Path
from typing import Any

from role_config import (compare_profile, match_capability, selected_profile, uses_store,
                         validate_role_configuration, with_session_profiles)
from validate_installed import load_global_state
from workflow_doctor import observe_runtime


def load_global_role(
    project: Path, role: str, global_state: Path, *, session_profile: str | None = None,
    session_effort: str | None = None,
) -> tuple[dict[str, Any], dict[str, Any]]:
    documents = load_global_state(project, global_state)
    return load_session_role(project, role, documents, session_profile, session_effort=session_effort, external=True)


def load_session_role(
    project: Path, role: str, documents: dict[str, Any], session_profile: str | None = None,
    *, session_effort: str | None = None, external: bool = False,
) -> tuple[dict[str, Any], dict[str, Any]]:
    """Require exact proof for the effective role at dispatch."""
    config, adapters, proof = (documents[name] for name in ("config", "adapters", "preflight"))
    if session_profile is not None:
        config = with_session_profiles(config, {role: session_profile})
    errors = validate_role_configuration(config, adapters, proof, proof_role=role, runtime=True)
    if errors:
        raise RuntimeError("Invalid role configuration. Correct configuration or repeat preflight: " + "; ".join(errors))
    profile = selected_profile(config, adapters, role, session_effort)
    profile_id = profile["id"]
    adapter_id = profile["adapter"]
    adapter = adapters["adapters"][adapter_id]
    if adapter["kind"] != "builtin-cli":
        raise RuntimeError(f"{profile_id}: manual runtime qualification required")
    runtime = observe_runtime(project, adapter_id, adapter, external=external)
    if uses_store(adapter):
        comparison = match_capability(project, profile, adapter, runtime, proof["receipts"], external=external)
        profile["tested_effort"] = comparison["tested_effort"]
    else:
        comparison = compare_profile(profile_id, profile, adapter, runtime, proof["receipts"], strict=True)
    if comparison["status"] != "matches":
        fields = ", ".join(comparison["missing"] + comparison["drift"])
        raise RuntimeError(f"{profile_id}: check {fields} and repeat affected profile preflight before dispatch")
    return profile, dict(adapter, id=adapter_id, executable=runtime["cli_executable"])
