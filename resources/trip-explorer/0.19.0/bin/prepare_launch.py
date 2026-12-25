#!/usr/bin/env python3
"""Reserve one ignored attempt and print literal argv for a separate launch."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import sys
import uuid
from pathlib import Path

sys.dont_write_bytecode = True
BIN = Path(__file__).resolve().parent
sys.path.insert(0, str(BIN))

from cmux_observer import LaunchScope, SURFACE_PATTERN, WORKSPACE_ID_PATTERN
from global_state import load_global_state
from role_config import (MODEL_IDS, ROLE_REQUIREMENTS, selected_profile, uses_store,
                         validate_role_configuration, with_session_profiles)
from run_report import (RESERVED_ROOT_NAMES, canonical_uuid, open_directory, staged_result,
                        status_path, validate_attempt_fields)
from runtime_storage import RUNTIME, check_local_ignore, repository, unignored
from validate_installed import read_json, safe_path


def resolve_profile(project: Path, args: argparse.Namespace) -> dict:
    # Dispatch alone observes the executable and requires live qualification.
    if args.global_state is not None:
        documents = load_global_state(project, args.global_state)
    else:
        documents = {key: read_json(project, f".agents/trip-explorer/{key}.json")
                     for key in ("config", "adapters", "preflight")}
    config, adapters = documents["config"], documents["adapters"]
    if args.session_profile is not None:
        config = with_session_profiles(config, {args.role: args.session_profile})
    errors = validate_role_configuration(config, adapters, documents["preflight"], proof_role=args.role, runtime=True)
    if errors:
        raise ValueError("; ".join(errors))
    profile = selected_profile(config, adapters, args.role, args.session_effort)
    adapter = adapters["adapters"][profile["adapter"]]
    if uses_store(adapter) and not re.fullmatch(MODEL_IDS[adapter["builtin"]], profile["model"]):
        raise ValueError("exact versioned model required")
    if adapter["kind"] == "native-agent" or (adapter["kind"] != "builtin-cli" and args.session_profile is not None):
        raise ValueError("selected profile cannot use this CLI launch route")
    return profile


def launch_prefix(project: Path, args: argparse.Namespace) -> list[str]:
    if args.workspace is None:
        if args.surface is not None:
            raise ValueError("--surface requires --workspace")
        prefix = ["python3", str(BIN / "cmux_role_runner.py")]
    else:
        if not WORKSPACE_ID_PATTERN.fullmatch(args.workspace):
            raise ValueError("expected an exact workspace ref or UUID")
        if args.surface is not None and not SURFACE_PATTERN.fullmatch(args.surface):
            raise ValueError("expected an exact surface ref or UUID")
        prefix = ["python3", str(BIN / "cmux_observer.py"), "launch"]
    prefix.extend(["--project", str(project)])
    if args.global_state is not None:
        prefix.extend(["--global-state", str(args.global_state)])
    if args.workspace is not None:
        prefix.extend(["--workspace", args.workspace])
    prefix.extend(["--role", args.role])
    if args.session_profile is not None:
        prefix.extend(["--session-profile", args.session_profile])
    if args.session_effort is not None:
        prefix.extend(["--session-effort", args.session_effort])
    return prefix


def reserve(expect: Path, data: bytes) -> None:
    # Pin each directory while writing so a swapped task symlink cannot redirect the reservation.
    with open_directory(expect.parent.parent) as task:
        os.mkdir(expect.parent.name, 0o700, dir_fd=task)
        directory = os.open(expect.parent.name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=task)
        try:
            fd = os.open(expect.name, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600, dir_fd=directory)
        finally:
            os.close(directory)
        with os.fdopen(fd, "wb") as stream:
            stream.write(data)


def prepare(args: argparse.Namespace) -> dict:
    project = repository(args.project)
    profile = resolve_profile(project, args)
    prefix = launch_prefix(project, args)
    prompt = args.prompt_file.absolute()
    relative = prompt.relative_to(project / RUNTIME)
    if len(relative.parts) < 2 or relative.parts[0].casefold() in RESERVED_ROOT_NAMES:
        raise ValueError("prompt must be inside an ordinary task directory")
    task = check_local_ignore(project, relative.parts[0])
    paths = [prompt]
    tail = []
    if args.resume_session is not None or args.resume_from is not None:
        if profile["session"] != "retained" or args.resume_session is None or args.resume_from is None:
            raise ValueError("retained resume requires both --resume-session and --resume-from")
        source = args.resume_from.absolute()
        paths.append(source)
        tail.extend(["--resume-session", args.resume_session, "--resume-from", str(source)])
    if args.surface is not None:
        tail.extend(["--surface", args.surface])
    for path in paths:
        if not safe_path(task, str(path.relative_to(task))).is_file():
            raise ValueError("expected an existing task file")

    invocation = str(uuid.uuid4())
    directory = task / invocation
    result, completion, expect = directory / "result.md", directory / "completion.json", directory / "expect.json"
    item = dict(project=str(project), role=args.role, invocation_id=invocation, resume_session=args.resume_session,
                completion_file=str(completion), result_file=str(result), profile=profile["id"],
                provider=profile["provider"], adapter=profile["adapter"], model=profile["model"],
                authority=profile["authority"], session=profile["session"],
                reasoning_effort=profile.get("effort"), service_tier=profile.get("service_tier"))
    validate_attempt_fields(project, item)
    paths.extend([result, completion, expect, status_path(completion), staged_result(item)])
    if unignored(project, [path.relative_to(project).as_posix() for path in paths]):
        raise ValueError("all launch files must be ignored by Git")
    data = (json.dumps([item], indent=2, sort_keys=True) + "\n").encode("utf-8")
    if len(data) > 1024 * 1024:
        raise ValueError("oversized expectation")
    reserve(expect, data)
    argv = [*prefix, "--invocation-id", invocation, "--prompt-file", str(prompt),
            "--result-file", str(result), "--completion-file", str(completion), *tail]
    return {"argv": argv, "prefix": prefix, "expect": str(expect),
            "expect_sha256": hashlib.sha256(data).hexdigest(), "attempt": item}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--project", action=LaunchScope, type=Path, required=True)
    parser.add_argument("--global-state", action=LaunchScope, type=Path)
    parser.add_argument("--workspace", action=LaunchScope, help="select cmux instead of direct launch")
    parser.add_argument("--surface", action=LaunchScope)
    parser.add_argument("--role", action=LaunchScope, choices=tuple(ROLE_REQUIREMENTS), required=True)
    parser.add_argument("--session-profile", action=LaunchScope)
    parser.add_argument("--session-effort", action=LaunchScope)
    parser.add_argument("--prompt-file", action=LaunchScope, type=Path, required=True)
    parser.add_argument("--resume-session", action=LaunchScope, type=canonical_uuid)
    parser.add_argument("--resume-from", action=LaunchScope, type=Path)
    args = parser.parse_args()
    try:
        print(json.dumps(prepare(args), indent=2))
        return 0
    except (OSError, RuntimeError, ValueError, KeyError, TypeError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    raise SystemExit(main())
