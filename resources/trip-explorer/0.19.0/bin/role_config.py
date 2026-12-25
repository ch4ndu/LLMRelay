#!/usr/bin/env python3
"""Validate provider-neutral TRIP role, adapter, and preflight configuration."""

from __future__ import annotations

import re
from pathlib import Path
from typing import Any

import capability_store


ROLE_REQUIREMENTS = {
    "explorer": ("read-only", "retained"),
    "plan_reviewer": ("read-only", "retained"),
    "implementer": ("workspace-write", "retained"),
    "code_reviewer": ("read-only", "retained"),
    "final_verifier": ("read-only", "fresh"),
}
ADAPTER_KINDS = ("native-agent", "builtin-cli", "custom-cli")
BUILTIN_CLIS = ("codex", "claude", "agy")
ALLOWED_ARGUMENT_PLACEHOLDERS = {
    "{authority}",
    "{completion_file}",
    "{effort}",
    "{model}",
    "{project}",
    "{prompt_file}",
    "{result_file}",
    "{service_tier}",
    "{session_id}",
}
SECRET_KEY_PARTS = ("api_key", "password", "secret", "token")


MODEL_IDS = {
    "claude": (
        r"claude-(?:opus|sonnet|haiku|fable)-[1-9][0-9]*-[0-9]{1,2}(?:-20[0-9]{6})?"
        r"|claude-(?:opus|sonnet|haiku)-[1-9][0-9]*-20[0-9]{6}"
        r"|claude-3(?:-[57])?-(?:opus|sonnet|haiku)-20[0-9]{6}"
    ),
    "codex": r"gpt-[1-9][0-9]*\.[0-9]+(?:-codex|-astra|-sol)?(?:-mini|-max)?",
}


def uses_store(adapter: dict) -> bool:
    return adapter.get("kind") == "builtin-cli" and adapter.get("builtin") in ("codex", "claude")


def _shared_effort(builtin: str, model: str, effort: str | None) -> bool:
    return (builtin, model) in (("codex", "gpt-6.3-astra"), ("claude", "claude-opus-5-6")) and effort in ("medium", "high")


def _effort_scope(builtin: str, model: str, effort: str | None) -> list[str | None]:
    return ["medium", "high"] if _shared_effort(builtin, model, effort) else [effort]


def parse_session_efforts(values: list[str]) -> dict[str, str]:
    try:
        return parse_session_profiles(values)
    except ValueError as error:
        raise ValueError("--session-effort requires one ROLE=EFFORT per known role") from error


def selected_profile(config: dict, adapters: dict, role: str, effort: str | None = None) -> dict:
    name = config["roles"][role]["profile"]
    profile = dict(config["profiles"][name], id=name)
    if effort is not None:
        adapter = adapters["adapters"][profile["adapter"]]
        if not uses_store(adapter) or not _shared_effort(adapter["builtin"], profile["model"], effort):
            raise ValueError(f"unsupported session effort for {role}")
        profile["effort"] = effort
    return profile


def parse_session_profiles(values: list[str]) -> dict[str, str]:
    """Parse explicit per-conversation selections without last-option-wins behavior."""
    selections: dict[str, str] = {}
    for value in values:
        role, _, profile = value.partition("=")
        if role not in ROLE_REQUIREMENTS or not profile.strip() or "=" in profile:
            raise ValueError("--session-profile requires ROLE=PROFILE with a known role")
        if role in selections:
            raise ValueError(f"duplicate session selection for {role}")
        selections[role] = profile
    return selections


def with_session_profiles(config: dict[str, Any], overrides: dict[str, str]) -> dict[str, Any]:
    """Resolve selections only from this installation, keeping saved bindings intact."""
    if not isinstance(config, dict):
        raise ValueError("config must be an object")
    roles, profiles = config.get("roles"), config.get("profiles")
    if not isinstance(roles, dict) or not isinstance(profiles, dict):
        raise ValueError("session selection requires configured roles and profiles")
    bindings = roles.copy()
    for role, name in overrides.items():
        if role not in ROLE_REQUIREMENTS or not isinstance(roles.get(role), dict):
            raise ValueError(f"unknown session role: {role}")
        if not isinstance(name, str) or not name.strip() or not isinstance(profiles.get(name), dict):
            raise ValueError(f"unknown session profile for {role}: {name}")
        authority, session = ROLE_REQUIREMENTS[role]
        if profiles[name].get("authority") != authority or profiles[name].get("session") != session:
            raise ValueError(f"role {role} requires authority {authority} and session {session}")
        bindings[role] = dict(roles[role], profile=name)
    return dict(config, roles=bindings)


def is_antigravity(value: object) -> bool:
    if not isinstance(value, str):
        return False
    name = value.strip().lower().replace("\\", "/").rsplit("/", 1)[-1].removesuffix(".exe")
    return name in {"agy", "antigravity", "antigravity-acp", "google-antigravity", "google antigravity"}


def _contains_secret(value: Any, path: str = "") -> list[str]:
    problems: list[str] = []
    if isinstance(value, dict):
        for key, item in value.items():
            child = f"{path}.{key}" if path else str(key)
            normalized = str(key).lower().replace("-", "_")
            if any(part in normalized for part in SECRET_KEY_PARTS):
                problems.append(f"secret-like field is forbidden: {child}")
            problems.extend(_contains_secret(item, child))
    elif isinstance(value, list):
        for index, item in enumerate(value):
            problems.extend(_contains_secret(item, f"{path}[{index}]"))
    return problems


def _capabilities(adapter: dict[str, Any]) -> dict[str, bool]:
    value = adapter.get("capabilities")
    return value if isinstance(value, dict) else {}


def _argument_placeholders(argument: str) -> set[str]:
    found: set[str] = set()
    cursor = 0
    while cursor < len(argument):
        start = argument.find("{", cursor)
        if start < 0:
            break
        end = argument.find("}", start + 1)
        if end < 0:
            found.add(argument[start:])
            break
        found.add(argument[start : end + 1])
        cursor = end + 1
    return found


def validate_role_configuration(
    config: object,
    adapters: object,
    preflight: object,
    *,
    proof_role: str | None = None,
    bound_only: bool = False,
    runtime: bool = False,
) -> list[str]:
    """Validate shared invariants, optionally checking proof only for active bindings or one role."""
    problems: list[str] = []
    if not isinstance(config, dict):
        return ["config must be an object"]
    if not isinstance(adapters, dict):
        return ["adapters must be an object"]
    if not isinstance(preflight, dict):
        return ["preflight must be an object"]

    problems.extend(_contains_secret(config, "config"))
    problems.extend(_contains_secret(adapters, "adapters"))
    problems.extend(_contains_secret(preflight, "preflight"))

    adapter_map = adapters.get("adapters")
    if not isinstance(adapter_map, dict) or not adapter_map:
        problems.append("adapters.adapters must be a nonempty object")
        adapter_map = {}
    for adapter_id, value in adapter_map.items():
        if not isinstance(adapter_id, str) or not adapter_id:
            problems.append("adapter ids must be nonempty strings")
            continue
        if not isinstance(value, dict):
            problems.append(f"adapter must be an object: {adapter_id}")
            continue
        kind = value.get("kind")
        if kind not in ADAPTER_KINDS:
            problems.append(f"invalid adapter kind for {adapter_id}")
        provider = value.get("provider")
        if not isinstance(provider, str) or not provider:
            problems.append(f"adapter provider is required: {adapter_id}")
        if kind == "builtin-cli" and value.get("builtin") == "agy":
            if provider != "google" and not is_antigravity(provider):
                problems.append(f"AGY requires a Google Antigravity provider: {adapter_id}")
        elif is_antigravity(value.get("executable")) or (kind == "builtin-cli" and is_antigravity(provider)):
            problems.append(f"Use the AGY built-in adapter for direct Antigravity CLI calls: {adapter_id}")
        capabilities = _capabilities(value)
        for capability in ("fresh_session", "read_only", "resume", "workspace_write"):
            if not isinstance(capabilities.get(capability), bool):
                problems.append(f"adapter capability {capability} must be boolean: {adapter_id}")
        if kind == "builtin-cli":
            if value.get("builtin") not in BUILTIN_CLIS:
                problems.append(f"invalid builtin CLI adapter: {adapter_id}")
            if not isinstance(value.get("executable"), str) or not value.get("executable"):
                problems.append(f"builtin CLI executable is required: {adapter_id}")
        if kind == "custom-cli":
            if not isinstance(value.get("executable"), str) or not value.get("executable"):
                problems.append(f"custom CLI executable is required: {adapter_id}")
            invocation = value.get("invocation")
            arguments = invocation.get("arguments") if isinstance(invocation, dict) else None
            if not isinstance(arguments, list) or not arguments or not all(isinstance(item, str) for item in arguments):
                problems.append(f"custom CLI arguments must be a nonempty string array: {adapter_id}")
            else:
                for argument in arguments:
                    placeholders = _argument_placeholders(argument)
                    unknown = placeholders - ALLOWED_ARGUMENT_PLACEHOLDERS
                    if unknown:
                        problems.append(f"custom CLI argument has unsupported placeholders for {adapter_id}")
                    if any(value in argument for value in ("$(`", "$(", "`", "${")):
                        problems.append(f"custom CLI arguments must not use shell evaluation: {adapter_id}")

    roles = config.get("roles")
    profiles = config.get("profiles")
    if not isinstance(roles, dict):
        problems.append("config.roles must be an object")
        roles = {}
    if set(roles) != set(ROLE_REQUIREMENTS):
        problems.append(f"config.roles must contain exactly: {sorted(ROLE_REQUIREMENTS)}")
    if not isinstance(profiles, dict) or not profiles:
        problems.append("config.profiles must be a nonempty object")
        profiles = {}

    for role, requirement in ROLE_REQUIREMENTS.items():
        role_value = roles.get(role)
        profile_id = role_value.get("profile") if isinstance(role_value, dict) else None
        if not isinstance(profile_id, str) or profile_id not in profiles:
            problems.append(f"role {role} must reference an existing profile")
            continue
        profile = profiles[profile_id]
        if not isinstance(profile, dict):
            problems.append(f"profile must be an object: {profile_id}")
            continue
        adapter_id = profile.get("adapter")
        if not isinstance(adapter_id, str) or adapter_id not in adapter_map:
            problems.append(f"profile {profile_id} must reference an existing adapter")
            continue
        for field in ("provider", "model"):
            if not isinstance(profile.get(field), str) or not profile.get(field):
                problems.append(f"profile {profile_id} requires {field}")
        for field in ("effort", "service_tier"):
            if profile.get(field) is not None and (not isinstance(profile[field], str) or not profile[field]):
                problems.append(f"profile {profile_id} {field} must be a nonempty string when supplied")
        authority, session = requirement
        if profile.get("authority") != authority:
            problems.append(f"role {role} requires authority {authority}")
        if profile.get("session") != session:
            problems.append(f"role {role} requires session {session}")
        adapter = adapter_map[adapter_id]
        if not isinstance(adapter, dict):
            continue
        if adapter.get("kind") == "builtin-cli" and adapter.get("builtin") == "claude" and profile.get("service_tier"):
            problems.append(f"Claude builtin CLI does not support service_tier for profile {profile_id}")
        if adapter.get("kind") == "builtin-cli" and adapter.get("builtin") == "agy":
            if profile.get("service_tier"):
                problems.append(f"AGY does not support service_tier for profile {profile_id}")
            if profile.get("effort") not in (None, "none", "low", "medium", "high", "xhigh", "max"):
                problems.append(f"invalid AGY effort for profile {profile_id}")
        if profile.get("provider") != adapter.get("provider"):
            problems.append(
                f"profile {profile_id} provider must match adapter {adapter_id}"
            )
        capabilities = _capabilities(adapter)
        if authority == "read-only" and capabilities.get("read_only") is not True:
            problems.append(f"adapter {adapter_id} cannot enforce read-only for role {role}")
        if authority == "workspace-write" and capabilities.get("workspace_write") is not True:
            problems.append(f"adapter {adapter_id} cannot provide workspace-write for role {role}")
        if session == "fresh" and capabilities.get("fresh_session") is not True:
            problems.append(f"adapter {adapter_id} cannot start a fresh session for role {role}")
        if session == "retained" and capabilities.get("resume") is not True:
            problems.append(f"adapter {adapter_id} cannot resume retained role {role}")

    if proof_role is not None:
        if proof_role not in ROLE_REQUIREMENTS:
            problems.append(f"unknown role: {proof_role}")
        if problems:
            return problems
        required = {roles[proof_role]["profile"]}
    else:
        required = {
            value["profile"] for value in roles.values()
            if isinstance(value, dict) and isinstance(value.get("profile"), str)
        }

    receipts = preflight.get("receipts")
    if not isinstance(receipts, list):
        problems.append("preflight.receipts must be an array")
        receipts = []
    # Installation checks the supplied seed. Runtime checks current CLI proof separately.
    if runtime:
        if problems:
            return problems
        required = {name for name in required if not uses_store(adapter_map[profiles[name]["adapter"]])}
    passed_profiles: set[str] = set()
    for index, receipt in enumerate(receipts):
        if not isinstance(receipt, dict):
            problems.append(f"preflight receipt {index} must be an object")
            continue
        profile_ids = receipt.get("profile_ids")
        if not isinstance(profile_ids, list) or not all(isinstance(item, str) for item in profile_ids):
            problems.append(f"preflight receipt {index} requires profile_ids")
            continue
        if runtime:
            profile_ids = [name for name in profile_ids if name in required]
            if not profile_ids:
                continue
        elif proof_role is not None or bound_only:
            for profile_id in profile_ids:
                if not isinstance(profiles.get(profile_id), dict):
                    problems.append(f"preflight references unknown profile: {profile_id}")
            profile_ids = [item for item in profile_ids if item in required]
            if not profile_ids:
                continue
        if receipt.get("result") != "pass" or receipt.get("nonce_matched") is not True:
            problems.append(f"preflight receipt did not pass: {index}")
            continue
        for profile_id in profile_ids:
            profile = profiles.get(profile_id)
            if not isinstance(profile, dict):
                problems.append(f"preflight references unknown profile: {profile_id}")
                continue
            for field in ("adapter", "provider", "model", "authority", "session"):
                if receipt.get(field) != profile.get(field):
                    problems.append(f"preflight {field} mismatch for profile {profile_id}")
            if receipt.get("effort") != profile.get("effort"):
                problems.append(f"preflight effort mismatch for profile {profile_id}")
            if receipt.get("service_tier") != profile.get("service_tier"):
                problems.append(f"preflight service_tier mismatch for profile {profile_id}")
            adapter = adapter_map.get(str(profile.get("adapter")))
            if isinstance(adapter, dict) and adapter.get("kind") == "builtin-cli" and adapter.get("builtin") == "agy":
                for field in ("cli_executable", "cli_version", "adapter_sha256"):
                    if not isinstance(receipt.get(field), str) or not receipt[field]:
                        problems.append(f"AGY preflight requires {field} for profile {profile_id}")
            if not isinstance(receipt.get("model_evidence"), str) or not receipt.get("model_evidence"):
                problems.append(f"preflight model evidence missing for profile {profile_id}")
            else:
                passed_profiles.add(profile_id)
    missing = required - passed_profiles
    if missing:
        problems.append(f"profiles missing successful preflight: {sorted(missing)}")
    return problems


def compare_profile(
    profile_id: str, profile: dict[str, Any], adapter: dict[str, Any],
    runtime: dict[str, Any], receipts: list[dict[str, Any]], *, strict: bool = False,
) -> dict[str, Any]:
    """Require every matching receipt to agree. Global callers require explicit capability and continuity."""
    if not isinstance(receipts, list):
        receipts = []
    proofs = [item for item in receipts if isinstance(item, dict)
              and isinstance(item.get("profile_ids"), list) and profile_id in item["profile_ids"]]
    missing: set[str] = set()
    drift: set[str] = set()
    expected = {key: profile.get(key) for key in
                ("adapter", "provider", "model", "effort", "service_tier", "authority", "session")}
    expected["result"] = "pass"
    if strict:
        if profile.get("authority") == "read-only":
            expected["capability"] = "read-only"
        elif profile.get("authority") == "workspace-write":
            expected["capability"] = "read-write"
        else:
            drift.add("authority")
    if profile.get("provider") != adapter.get("provider"):
        drift.add("provider")
    manual = adapter.get("kind") in ("native-agent", "custom-cli")
    fields = ["adapter_sha256"]
    if not manual:
        fields.extend(("cli_executable", "cli_version"))
    for key in fields:
        if isinstance(runtime.get(key), str) and runtime[key]:
            expected[key] = runtime[key]
        else:
            missing.add(key)
    if not proofs:
        missing.add("receipt")
    for proof in proofs:
        for key, value in expected.items():
            recorded = proof.get(key)
            if value is not None and recorded in (None, ""):
                missing.add(key)
            elif recorded != value:
                drift.add(key)
        if "nonce_matched" not in proof:
            missing.add("nonce_matched")
        elif proof["nonce_matched"] is not True:
            drift.add("nonce_matched")
        if not isinstance(proof.get("model_evidence"), str) or not proof["model_evidence"].strip():
            missing.add("model_evidence")
        if "effective_model" in proof and proof["effective_model"] != profile.get("model"):
            drift.add("effective_model")
        if strict and "continuity" not in proof:
            missing.add("continuity")
        elif "continuity" in proof and proof["continuity"] is not True:
            drift.add("continuity")
        context = runtime.get("execution_context")
        declarations = (profile, adapter) if strict else (profile,)
        if context is not None or "execution_context" in proof or any("execution_context" in d for d in declarations):
            if context is None or proof.get("execution_context") is None or (strict and not context):
                missing.add("execution_context")
            elif proof["execution_context"] != context:
                drift.add("execution_context")
            if any("execution_context" in d and d["execution_context"] != proof.get("execution_context")
                   for d in declarations):
                drift.add("execution_context")
    continuity = "recorded"
    if not proofs or any("continuity" not in proof for proof in proofs):
        continuity = "unknown"
    if "continuity" in drift:
        continuity = "failed"
    return {
        "profile": profile_id, "adapter": profile.get("adapter"),
        "missing": sorted(missing), "drift": sorted(drift),
        "continuity": continuity,
        "status": "drifted" if drift else "unverified" if missing else "manual" if manual else "matches",
    }


def capability_identity(profile: dict, adapter: dict, runtime: dict, *, external: bool = False) -> dict:
    """Normalize only proven interchangeable options. Scope portable authority separately."""
    if not uses_store(adapter):
        raise ValueError("manual adapter")
    builtin = adapter["builtin"]
    model, effort = profile.get("model"), profile.get("effort")
    if not isinstance(model, str) or not re.fullmatch(MODEL_IDS[builtin], model):
        raise ValueError("exact versioned model required")
    provider = profile.get("provider")
    providers = ("openai",) if builtin == "codex" else ("anthropic", "claude")
    if (provider not in providers or provider != adapter.get("provider")
            or (profile.get("authority"), profile.get("session")) not in ROLE_REQUIREMENTS.values()):
        raise ValueError("invalid provider, authority or session")
    if builtin == "claude" and profile.get("service_tier") is not None:
        raise ValueError("Claude does not support service_tier")
    if "execution_context" in profile or "execution_context" in adapter:
        raise ValueError("unsupported execution_context")
    if effort is not None and effort not in ("none", "minimal", "low", "medium", "high", "xhigh", "max"):
        raise ValueError("unsupported effort")
    identity = {key: profile.get(key) for key in ("provider", "model", "service_tier", "authority", "session")}
    for key in ("cli_executable", "cli_version", "adapter_sha256"):
        if not isinstance(runtime.get(key), str) or not runtime[key]:
            raise ValueError(f"missing {key}")
        identity[key] = runtime[key]
    executable = Path(identity["cli_executable"])
    if (not executable.is_absolute() or executable.resolve(strict=True) != executable
            or identity["adapter_sha256"] != capability_store.digest(adapter)):
        raise ValueError("invalid CLI path or adapter fingerprint")
    # Bump only the affected contract when command, permissions or event semantics change.
    if builtin == "codex":
        launch = "v1:exec/sandbox+resume/approval-never/ephemeral-if-fresh"
        collector = "v1:header+session+output-last-message"
    else:
        tools = "safe+restricted+strict-mcp/no-prompts/Read,Grep,Glob" if profile["authority"] == "read-only" else "Read,Grep,Glob,Bash,Edit,Write"
        launch = "v1:no-slash/dontAsk/session-id+resume/no-persistence-if-fresh/" + tools
        collector = "v1:stream-json/init+session+result"
    return dict(identity, builtin=builtin, execution_context="global" if external else "portable",
                launch_contract=launch, collector_contract=collector,
                effort_scope=_effort_scope(builtin, model, effort))


def match_capability(project: Path, profile: dict, adapter: dict, runtime: dict,
                     receipts: list, *, external: bool = False) -> dict:
    """A current store attempt supersedes seed evidence, even on interruption or failure."""
    name = profile["id"]
    result = dict(profile=name, adapter=profile["adapter"], requested_effort=profile.get("effort"),
                  tested_effort=None, observed_effort=None, continuity="unknown", missing=[], drift=[],
                  status="unverified", attempt=None)
    try:
        identity = capability_identity(profile, adapter, runtime, external=external)
        active = capability_store.latest(project, identity)
    except (ValueError, OSError, RuntimeError) as error:
        result["evidence"] = "blocked"
        result["missing"] = [str(error)]
        return result
    if active is not None:
        result.update(attempt=active["attempt"], evidence=active["result"])
        if active["result"] != "pass":
            result["missing"] = [active["result"]]
            return result
        tested = active.get("tested_effort")
        observed = active.get("observed_effort")
        if ("tested_effort" not in active or (observed is not None and observed != tested)
                or tested not in identity["effort_scope"]):
            result["drift"] = ["tested_effort"]
            result["status"] = "drifted"
            return result
        result.update(status="matches", tested_effort=tested, observed_effort=observed, continuity="recorded")
        return result

    seeds = [item for item in receipts if isinstance(item, dict) and isinstance(item.get("profile_ids"), list)
             and (name in item["profile_ids"] or all(item.get(k) == v for k, v in identity.items()))]
    tested = seeds[0].get("effort") if seeds else None
    candidate = dict(profile, effort=tested)
    normalized = [dict(item, profile_ids=[name]) for item in seeds]
    comparison = compare_profile(name, candidate, adapter, dict(runtime, execution_context=identity["execution_context"]),
                                 normalized, strict=True)
    result.update(comparison)
    missing, drift = set(result["missing"]), set(result["drift"])
    if seeds and tested not in identity["effort_scope"]:
        drift.add("effort")
    for seed in seeds:
        for key, expected in dict(identity, effective_model=profile["model"]).items():
            if key not in seed:
                missing.add(key)
            elif seed[key] != expected:
                drift.add(key)
        if "effort" not in seed:
            missing.add("effort")
        if seed.get("observed_effort") not in (None, tested):
            drift.add("observed_effort")
    result.update(missing=sorted(missing), drift=sorted(drift),
                  status="drifted" if drift else "unverified" if missing else "matches")
    if result["status"] == "matches":
        result.update(tested_effort=tested, observed_effort=seeds[0].get("observed_effort"), evidence="seed")
    return result
