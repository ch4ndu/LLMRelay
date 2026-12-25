"""Google Antigravity single-turn CLI policy and final-result handling."""

from __future__ import annotations

import json
import subprocess
import uuid
from pathlib import Path
from typing import Callable


def agy_command(executable: str, project: Path, prompt: str, profile: dict, resume: str | None = None) -> list[str]:
    project = project.resolve(strict=True)
    if profile.get("service_tier") or profile.get("authority") not in ("read-only", "workspace-write"):
        raise ValueError("unsupported AGY service tier or authority")
    if any(char in str(project) for char in "()*\n\r"):
        raise ValueError("AGY permission rules require an unambiguous workspace path")
    deny = ["command(*)", "unsandboxed(*)", "mcp(*)", "read_url(*)", "execute_url(*)"]
    allow = [f"read_file({project})"]
    if profile["authority"] == "read-only":
        deny.append("write_file(*)")
    else:
        allow.append(f"write_file({project})")
        deny.extend(f"write_file({project / name})" for name in (".git", ".agents", ".gemini", ".local/trip-explorer"))
    settings = {
        "enableTerminalSandbox": True, "allowNonWorkspaceAccess": False,
        "agentMode": "", "toolPermission": "request-review",
        "permissions": {"allow": allow, "deny": deny},
    }
    args = [executable, "--sandbox", "--disable-slash-commands", "--settings", json.dumps(settings),
            "--model", profile["model"], "--output-format", "json"]
    if profile.get("effort"):
        args.extend(("--effort", profile["effort"]))
    if resume:
        if profile["session"] != "retained":
            raise ValueError("fresh AGY roles cannot resume")
        args.extend(("--conversation", str(uuid.UUID(resume))))
    return [*args, "--print", prompt]


def agy_result(raw: bytes, resume: str | None) -> tuple[str, str]:
    try:
        result = json.loads(raw)
    except (ValueError, RecursionError) as error:
        raise RuntimeError("AGY did not return a single JSON result") from error
    if not isinstance(result, dict) or result.get("status") != "SUCCESS" or result.get("error"):
        raise RuntimeError("AGY reported an unsuccessful result")
    answer, identity = result.get("response"), result.get("conversation_id")
    if not isinstance(answer, str) or not answer.strip():
        raise RuntimeError("AGY returned no final response")
    if not isinstance(identity, str) or not identity:
        raise RuntimeError("AGY returned no conversation ID")
    try:
        session = str(uuid.UUID(identity))
    except ValueError as error:
        raise RuntimeError("AGY returned an invalid conversation ID") from error
    if resume and session != resume:
        raise RuntimeError("AGY conversation ID does not match requested session")
    return answer, session


def run_agy(command: list[str], project: Path, environment: dict, resume: str | None,
            *, spawn: Callable = subprocess.Popen) -> tuple[str, str]:
    # Keep permission diagnostics on stderr. Never forward raw JSON or metadata.
    with spawn(command, cwd=project, env=environment, stdin=subprocess.DEVNULL,
               stdout=subprocess.PIPE) as process:
        raw, _ = process.communicate()
    if process.returncode:
        raise RuntimeError(f"AGY exited with code {process.returncode}")
    return agy_result(raw, resume)
