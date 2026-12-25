#!/usr/bin/env python3
# TRIP launch protocol 0.19.0
"""Run one configured TRIP role with visible provider activity."""

from __future__ import annotations

import argparse
import codecs
import errno
import fcntl
import hashlib
import json
import os
import re
import shutil
import stat
import subprocess
import sys
import unicodedata
import uuid
from contextlib import contextmanager, suppress
from functools import partial
from pathlib import Path
from typing import Callable, Iterator

sys.dont_write_bytecode = True
from agy_cli import agy_command, run_agy
from claude_console import run_claude, terminal_text
from cmux_observer import LaunchScope, WORKSPACE_ID_PATTERN, absolute_state_root
from role_config import is_antigravity, ROLE_REQUIREMENTS, uses_store, validate_role_configuration
from runtime_storage import reject_tracked, repository, unignored
from run_report import (PROFILE_FIELDS, RESERVED_ROOT_NAMES, RUNNER_STAGING, RuntimeStatus, atomic_json,
                        canonical_uuid, inspect_attempt, read_evidence, status_path, unknown_usage)


DIRECT_ROLE_PREAMBLE = """You are already the TRIP Explorer workflow's {role} role.
Perform this role directly. Do not invoke any TRIP-* or codex-* orchestration
skill or script, launch another agent process, or delegate the role.
Honor the assigned {authority} authority and {session} session contract.
"""


def resolve_executable(name: str, *, builtin: str | None = None) -> str:
    candidate_name = Path(name)
    candidates = [candidate_name] if candidate_name.is_absolute() else [Path(item) / name for item in os.environ.get("PATH", "").split(os.pathsep) if item]
    for candidate in candidates:
        if not candidate.is_file() or not os.access(candidate, os.X_OK):
            continue
        resolved = candidate.resolve()
        if builtin != "agy" and (is_antigravity(candidate.name) or is_antigravity(resolved.name)):
            raise RuntimeError("AGY executable requires the AGY built-in adapter")
        if "/cmux-cli-shims/" in candidate.as_posix():
            continue
        if resolved.name == "cmux-codex-wrapper" or "/cmux.app/" in resolved.as_posix().lower():
            continue
        return str(candidate)
    raise RuntimeError(f"real executable not found outside cmux shims/wrappers: {name}")


def runtime_path(path: Path, root: Path) -> Path:
    path = path.absolute()
    candidate = path.resolve()
    if candidate == root or root not in candidate.parents:
        raise RuntimeError(f"runtime path escapes {root}: {candidate}")
    components = [*reversed(path.parents), path]
    boundary = next((index for index, item in enumerate(components)
                     if item.name == root.parent.name and item.resolve() == root.parent), 0)
    for item in components[boundary:]:
        if item.is_symlink():
            raise RuntimeError(f"runtime paths must not use symlinks: {path}")
    return candidate


def paths_overlap(paths: tuple[Path, ...]) -> bool:
    return len(set(paths)) != len(paths) or any(path in other.parents for path in paths for other in paths)


def require_ignored_paths(project: Path, paths: tuple[Path, ...], purpose: str) -> None:
    exposed = unignored(project, [path.relative_to(project).as_posix() for path in paths])
    if exposed:
        raise RuntimeError(f"Git must ignore {purpose} path: {exposed[0]}")


@contextmanager
def observed_process(tracker: RuntimeStatus, *args, **kwargs) -> Iterator[subprocess.Popen]:
    try:
        process = subprocess.Popen(*args, **kwargs)
    except ValueError:
        tracker.rejected_before_dispatch()
        raise
    except OSError as error:
        if error.errno in (errno.ENOENT, errno.ENOTDIR, errno.EACCES, errno.ENOEXEC, errno.E2BIG):
            tracker.rejected_before_dispatch()
        raise
    try:
        with process:
            tracker.dispatched()
            yield process
    finally:
        # Popen can observe termination during cleanup after a stream error.
        if process.returncode is not None:
            tracker.provider_exited(process.returncode)


def load_role(project: Path, role: str, *, session_profile: str | None = None,
              session_effort: str | None = None) -> tuple[dict[str, object], dict[str, object]]:
    state = project / ".agents" / "trip-explorer"
    config = json.loads((state / "config.json").read_text(encoding="utf-8"))
    adapters = json.loads((state / "adapters.json").read_text(encoding="utf-8"))
    preflight = json.loads((state / "preflight.json").read_text(encoding="utf-8"))
    from global_state import load_session_role

    documents = {"config": config, "adapters": adapters, "preflight": preflight}
    if session_profile is not None or session_effort is not None:
        return load_session_role(project, role, documents, session_profile, session_effort=session_effort)
    problems = validate_role_configuration(config, adapters, preflight, proof_role=role, runtime=True)
    if problems:
        raise RuntimeError("invalid installed role configuration: " + "; ".join(problems))
    profile_id = config["roles"][role]["profile"]
    profile = dict(config["profiles"][profile_id], id=profile_id)
    adapter_id = profile["adapter"]
    adapter = dict(adapters["adapters"][adapter_id])
    if uses_store(adapter):
        return load_session_role(project, role, documents)
    if adapter["kind"] == "builtin-cli" and adapter["builtin"] == "agy":
        from workflow_doctor import adapter_fingerprint, cli_version

        real = Path(resolve_executable(adapter["executable"], builtin="agy")).resolve(strict=True)
        identity = {"cli_executable": str(real), "cli_version": cli_version(str(real), project),
                    "adapter_sha256": adapter_fingerprint(adapter)}
        for receipt in preflight["receipts"]:
            if profile_id in receipt["profile_ids"] and any(receipt.get(k) != v for k, v in identity.items()):
                raise RuntimeError("AGY runtime or adapter changed. Repeat this profile's live preflight.")
        adapter["executable"] = str(real)
    adapter["id"] = adapter_id
    return profile, adapter


def check_resume_source(source: Path, identity: dict, resume: str) -> None:
    """Only resume an exact retained role in the same task after a verified completion."""
    project = Path(identity["project"])
    root = project / ".local/trip-explorer"
    task = root / Path(identity["completion_file"]).relative_to(root).parts[0]
    source = runtime_path(source, task)
    require_ignored_paths(project, (source, status_path(source)), "resume evidence")
    prior = read_evidence(source)
    if not isinstance(prior, dict):
        raise ValueError("expected a prior completion receipt")
    result = runtime_path(Path(prior["result_file"]), task)
    require_ignored_paths(project, (result,), "resume result")
    expected = {key: identity[key] for key in ("project", "role", *PROFILE_FIELDS)}
    expected.update(completion_file=str(source), result_file=str(result),
                    invocation_id=canonical_uuid(prior["invocation_id"]), resume_session=prior["resume_session"])
    if identity.get("generation") and any(prior.get(key) != identity[key] for key in
                                          ("generation", "session_profile", "session_effort")):
        raise RuntimeError("--resume-from must match the current task generation and overrides")
    previous = inspect_attempt(expected)
    if (expected["invocation_id"] == identity["invocation_id"] or previous["exit_code"] != 0
            or previous.get("native_session_id") != resume):
        raise RuntimeError("--resume-from must match the prior successful role, profile and session")


def codex_command(executable: str, project: Path, prompt: str, result: Path, profile: dict[str, object], resume: str | None = None) -> list[str]:
    command = [executable, "exec"]
    if resume:
        command.extend(("resume", "-c", "sandbox_mode=" + json.dumps(profile["authority"])))
    else:
        command.extend(("--sandbox", str(profile["authority"]), "--color", "always", "--cd", str(project)))
    command.extend(("--skip-git-repo-check", "--model", str(profile["model"]), "-c", 'approval_policy="never"'))
    if profile.get("effort"):
        command.extend(("-c", "model_reasoning_effort=" + json.dumps(profile["effort"])))
    if profile.get("service_tier"):
        command.extend(("-c", "service_tier=" + json.dumps(profile["service_tier"])))
    if profile["session"] == "fresh":
        command.append("--ephemeral")
    command.extend(("--output-last-message", str(result)))
    if resume:
        command.append(resume)
    command.append(prompt)
    return command


def claude_command(executable: str, prompt: str, profile: dict[str, object], session_id: str, resume: bool = False) -> list[str]:
    allowed = ["Read", "Grep", "Glob", "Bash"]
    command = [executable, "--disable-slash-commands", "--model", str(profile["model"])]
    if profile.get("effort"):
        command.extend(("--effort", str(profile["effort"])))
    if profile["authority"] == "read-only":
        command.extend(("--safe-mode", "--restricted", "--strict-mcp-config", "--tools", "Read,Grep,Glob", "--permission-mode", "dontAsk", "--permission-prompts", "none", "--allowedTools", "Read,Grep,Glob"))
    else:
        command.extend(("--permission-mode", "dontAsk", "--allowedTools", *allowed, "Edit", "Write"))
    command.extend(("--resume" if resume else "--session-id", session_id))
    if profile["session"] == "fresh":
        command.append("--no-session-persistence")
    command.extend(("--output-format", "stream-json", "--verbose", "-p", prompt))
    return command


class CodexHeaderError(RuntimeError):
    """Only structural diagnostics may escape the disposable qualification."""


def codex_header(header: str, code: int) -> dict[str, str]:
    """Read one public metadata block. Never restart after the prompt boundary."""
    lines = re.sub(r"\x1b\[[0-?]*[ -/]*[@-~]", "", header).splitlines()
    fields = {}
    separator = False
    boundary = "end"
    for line in lines:
        line = line.strip()
        if line.lower() in {"user", "assistant", "developer", "codex", "system", "exec"}:
            boundary = "role"
            break
        if re.fullmatch("-{4,}", line):
            if fields or separator:
                boundary = "separator"
                break
            separator = True
            continue
        key, sep, value = line.partition(":")
        if not fields and key not in ("workdir", "model"):
            continue
        if not sep or not re.fullmatch("[a-zA-Z _-]+", key):
            boundary = "non-field"
            break
        if key not in ("workdir", "model", "provider", "approval", "sandbox", "reasoning effort", "service tier", "session id"):
            continue
        if key in fields:
            raise CodexHeaderError("Duplicate Codex header field")
        fields[key] = value.strip()
        if key == "session id":
            break
    if not {"model", "approval"} <= fields.keys():
        raise CodexHeaderError(f"Incomplete Codex header (exit={code}, stderr={bool(lines)}, "
                               f"separator={separator}, boundary={boundary}, fields={','.join(fields)})")
    return fields


def run_visible(command: list[str], project: Path, environment: dict[str, str], *, codex: bool,
                activity: Callable[[str, str | None], None] | None = None,
                spawn: Callable = subprocess.Popen) -> tuple[int, str, str | None]:
    # Codex puts its public console/header on stderr and writes the final result separately.
    with spawn(command, cwd=project, env=environment, stdout=None if codex else subprocess.PIPE,
               stderr=subprocess.PIPE if codex else None) as process:
        source = process.stderr if codex else process.stdout
        destination = sys.stderr if codex else sys.stdout
        assert source is not None
        decoder = codecs.getincrementaldecoder("utf-8")(errors="replace")
        output: list[str] = []
        header = ""
        while True:
            chunk = source.read1(4096)
            text = decoder.decode(chunk, final=not chunk)
            if text and activity:
                activity("output", None)
            destination.write(text)
            destination.flush()
            if codex:
                header += text[:16384 - len(header)]
            else:
                output.append(text)
            if not chunk:
                break
        code = process.wait()
        if not codex:
            return code, "".join(output), None
        fields = codex_header(header, code)
        session = fields.get("session id")
        return code, json.dumps(fields), str(uuid.UUID(session)) if session else None


def check_provider(profile: dict, facts: dict, model: str | None, effort: str | None) -> None:
    if effort is not None and (not isinstance(effort, str) or not re.fullmatch("[a-z]{1,16}", effort)):
        raise RuntimeError("Invalid provider effort metadata")
    facts["observed_effort"] = effort
    if model != profile["model"]:
        raise RuntimeError("Missing or mismatched provider model")
    if effort is not None and profile.get("effort") is not None and effort != profile["effort"]:
        raise RuntimeError("Provider effort does not match the request")


def custom_command(executable: str, adapter: dict[str, object], profile: dict[str, object], project: Path, prompt_file: Path, result_file: Path, completion_file: Path) -> list[str]:
    invocation = adapter.get("invocation")
    arguments = invocation.get("arguments") if isinstance(invocation, dict) else None
    if not isinstance(arguments, list) or not all(isinstance(item, str) for item in arguments):
        raise RuntimeError("custom adapter has invalid structured arguments")
    values = {
        "{authority}": str(profile["authority"]), "{completion_file}": str(completion_file),
        "{effort}": str(profile.get("effort", "")), "{model}": str(profile["model"]),
        "{project}": str(project), "{prompt_file}": str(prompt_file), "{result_file}": str(result_file),
        "{service_tier}": str(profile.get("service_tier", "")), "{session_id}": str(profile.get("session_id", "")),
    }
    placeholders = re.compile("|".join(re.escape(name) for name in values))
    rendered = [placeholders.sub(lambda match: values[match[0]], argument) for argument in arguments]
    return [executable, *rendered]


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--role", action=LaunchScope, choices=tuple(ROLE_REQUIREMENTS), required=True)
    parser.add_argument("--project", action=LaunchScope, type=Path, required=True)
    parser.add_argument("--global-state", action=LaunchScope, type=absolute_state_root)
    parser.add_argument("--session-profile", action=LaunchScope, help="Explicit profile ID for this role")
    parser.add_argument("--session-effort", action=LaunchScope)
    parser.add_argument("--prompt-file", action=LaunchScope, type=Path, required=True)
    parser.add_argument("--result-file", action=LaunchScope, type=Path, required=True)
    parser.add_argument("--completion-file", action=LaunchScope, type=Path, required=True)
    parser.add_argument("--invocation-id", action=LaunchScope, type=canonical_uuid)
    parser.add_argument("--resume-session", action=LaunchScope, help="Exact retained session UUID; never a latest-session selector")
    parser.add_argument("--resume-from", action=LaunchScope, type=Path, help="Prior completion receipt for a retained role")
    parser.add_argument("--notify-workspace", action=LaunchScope, help="Exact cmux workspace ref or UUID for best-effort completion notification")
    args = parser.parse_args()

    project = repository(args.project)
    runtime_root = project / ".local" / "trip-explorer"
    prompt_file = runtime_path(args.prompt_file, runtime_root)
    result_file = runtime_path(args.result_file, runtime_root)
    completion_file = runtime_path(args.completion_file, runtime_root)
    activity_file = runtime_path(status_path(completion_file), runtime_root)
    outputs = (result_file, completion_file, activity_file)
    paths = (prompt_file, *outputs)
    if any(path.relative_to(runtime_root).parts[0].casefold() in RESERVED_ROOT_NAMES for path in paths):
        raise RuntimeError("invocation paths must be outside private runner staging and project-context.json")
    if paths_overlap(paths):
        raise RuntimeError("prompt and output paths must be distinct and nonoverlapping")
    if any(path.exists() for path in outputs):
        raise RuntimeError("output paths must be unused for each invocation")
    # Direct launches also need safe storage before any status or receipt is written.
    reject_tracked(project)
    require_ignored_paths(project, paths, "task runtime")
    for parent in {path.parent for path in outputs}:
        parent.mkdir(parents=True, exist_ok=True)

    tracker = RuntimeStatus(completion_file, {
        "project": str(project), "role": args.role,
        "profile": None, "provider": None, "adapter": None, "model": None,
        "completion_file": str(completion_file), "result_file": str(result_file),
        "resume_session": args.resume_session,
    }, structured_tools=False, invocation_id=args.invocation_id)
    profile = {}
    builtin = None
    resume = requested_session_id = native_session_id = session_id_source = None
    result_artifact = result_sha256 = None
    result_collision = False
    usage = unknown_usage()
    error = None
    try:
        try:
            if args.notify_workspace and not WORKSPACE_ID_PATTERN.fullmatch(args.notify_workspace):
                raise RuntimeError("--notify-workspace must be an exact cmux workspace ref or UUID")
            if args.global_state is None:
                profile, adapter = load_role(project, args.role, session_profile=args.session_profile, session_effort=args.session_effort)
            else:
                try:
                    from global_state import load_global_role
                except ImportError as failure:
                    raise RuntimeError("Global role support is unavailable in this installation") from failure
                profile, adapter = load_global_role(project, args.role, args.global_state,
                                                    session_profile=args.session_profile, session_effort=args.session_effort)
            builtin = adapter.get("builtin") if adapter["kind"] == "builtin-cli" else None
            tracker.value.update(profile=profile["id"], provider=profile["provider"], adapter=adapter["id"],
                                 model=profile["model"], authority=profile["authority"], session=profile["session"],
                                 reasoning_effort=profile.get("effort"), service_tier=profile.get("service_tier"),
                                 requested_effort=profile.get("effort"), tested_effort=profile.get("tested_effort"),
                                 observed_effort=None, tool_counts_known=builtin == "claude")
            resume = str(uuid.UUID(args.resume_session)) if args.resume_session is not None else None
            requested_session_id = resume
            if resume and profile["session"] != "retained":
                raise RuntimeError("fresh roles cannot resume a session")
            if args.resume_from is not None and not resume:
                raise RuntimeError("--resume-from requires --resume-session")
            if adapter["kind"] == "native-agent":
                raise RuntimeError("native-agent profiles must be invoked by the active host manager, not the CLI runner")
            executable = resolve_executable(str(adapter["executable"]), builtin=builtin)
            runtime_path(prompt_file, runtime_root)
            if not prompt_file.is_file():
                raise RuntimeError("prompt must be an existing regular file")
            prompt = DIRECT_ROLE_PREAMBLE.format(role=args.role, authority=profile["authority"], session=profile["session"]).rstrip()
            prompt += "\n\n" + prompt_file.read_text(encoding="utf-8")

            # Diagnose internal staging only after the caller's status path is claimed.
            staging_root = runtime_path(runtime_root / RUNNER_STAGING, runtime_root)
            staging_root.mkdir(mode=0o700, exist_ok=True)
            staging = staging_root / tracker.value["invocation_id"]
            staging.mkdir(mode=0o700)
            direct_prompt_file, provider_result_file, provider_completion_file = (
                staging / path.relative_to(runtime_root) for path in (prompt_file, result_file, completion_file)
            )
            direct_prompt_file = direct_prompt_file.with_name(direct_prompt_file.name + ".direct")
            staged_paths = (direct_prompt_file, provider_result_file, provider_completion_file)
            # Compare the derived names the way a case-insensitive staging volume will.
            case_variant = staging_root.with_name(RUNNER_STAGING.upper())
            comparison_paths = staged_paths
            if case_variant.exists() and case_variant.samefile(staging_root):
                comparison_paths = tuple(Path(unicodedata.normalize("NFD", str(path)).casefold()) for path in staged_paths)
            if paths_overlap(comparison_paths):
                raise RuntimeError("prepared prompt and staged provider paths must be distinct and nonoverlapping")
            for parent in {path.parent for path in staged_paths}:
                parent.mkdir(parents=True, exist_ok=True)
            require_ignored_paths(project, staged_paths, "private runner staging")
            provider_writes_result = builtin == "codex"
            if builtin == "codex":
                command = codex_command(executable, project, prompt, provider_result_file, profile, resume)
            elif builtin == "agy":
                command = agy_command(executable, project, prompt, profile, resume)
            elif builtin == "claude":
                requested_session_id = resume or str(uuid.uuid4())
                command = claude_command(executable, prompt, profile, requested_session_id, bool(resume))
            elif adapter["kind"] == "custom-cli":
                arguments = adapter["invocation"]["arguments"]
                if resume:
                    if not any("{session_id}" in argument for argument in arguments):
                        raise RuntimeError("custom adapter cannot resume without a {session_id} argument")
                    profile["session_id"] = resume
                provider_writes_result = any("{result_file}" in argument for argument in arguments)
                command = custom_command(executable, adapter, profile, project, direct_prompt_file,
                                         provider_result_file, provider_completion_file)
            else:
                raise RuntimeError(f"unsupported CLI adapter: {adapter['id']}")
            with direct_prompt_file.open("x", encoding="utf-8") as stream:
                stream.write(prompt)
            print(f"TRIP role: {args.role} | {profile['provider']} | {profile['model']} / {profile.get('effort', 'default')} | {profile['authority']}", flush=True)
            if builtin == "agy":
                print("AGY will display the final response after validating the conversation.", flush=True)
            elif builtin == "claude":
                print("Claude public activity events are displayed below.", flush=True)
            else:
                print("The stream below is the selected provider's ordinary console output.", flush=True)
            environment = os.environ.copy()
            environment.pop("NO_COLOR", None)
            environment["CMUX_CODEX_HOOKS_DISABLED"] = "1"
            runtime_path(provider_result_file, runtime_root)
            if provider_result_file.exists():
                raise RuntimeError("private provider result path was occupied before dispatch")
            if profile["session"] == "retained":
                parts = completion_file.relative_to(runtime_root).parts
                task = runtime_root / parts[0] if len(parts) > 1 else runtime_root
                guard = task / f".{args.role}.require-resume-receipt"
                # Lock the stable directory because atomic publication replaces the guard.
                directory = os.open(task, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
                try:
                    fcntl.flock(directory, fcntl.LOCK_EX)
                    if args.session_profile is not None or args.session_effort is not None or os.path.lexists(guard):
                        if len(parts) < 2 or any(task not in path.parents for path in paths):
                            raise RuntimeError("retained overrides require paths in one task directory")
                        runtime_path(guard, task)
                        require_ignored_paths(project, (guard,), "resume guard")
                        if paths_overlap((*paths, guard)):
                            raise RuntimeError("task paths must not overlap the resume guard")
                        if resume and args.resume_from is None:
                            raise RuntimeError("this role has used a session override in this task and requires --resume-from")
                        tracker.value.update(session_profile=args.session_profile, session_effort=args.session_effort)
                        binding = {key: tracker.value[key] for key in (*PROFILE_FIELDS, "session_profile", "session_effort")}
                        # A legacy empty marker cannot prove a binding for resume.
                        current = {}
                        if guard.exists() and guard.stat().st_size:
                            current = read_evidence(guard)
                            canonical_uuid(current["generation"])
                        if current.get("binding") != binding:
                            if resume:
                                raise RuntimeError("--resume-from must match the current task binding")
                            current = {"binding": binding, "generation": tracker.value["invocation_id"]}
                            atomic_json(guard, current)
                        tracker.value["generation"] = current["generation"]
                    if args.resume_from is not None:
                        check_resume_source(args.resume_from, tracker.value, resume)
                finally:
                    os.close(directory)
        except (OSError, RuntimeError, ValueError, KeyError, TypeError):
            tracker.rejected_before_dispatch()
            raise

        spawn = partial(observed_process, tracker)
        if builtin == "agy":
            output, native_session_id = run_agy(command, project, environment, resume, spawn=spawn)
            session_id_source = "conversation_id"
            tracker.activity("result")
            print(terminal_text(output), flush=True)
        elif builtin == "claude":
            _, console = run_claude(command, project, environment, requested_session_id, tracker.activity, spawn=spawn)
            usage = console.usage
            native_session_id = console.session_id
            session_id_source = "stream-event" if native_session_id else None
            if console.error:
                raise RuntimeError(console.error)
            check_provider(profile, tracker.value, console.model, console.effort)
            output = console.result
        else:
            try:
                _, output, observed_session_id = run_visible(command, project, environment, codex=builtin == "codex",
                                                             activity=tracker.activity, spawn=spawn)
            except (OSError, RuntimeError, ValueError, KeyError, TypeError) as failure:
                if not provider_writes_result or tracker.value["provider_exited_at"] is None:
                    raise
                # Only the adapter's designated file can supply a result after stream failure.
                error = str(failure)
            if error is None and builtin is None and resume:
                native_session_id = resume
                session_id_source = "cli-argument"

        runtime_path(provider_result_file, runtime_root)
        if error is None and (not provider_writes_result or (builtin is None and not provider_result_file.exists())):
            with provider_result_file.open("x", encoding="utf-8") as stream:
                stream.write(output)
        if provider_result_file.exists():
            metadata = provider_result_file.lstat()
            if not stat.S_ISREG(metadata.st_mode) or metadata.st_nlink != 1:
                raise RuntimeError("provider result must be a regular file owned by the invocation")
            with provider_result_file.open("rb") as source:
                digest = hashlib.sha256()
                for chunk in iter(lambda: source.read(128 * 1024), b""):
                    digest.update(chunk)
                result_artifact = provider_result_file
                result_sha256 = digest.hexdigest()
                source.seek(0)
                runtime_path(result_file, runtime_root)
                try:
                    destination = result_file.open("xb")
                except FileExistsError:
                    result_collision = True
                    raise
                with destination:
                    shutil.copyfileobj(source, destination)
            result_artifact = result_file

        if error is None and builtin == "codex":
            header = json.loads(output)
            check_provider(profile, tracker.value, header.get("model"), header.get("reasoning effort"))
            if (("provider" in header and header["provider"] != profile["provider"])
                    or ("approval" in header and header["approval"] != "never")
                    or ("sandbox" in header and header["sandbox"].partition(" ")[0] != profile["authority"])
                    or ("service tier" in header and profile.get("service_tier") is not None
                        and header["service tier"] != profile["service_tier"])):
                raise RuntimeError("Codex header does not match the requested launch")
            native_session_id = observed_session_id
            session_id_source = "console-header" if native_session_id else None
            if not observed_session_id:
                raise RuntimeError("Codex console did not expose a session ID; do not guess or retry")
            if resume and observed_session_id != resume:
                raise RuntimeError("Codex console session ID does not match the requested resume session")
        if (error is None and tracker.value["provider_exit_code"] == 0
                and (result_artifact != result_file or not result_file.read_text(encoding="utf-8").strip())):
            raise RuntimeError("provider exited successfully without a nonempty final result")
    except (OSError, RuntimeError, ValueError, KeyError, TypeError) as failure:
        error = f"{error}. Result recovery failed: {failure}" if error is not None else str(failure)
    provider_exit_code = tracker.value["provider_exit_code"]
    if provider_exit_code not in (None, 0):
        exit_code = provider_exit_code
    else:
        exit_code = int(error is not None or provider_exit_code is None)
    outcome = "completed" if exit_code == 0 else "failed"
    receipt = tracker.finish(outcome)
    runtime_path(completion_file, runtime_root)
    tracker.publish()
    atomic_json(completion_file, {
        **receipt,
        "status_persistence": tracker.value["status_persistence"],
        "authority": profile.get("authority"),
        "exit_code": exit_code, "error": error,
        "reasoning_effort": profile.get("effort"), "result_file": str(result_file),
        "result_artifact": str(result_artifact) if result_artifact else None,
        "result_sha256": result_sha256, "result_collision": result_collision,
        "session": profile.get("session"),
        "native_session_id": native_session_id, "resumed": bool(resume),
        "requested_session_id": requested_session_id, "service_tier": profile.get("service_tier"),
        "status": outcome,
        "session_id_source": session_id_source,
        "console_mode": {"claude": "claude-activity", "agy": "agy-result"}.get(builtin, "provider-text"),
        "usage": usage,
    }, exclusive=True)
    with suppress(OSError):
        if error:
            print(f"error: {error}", file=sys.stderr, flush=True)
        print(f"TRIP role finished with exit code {exit_code}.", flush=True)
        print(f"[TRIP completion] {args.role} | {outcome} | receipt: {completion_file}", flush=True)
    if args.notify_workspace:
        try:
            from cmux_observer import notify_completion
            notice = notify_completion(completion_file, args.notify_workspace)
            delivered = notice.get("active") is True
        except (OSError, RuntimeError, ValueError):
            delivered = False
        if not delivered:
            print("[TRIP notice] Completion notification unavailable; the saved receipt remains authoritative.", file=sys.stderr, flush=True)
    return exit_code


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (OSError, RuntimeError, ValueError, KeyError, json.JSONDecodeError) as error:
        print(f"error: {error}", file=sys.stderr)
        raise SystemExit(1)
