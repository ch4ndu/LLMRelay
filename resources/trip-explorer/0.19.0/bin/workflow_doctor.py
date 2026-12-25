#!/usr/bin/env python3
"""Read-only installation and CLI drift diagnostics; never run provider probes."""

from __future__ import annotations

import argparse
import json
import os
import re
import selectors
import signal
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import capability_store
from role_config import (ADAPTER_KINDS, BUILTIN_CLIS, ROLE_REQUIREMENTS, compare_profile,
                         is_antigravity, match_capability, parse_session_efforts,
                         parse_session_profiles, selected_profile, uses_store)
from validate_installed import check_item, check_role_bindings, inspect_installation, load_global_state


VERSION_TIMEOUT = 5.0
VERSION_OUTPUT_LIMIT = 65536


def adapter_fingerprint(adapter: dict[str, Any]) -> str:
    """Hash UTF-8 canonical JSON: sorted keys, compact separators, default ASCII escaping."""
    return capability_store.digest(adapter)


def resolve_executable(executable: str, project: Path, *, builtin: str | None = None) -> str:
    if not executable or "\x00" in executable:
        raise ValueError("invalid executable")
    # Keep selection aligned with cmux_role_runner.resolve_executable: its PATH
    # lookup happens in the manager cwd before the provider starts in project.
    # Canonicalize only after selecting the same non-cmux launcher candidate.
    candidate_name = Path(executable)
    strict = builtin in ("codex", "claude")
    if strict:
        project = project.resolve(strict=True)
        if executable != builtin and (not candidate_name.is_absolute() or ".." in candidate_name.parts):
            raise ValueError("expected built-in command or absolute path")
        # A checkout cannot nominate another binary, even by an absolute path.
        if candidate_name.is_absolute():
            approved = resolve_executable(builtin, project, builtin=builtin)
            if candidate_name.resolve(strict=True) != Path(approved) or candidate_name.is_relative_to(project):
                raise ValueError("executable does not match external PATH")
            return approved
    candidates = [candidate_name] if candidate_name.is_absolute() else [Path(item) / executable for item in os.environ.get("PATH", "").split(os.pathsep) if item]
    for candidate in candidates:
        if strict and (not candidate.is_absolute() or ".." in candidate.parts or candidate.is_relative_to(project)
                       or candidate.parent.resolve().is_relative_to(project)):
            continue
        if not candidate.is_file() or not os.access(candidate, os.X_OK):
            continue
        resolved = candidate.resolve(strict=True)
        if strict and resolved.is_relative_to(project):
            continue
        if builtin != "agy" and (is_antigravity(candidate.name) or is_antigravity(resolved.name)):
            raise ValueError("AGY executable requires the AGY built-in adapter")
        if "/cmux-cli-shims/" in candidate.as_posix():
            continue
        if resolved.name == "cmux-codex-wrapper" or "/cmux.app/" in resolved.as_posix().lower():
            continue
        return str(resolved)
    raise ValueError("real executable not found outside cmux shims/wrappers")


def cli_version(executable: str, project: Path, *, outside_checkout: bool = False) -> str:
    """Read only --version, with bounded time/output and no raw output disclosure."""
    environment = {**os.environ, "CMUX_CODEX_HOOKS_DISABLED": "1"}
    if outside_checkout:
        environment["PATH"] = os.pathsep.join(
            item for item in os.get_exec_path() if Path(item).is_absolute()
            and not Path(item).is_relative_to(project) and not Path(item).resolve().is_relative_to(project)
        )
        project = Path("/")
    process = subprocess.Popen(
        [executable, "--version"], cwd=project, stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, start_new_session=True,
        env=environment,
    )
    output = bytearray()
    deadline = time.monotonic() + VERSION_TIMEOUT
    try:
        with selectors.DefaultSelector() as selector:
            assert process.stdout is not None
            selector.register(process.stdout, selectors.EVENT_READ)
            while selector.get_map():
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise ValueError("version check timed out")
                ready = selector.select(remaining)
                if not ready:
                    raise ValueError("version check timed out")
                for key, _ in ready:
                    chunk = os.read(key.fd, 4096)
                    if not chunk:
                        selector.unregister(key.fileobj)
                        continue
                    output.extend(chunk)
                    if len(output) > VERSION_OUTPUT_LIMIT:
                        raise ValueError("version output exceeded limit")
        remaining = max(0.01, deadline - time.monotonic())
        if process.wait(timeout=remaining) != 0:
            raise ValueError("version check failed")
        value = output.decode("utf-8", errors="strict").strip()
        match = re.fullmatch(r"(?:(?:codex(?:-cli)?|Claude Code|agy(?: version)?|Antigravity(?: CLI)?)\s+)?v?([0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9A-Za-z.-]+)?)(?:\s+\(Claude Code\))?", value)
        if not match:
            raise ValueError("unrecognized version output")
        return match.group(1)
    except (subprocess.TimeoutExpired, UnicodeError) as error:
        raise ValueError("version check unavailable") from error
    finally:
        # The version invocation is our own child; clean it up on timeout or oversized output.
        if process.poll() is None:
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            except PermissionError:
                # Some host sandboxes permit signalling the child but not a group.
                process.kill()
        process.wait()
        if process.stdout is not None:
            process.stdout.close()


def unresolved_alias(recorded: str, current: str) -> bool:
    """Recognize noncanonical legacy evidence without trusting its past target."""
    try:
        path = Path(recorded)
        return path.is_absolute() and recorded != current and str(path.resolve(strict=True)) == current
    except (OSError, ValueError, RuntimeError):
        return False


def observe_runtime(
    project: Path, adapter_id: str, adapter: dict[str, Any], *, external: bool = False,
) -> dict[str, Any]:
    """Collect identity once per adapter, without invoking native or custom runtimes."""
    kind = adapter.get("kind")
    if kind not in ADAPTER_KINDS:
        kind = "invalid"
    runtime: dict[str, Any] = {"adapter": adapter_id, "kind": kind, "adapter_sha256": adapter_fingerprint(adapter)}
    if kind == "native-agent":
        runtime["status"] = "host-managed"
    elif kind == "custom-cli":
        runtime["status"] = "unverified"
    elif kind != "builtin-cli" or adapter.get("builtin") not in BUILTIN_CLIS:
        runtime["status"] = "invalid"
    else:
        try:
            executable = adapter.get("executable")
            if not isinstance(executable, str):
                raise ValueError("missing executable")
            resolved = resolve_executable(executable, project, builtin=adapter["builtin"])
            if external and Path(resolved).is_relative_to(project.resolve(strict=True)):
                raise ValueError("global CLI must be outside the checkout")
            runtime["cli_executable"] = resolved
            runtime["cli_version"] = cli_version(resolved, project.resolve(strict=True), outside_checkout=uses_store(adapter))
            runtime["status"] = "verified"
        except (OSError, ValueError, RuntimeError):
            runtime["status"] = "unavailable"
    return runtime


def diagnose(
    project: Path, global_state: Path | None = None, *, session_profiles: dict[str, str] | None = None,
    session_efforts: dict[str, str] | None = None,
) -> dict[str, Any]:
    selections = session_profiles or {}
    efforts = session_efforts or {}
    if global_state is None:
        installation, documents = inspect_installation(project, session_profiles=selections)
    else:
        installation = {"version": None, "skills_root": None, "global_state": str(global_state), "checks": []}
        try:
            documents = load_global_state(project, global_state)
            check_role_bindings(installation, documents, selections)
        except (OSError, ValueError, RuntimeError) as error:
            documents = {}
            installation["checks"].append(check_item("configuration.global", "error", str(error),
                                                    "Check --global-state, its three JSON files and project preferences."))
    checks = list(installation["checks"])
    config = documents.get("config", {})
    report: dict[str, Any] = {
        "schema_version": 1,
        "version": installation["version"],
        "skills_root": installation["skills_root"],
        "installation": {key: value for key, value in installation.items() if key != "checks"},
        "checks": checks,
        "runtimes": [],
        "profiles": [],
        "bindings": {},
        "session_profiles": selections,
        "session_efforts": efforts,
        "sources": documents.get("sources", {}),
    }
    for setting, source in report["sources"].items():
        value = ""
        if "." in setting and source != "unset":
            section, key = setting.split(".")
            value = f"={config[section][key]}"
        checks.append(check_item("configuration.source", "info", f"{setting}{value} ({source})"))
    profiles = config.get("profiles", {})
    roles = config.get("roles", {})
    adapters = documents.get("adapters", {}).get("adapters", {})
    receipts = documents.get("preflight", {}).get("receipts", [])
    if not isinstance(receipts, list):
        receipts = []
    if efforts:
        try:
            for role, effort in efforts.items():
                if role not in ROLE_REQUIREMENTS or not isinstance(effort, str):
                    raise ValueError("invalid session effort selection")
                selected_profile(config, documents["adapters"], role, effort)
        except (KeyError, TypeError, ValueError, AttributeError):
            checks.append(check_item("configuration.session", "error", "Invalid session effort for selected role or model."))
            roles = {}
    if isinstance(roles, dict):
        for role, binding in roles.items():
            if isinstance(binding, dict) and isinstance(binding.get("profile"), str):
                report["bindings"][role] = binding["profile"]
                source = "session" if role in selections else "default"
                checks.append(check_item("configuration.binding", "info", f"{role}={binding['profile']} ({source})"))
    observed: dict[str, dict[str, Any]] = {}
    for role, profile_id in report["bindings"].items():
        profile = profiles.get(profile_id) if isinstance(profiles, dict) else None
        if not isinstance(profile, dict) or not isinstance(profile.get("adapter"), str):
            continue
        adapter_id = profile["adapter"]
        adapter = adapters.get(adapter_id) if isinstance(adapters, dict) else None
        if not isinstance(adapter, dict):
            continue
        if adapter_id not in observed:
            runtime = observe_runtime(project, adapter_id, adapter, external=global_state is not None)
            observed[adapter_id] = runtime
            report["runtimes"].append(runtime)
            if runtime["status"] == "unavailable":
                checks.append(check_item("runtime.unavailable", "error",
                                         f"{adapter_id}: executable or bounded --version check is unavailable.",
                                         "Check executable and PATH, then repeat affected profile preflight."))
            elif runtime["kind"] == "native-agent":
                checks.append(check_item("runtime.native", "info", f"{adapter_id}: host-managed native runtime.",
                                         "Verify runtime identity and continuity manually through the host."))
            elif runtime["kind"] == "custom-cli":
                checks.append(check_item("runtime.custom", "warning", f"{adapter_id}: custom CLI identity is unverified.",
                                         "Perform its documented manual identity check."))
        runtime = observed[adapter_id]
        strict = uses_store(adapter) or global_state is not None or role in selections
        if uses_store(adapter):
            profile = selected_profile(config, documents["adapters"], role, efforts.get(role))
            result = match_capability(project, profile, adapter, runtime, receipts, external=global_state is not None)
        else:
            result = compare_profile(profile_id, profile, adapter, runtime, receipts, strict=strict)
        result["role"] = role
        report["profiles"].append(result)
        label = f"{role}={profile_id} ({adapter_id})"
        if uses_store(adapter):
            checks.append(check_item("runtime.effort", "info",
                                     f"{label}: requested {profile.get('effort') or 'default'}, "
                                     f"tested {result['tested_effort'] or 'unknown'}, "
                                     f"observed during test {result['observed_effort'] or 'unknown'}."))
        if profile_id in selections.values() and adapter.get("kind") != "builtin-cli":
            checks.append(check_item("runtime.manual", "error", f"{label}: manual runtime qualification required.",
                                     "Use the host's manual procedure for this profile before dispatch."))
        if "cli_executable" in result["drift"] and not strict:
            current = runtime["cli_executable"]
            changed = [p.get("cli_executable") for p in receipts if isinstance(p, dict)
                       and isinstance(p.get("profile_ids"), list) and profile_id in p["profile_ids"]
                       and p.get("cli_executable") != current]
            if changed and all(isinstance(path, str) and unresolved_alias(path, current) for path in changed):
                result["drift"].remove("cli_executable")
                if not result["drift"]:
                    result["status"] = "unverified"
                checks.append(check_item("runtime.evidence_alias", "warning",
                                         f"{label}: noncanonical cli_executable has an unknown historical target.",
                                         "Record the absolute realpath at the next preflight."))
        if result["drift"]:
            runtime["status"] = "drifted"
            checks.append(check_item("runtime.drift", "error",
                                     f"{label}: preflight mismatch ({', '.join(result['drift'])}).",
                                     "Review the change and repeat affected profile preflight before use."))
        if result["missing"]:
            checks.append(check_item("runtime.evidence_missing", "error" if strict else "warning",
                                     f"{label}: preflight identity evidence is missing ({', '.join(result['missing'])}).",
                                     "Repeat affected profile preflight and record the missing evidence."))
        if result["status"] == "unverified" and runtime["status"] == "verified":
            runtime["status"] = "unverified"
        if result["status"] == "matches":
            checks.append(check_item("runtime.matches", "pass", f"{label}: recorded profile and CLI identity match."))
    report["status"] = "error" if any(item["severity"] == "error" for item in checks) else "unverified" if any(item["severity"] == "warning" for item in checks) else "healthy"
    return report


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--project", required=True, type=Path)
    parser.add_argument("--global-state", type=Path, help="Explicit trusted external state directory")
    parser.add_argument("--session-profile", metavar="ROLE=PROFILE", action="append", default=[],
                        help="Check an explicit session binding for one role (repeat for other roles)")
    parser.add_argument("--session-effort", metavar="ROLE=EFFORT", action="append", default=[])
    parser.add_argument("--json", action="store_true", help="Print machine-readable diagnostics")
    args = parser.parse_args()
    try:
        selections = parse_session_profiles(args.session_profile)
        efforts = parse_session_efforts(args.session_effort)
    except ValueError as error:
        parser.error(str(error))
    report = diagnose(args.project, args.global_state, session_profiles=selections, session_efforts=efforts)
    if args.json:
        print(json.dumps(report, indent=2, sort_keys=True))
    else:
        print(f"TRIP workflow doctor: {report['status']} | installed version: {report['version'] or 'unknown'}")
        for check in report["checks"]:
            # Keep terminal controls from malformed configuration names out of human output.
            message = "".join(char if char.isprintable() else "?" for char in check["message"])
            print(f"[{check['severity'].upper()}] {message}")
            if check["action"]:
                print(f"  Next: {check['action']}")
        print("No repairs or provider/model preflight probes were performed.")
    return {"healthy": 0, "error": 1, "unverified": 2}[report["status"]]


if __name__ == "__main__":
    raise SystemExit(main())
