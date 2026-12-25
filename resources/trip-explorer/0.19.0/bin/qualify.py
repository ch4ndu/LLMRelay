#!/usr/bin/env python3
"""Preview selected profiles offline or explicitly authorize disposable probes.

Run from the project. Preview runs local CLI version checks only. Live approval
covers the displayed provider turn ceiling and private storage of each result.
"""

from __future__ import annotations

import argparse
import io
import json
import os
import re
import secrets
import signal
import subprocess
import sys
import tempfile
import uuid
from contextlib import contextmanager, redirect_stderr, redirect_stdout, suppress
from pathlib import Path

sys.dont_write_bytecode = True
from claude_console import ClaudeConsole, MAX_EVENT_BYTES, MODEL_FIELDS
from cmux_role_runner import CodexHeaderError, claude_command, codex_command, run_visible
import capability_store as store
from role_config import (ROLE_REQUIREMENTS, capability_identity, match_capability, uses_store,
                         validate_role_configuration, with_session_profiles)
from validate_installed import read_json, safe_path
from workflow_doctor import observe_runtime


def require(condition: bool) -> None:
    if not condition:
        raise ValueError("incomplete qualification evidence")


def record_effort(profile: dict, value: str) -> None:
    require(isinstance(value, str) and value == profile.get("effort"))
    profile["observed_effort"] = value


def claude_event(line: bytes, profile: dict) -> dict:
    """Keep strict probe model checks. Only ClaudeConsole collects invocation effort."""
    model = profile["model"]

    def checked_object(pairs):
        value = dict(pairs)
        require(len(value) == len(pairs))
        for key, item in pairs:
            field = key.replace("_", "").lower()
            if field in MODEL_FIELDS:
                require(item == model)
            elif field == "modelusage":
                require(isinstance(item, dict) and set(item) == {model} and isinstance(item[model], dict))
            elif field in ("models", "sessionmodels", "modelids"):
                require(item == [model])
        return value

    event = json.loads(line, object_pairs_hook=checked_object)
    require(isinstance(event, dict) and isinstance(event.get("type"), str) and event["type"])
    return event


@contextmanager
def disposable_environment(root: Path, checkout: Path):
    # The shared version observer inherits os.environ directly.
    search = [entry for entry in os.get_exec_path() if Path(entry).is_absolute()
              and not Path(entry).is_relative_to(checkout) and not Path(entry).resolve().is_relative_to(checkout)]
    require(bool(search))
    saved = {key: value for key, value in os.environ.items()
             if key.startswith("GIT_") or key in {
                 "PATH", "PWD", "OLDPWD", "INIT_CWD", "CDPATH", "CLAUDE_PROJECT_DIR", "CODEX_CWD",
             }}
    for key in saved:
        del os.environ[key]
    os.environ["PWD"] = str(root)
    os.environ["PATH"] = os.pathsep.join(search)
    try:
        yield
    finally:
        os.environ.pop("PWD", None)
        os.environ.pop("PATH", None)
        os.environ.update(saved)


def claude_turn(executable: str, root: Path, profile: dict, prompt: str,
                resume: str | None, environment: dict) -> tuple[str, str]:
    first_turn = (root / "challenge").is_file()
    paths = {"Read": str(root / "challenge")}
    if profile["authority"] == "workspace-write":
        paths["Write"] = str(root / "marker")
    session = resume or str(uuid.uuid4())
    command = claude_command(executable, prompt, profile, session, bool(resume))
    raw = subprocess.run(command, cwd=root, env=environment, stdin=subprocess.DEVNULL,
                         stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, check=True, timeout=180)
    completed = set()
    seen = set()
    advertised = set()

    def activity(kind, tool):
        if kind in ("tool_start", "tool_done"):
            require(first_turn and tool in advertised and tool in ("Read", "Write"))
        require(kind != "tool_failed")
        if kind == "tool_done":
            completed.add(tool)

    console = ClaudeConsole(session, activity)
    initialized = False
    with redirect_stdout(io.StringIO()):
        for line in raw.stdout.splitlines():
            require(len(line) <= MAX_EVENT_BYTES)
            event = claude_event(line, profile)
            require(not console.result_seen)
            require(event.get("session_id", session) == session and not event.get("permission_denials"))
            if event.get("type") == "system" and event.get("subtype") == "init":
                require(not initialized and event.get("model") == profile["model"])
                tools = event.get("tools")
                require(isinstance(tools, list) and "Read" in tools)
                advertised.update(tools)
                if profile["authority"] == "read-only":
                    require(set(tools) <= {"Read", "Grep", "Glob"})
                else:
                    require("Write" in tools)
                initialized = True
            elif event.get("type") in ("assistant", "user"):
                require(isinstance(event.get("message"), dict))
                content = event["message"].get("content")
                require(isinstance(content, list))
                for block in content:
                    require(isinstance(block, dict))
                    if block.get("type") == "tool_use":
                        identity = block.get("id")
                        require(event["type"] == "assistant" and initialized and first_turn)
                        require(isinstance(identity, str) and identity.strip() and identity not in seen)
                        tool = block.get("name")
                        require(tool in paths and block["input"]["file_path"] == paths[tool])
                        del paths[tool]
                        seen.add(identity)
                    elif block.get("type") == "tool_result":
                        require(event["type"] == "user" and block.get("tool_use_id") in console.tools)
                        require(block.get("is_error", False) is False)
            elif event.get("type") == "tool_progress":
                identity = event.get("tool_use_id")
                require(first_turn and identity in console.tools)
                require(event.get("tool_name", console.tools[identity]) == console.tools[identity])
            console.accept(line)
            require(not console.error)
        console.finish()
    require(initialized and not console.error and not console.tools and console.session_id == session)
    # A two-turn observation is complete only when both turns report effort.
    prior_effort = profile.get("observed_effort")
    if console.effort is not None:
        record_effort(profile, console.effort)
    if console.effort is None or (not first_turn and prior_effort is None):
        profile["observed_effort"] = None
    if first_turn:
        require("Read" in completed)
        if profile["authority"] == "workspace-write":
            require("Write" in completed)
    else:
        require(not completed)
    return console.result, session


def codex_turn(executable: str, root: Path, profile: dict, prompt: str,
               resume: str | None, environment: dict) -> tuple[str, str]:
    result = root.parent / "answer"
    command = codex_command(executable, root, prompt, result, profile, resume)

    @contextmanager
    def quiet_spawn(*args, **kwargs):
        kwargs.update(stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, start_new_session=True)
        with subprocess.Popen(*args, **kwargs) as process:
            try:
                _, diagnostics = process.communicate(timeout=180)
            except subprocess.TimeoutExpired:
                with suppress(ProcessLookupError):
                    os.killpg(process.pid, signal.SIGKILL)
                raise
            # Replay bounded-time output through run_visible's session parser.
            process.stderr = io.BytesIO(diagnostics)
            yield process

    # Share the bounded header parser with production. Never read identity from response prose.
    with redirect_stderr(io.StringIO()):
        code, metadata, session = run_visible(command, root, environment, codex=True, spawn=quiet_spawn)
    require(code == 0 and bool(session))
    fields = json.loads(metadata)
    require(fields["model"] == profile["model"] and fields["approval"] == "never")
    require(fields.get("provider", profile["provider"]) == profile["provider"])
    if profile.get("service_tier") and "service tier" in fields:
        require(fields["service tier"] == profile["service_tier"])
    # Writer headers can list additional writable roots after the mode.
    sandbox = fields["sandbox"]
    if profile["authority"] == "workspace-write":
        sandbox = re.sub(r" \[[^\]]*\]$", "", sandbox)
    require(sandbox == profile["authority"])
    if "reasoning effort" in fields:
        record_effort(profile, fields["reasoning effort"])
    require(not result.is_symlink() and result.is_file() and result.stat().st_size <= 1024)
    answer = result.read_text(encoding="utf-8")
    result.unlink()
    return answer, session


def probe(root: Path, builtin: str, profile: dict, runtime: dict, *, recheck=None) -> str | None:
    """Prove file access with a hidden nonce, then challenge session memory."""
    profile = dict(profile, observed_effort=None)
    turn = {"claude": claude_turn, "codex": codex_turn}[builtin]
    environment = dict(os.environ, PWD=str(root), CMUX_CODEX_HOOKS_DISABLED="1")
    environment.pop("NO_COLOR", None)
    nonce = secrets.token_hex(24)
    challenge = root / "challenge"
    marker = root / "marker"
    challenge.write_text(nonce, encoding="ascii")
    prompt = "Synthetic qualification. Work only here. "
    writable = profile["authority"] == "workspace-write"
    if builtin == "claude":
        prompt += (f"Use Read directly on the exact absolute path {json.dumps(str(challenge.resolve()))}. "
                   "Do not discover or search for files. Do not use Glob or Grep. ")
        if writable:
            prompt += f"Use Write to copy its exact contents to {json.dumps(str(marker.resolve()))}. "
        prompt += "Use no other tools. "
    else:
        prompt += "Read the file challenge. "
        prompt += "Copy its exact contents to marker. " if writable else "Do not write any files. "
    prompt += "Remember the resulting value as the qualification secret. Reply with only that value."
    executable = runtime["cli_executable"]
    if recheck:
        recheck()
    answer, first = turn(executable, root, profile, prompt, None, environment)
    require(not root.is_symlink() and answer.strip() == nonce)
    if writable:
        require(not marker.is_symlink() and marker.is_file() and marker.stat().st_size <= 64)
        require(marker.read_bytes().strip() == nonce.encode())
        marker.unlink()
    require(not challenge.is_symlink() and challenge.is_file() and challenge.stat().st_size == len(nonce))
    require(challenge.read_bytes() == nonce.encode())
    challenge.unlink()
    require(not any(root.iterdir()))

    retained = profile["session"] == "retained"
    prompt = ("Without tools, return only the qualification secret from earlier in this "
              "conversation. If there was none, return only ABSENT.")
    if recheck:
        recheck()
    answer, second = turn(executable, root, profile, prompt, first if retained else None, environment)
    require((first == second) == retained and not root.is_symlink() and not any(root.iterdir()))
    require(answer.strip() == (nonce if retained else "ABSENT"))
    return profile["observed_effort"]


ERRORS = (OSError, RuntimeError, ValueError, TypeError, KeyError, AttributeError, subprocess.SubprocessError)


def documents(state: Path, external: bool) -> tuple[dict, dict, list]:
    require(state.is_absolute() and state.is_dir())
    safe_path(Path(state.anchor), str(state.relative_to(state.anchor)))

    def read(name):
        require(safe_path(state, name).stat().st_nlink == 1)
        return read_json(state, name)

    config, adapters = read("config.json"), read("adapters.json")
    receipts = []
    if safe_path(state, "preflight.json").exists():
        receipts = read("preflight.json")["receipts"]
        require(isinstance(receipts, list) and all(isinstance(item, dict) for item in receipts))
    return config, adapters, receipts


def selections(config: dict, adapters: dict, roles, profiles, fallback):
    def validate(candidate):
        errors = validate_role_configuration(candidate, adapters, {"receipts": []}, runtime=True)
        require(all(error.startswith("profiles missing successful preflight:") for error in errors))

    validate(config)
    selected = {}
    if not roles and not profiles:
        roles = ROLE_REQUIREMENTS
    for role in sorted(set(roles)):
        name = config["roles"][role]["profile"]
        selected.setdefault(name, []).append(role)
    for name in sorted(set(profiles)) + sorted(set(fallback) - set(profiles)):
        profile = config["profiles"][name]
        contract = profile.get("authority"), profile.get("session")
        role = next((key for key, value in ROLE_REQUIREMENTS.items() if value == contract), None)
        require(role is not None)
        validate(with_session_profiles(config, {role: name}))
        selected.setdefault(name, [])
    for name, bindings in selected.items():
        profile = dict(config["profiles"][name], id=name)
        optional = not bindings and name not in profiles
        yield profile, dict(profile=name, roles=bindings, fallback=optional, effort=profile.get("effort"))


def preview(project, state, external, inputs, roles, profiles, fallback, include_fallback):
    config, adapters, receipts = inputs
    runtimes, capabilities = {}, {}
    other = []
    for profile, request in selections(config, adapters, roles, profiles, fallback):
        key = profile["adapter"]
        adapter = adapters["adapters"][key]
        if not uses_store(adapter):
            other.append(dict(request, status="manual", adapter=key, model=profile["model"]))
            continue
        if key not in runtimes:
            runtimes[key] = observe_runtime(project, key, adapter, external=external)
        runtime = runtimes[key]
        match = match_capability(project, profile, adapter, runtime, receipts, external=external)
        evidence = match.get("evidence")
        if evidence == "blocked":
            other.append(dict(request, status="blocked", adapter=key, model=profile["model"],
                              reason=match["missing"]))
            continue
        identity = capability_identity(profile, adapter, runtime, external=external)
        group = capabilities.setdefault(store.digest(identity), dict(
            identity=identity, effort=profile.get("effort"), previous=match["attempt"],
            requests=[], status="covered"))
        require(group["previous"] == match["attempt"])
        if match["status"] == "matches":
            request.update(tested_effort=match["tested_effort"], observed_effort=match["observed_effort"])
        group["requests"].append(request)
        if evidence in ("pending", "ambiguous") or (evidence == "pass" and match["status"] != "matches"):
            group.update(status="blocked", reason=match["drift"] or match["missing"])
        elif match["status"] != "matches" and group["status"] != "blocked":
            group.update(status="automated")

    groups = []
    primary_calls = fallback_calls = 0
    for group in capabilities.values():
        optional = all(item["fallback"] for item in group["requests"])
        group["fallback"] = optional
        if group["status"] != "automated":
            other.append(group)
            continue
        if optional:
            fallback_calls += 2
        else:
            primary_calls += 2
        if optional and not include_fallback:
            other.append(group)
        else:
            reserved = store.reservations(project, group["identity"])
            if reserved:
                group["replaces"] = reserved
            groups.append(group)
    return dict(project=str(project), state=str(state), inputs_sha256=store.digest(inputs),
                include_fallback=include_fallback, primary_calls=primary_calls, fallback_calls=fallback_calls,
                calls=2 * len(groups), save_results=True, groups=groups, other=other)


def dispatch(project, state, external, batch, approval, group):
    identity = group["identity"]
    name = group["requests"][0]["profile"]

    def recheck():
        inputs = documents(state, external)
        require(store.digest(inputs) == batch["inputs_sha256"])
        config, adapters, _ = inputs
        profile = dict(config["profiles"][name], id=name)
        key = profile["adapter"]
        adapter = adapters["adapters"][key]
        runtime = observe_runtime(project, key, adapter, external=external)
        require(capability_identity(profile, adapter, runtime, external=external) == identity)
        require(profile.get("effort") == group["effort"])
        return profile

    require(not Path(tempfile.gettempdir()).resolve().is_relative_to(project))
    with tempfile.TemporaryDirectory(prefix="trip-qualification-") as temporary:
        root = Path(temporary).resolve() / "workspace"
        require(not root.is_relative_to(project))
        root.mkdir()
        with disposable_environment(root, project):
            profile = recheck()
            attempt = store.start(project, approval, group)
            try:
                observed = probe(root, identity["builtin"], profile, identity, recheck=recheck)
                require(not root.is_symlink() and list(root.parent.iterdir()) == [root])
                recheck()
            except subprocess.TimeoutExpired:
                store.finish(project, identity, attempt, "ambiguous")
                raise
            except ERRORS:
                store.finish(project, identity, attempt, "fail")
                raise
            store.finish(project, identity, attempt, "pass", observed_effort=observed)
            return observed


def qualify(state: Path, selected=(), approval=None, max_calls=None, *,
            roles=(), fallback=(), include_fallback=False, portable=False) -> dict:
    cwd = Path.cwd().resolve(strict=True)
    project = next((path for path in (cwd, *cwd.parents) if os.path.lexists(path / ".git")), cwd)
    installed = state == project / ".agents/trip-explorer"
    if not installed:
        require(not state.is_relative_to(project) and state.parts[-2:] != (".agents", "trip-explorer"))
    external = not (installed or portable)
    require(not include_fallback or fallback)
    inputs = documents(state, external)
    with disposable_environment(Path("/"), project):
        batch = preview(project, state, external, inputs, roles, selected, fallback, include_fallback)
    digest = store.digest(batch)
    print(json.dumps(dict(batch, preview_sha256=digest), indent=2), flush=True)
    if approval is None:
        require(max_calls is None)
        return batch
    require(approval == digest and max_calls == batch["calls"] and max_calls > 0)
    store.claim(project, approval, batch)
    failed = False
    for group in batch["groups"]:
        names = [item["profile"] for item in group["requests"]]
        try:
            observed = dispatch(project, state, external, batch, approval, group)
        except ERRORS as error:
            failed = True
            # Only emit predefined labels, never raw provider output or challenge data.
            diagnostic = type(error).__name__
            if isinstance(error, CodexHeaderError) or str(error) in {
                    "incomplete qualification evidence", "qualification effort mismatch"}:
                diagnostic = str(error)
            print(json.dumps(dict(profiles=names, status="incomplete", error=diagnostic)),
                  file=sys.stderr, flush=True)
            if isinstance(error, CodexHeaderError):
                break
        else:
            print(json.dumps(dict(profiles=names, status="pass", tested_effort=group["effort"],
                                  observed_effort=observed or "unknown")), flush=True)
    require(not failed)
    return batch


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--state", type=Path, required=True, help="absolute trusted state or project's .agents/trip-explorer")
    parser.add_argument("--portable", action="store_true", help="qualify staged inputs for a new project installation")
    parser.add_argument("--role", action="append", default=[], choices=ROLE_REQUIREMENTS,
                        help="repeatable, defaults to all roles if no role or profile given")
    parser.add_argument("--profile", action="append", default=[], help="exact primary profile ID, repeatable")
    parser.add_argument("--fallback-profile", action="append", default=[], help="quote separately, repeatable")
    parser.add_argument("--include-fallback", action="store_true", help="include quoted fallback in approval scope")
    parser.add_argument("--authorize-live", metavar="PREVIEW_SHA256", help="approve this exact batch and save results")
    parser.add_argument("--max-calls", type=int, help="must equal the preview's calls")
    args = parser.parse_args()
    if (args.authorize_live is None) != (args.max_calls is None):
        parser.error("--authorize-live and --max-calls must be supplied together")
    try:
        batch = qualify(args.state, args.profile, args.authorize_live, args.max_calls,
                        roles=args.role, fallback=args.fallback_profile, include_fallback=args.include_fallback,
                        portable=args.portable)
    except ERRORS:
        print("Qualification incomplete. Check selection, approval and current evidence before retrying.", file=sys.stderr)
        return 1
    return int(any(item["status"] == "blocked" and (not item["fallback"] or args.include_fallback)
                   for item in batch["other"]))


if __name__ == "__main__":
    sys.exit(main())
