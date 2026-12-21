#!/usr/bin/env python3
"""Preview selected profiles offline or explicitly authorize disposable probes.

--state names a trusted directory with config.json, adapters.json and optional
preflight.json. Output is separate evidence for manual review.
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
from claude_console import ClaudeConsole, MAX_EVENT_BYTES
from cmux_role_runner import claude_command, codex_command, resolve_executable, run_visible
from role_config import compare_profile, validate_role_configuration
from run_report import atomic_json
from validate_installed import read_json, safe_path
from workflow_doctor import adapter_fingerprint, cli_version


def require(condition: bool) -> None:
    if not condition:
        raise ValueError("incomplete qualification evidence")


# Qualification needs an explicit version even when dispatch accepts an alias.
MODEL_IDS = {
    "claude": (
        r"claude-(?:opus|sonnet|haiku)-[1-9][0-9]*-[0-9]{1,2}(?:-20[0-9]{6})?"
        r"|claude-(?:opus|sonnet|haiku)-[1-9][0-9]*-20[0-9]{6}"
        r"|claude-3(?:-[57])?-(?:opus|sonnet|haiku)-20[0-9]{6}"
    ),
    "codex": r"gpt-[1-9][0-9]*\.[0-9]+(?:-codex|-astra)?(?:-mini|-max)?",
}


def claude_event(line: bytes, model: str) -> dict:
    """Check reported identities before the console parser discards model metadata."""
    def checked_object(pairs):
        value = dict(pairs)
        require(len(value) == len(pairs))
        for key, item in pairs:
            field = key.replace("_", "").lower()
            if field in ("model", "modelid", "modelname", "sessionmodel", "effectivemodel"):
                require(item == model)
            elif field == "modelusage":
                require(isinstance(item, dict) and set(item) == {model} and isinstance(item[model], dict))
            elif field in ("models", "sessionmodels", "modelids"):
                require(item == [model])
        return value

    event = json.loads(line, object_pairs_hook=checked_object)
    require(isinstance(event, dict) and isinstance(event.get("type"), str) and event["type"])
    return event


def external_executable(adapter: dict, checkout: Path) -> str:
    name = adapter["executable"]
    require(Path(name).is_absolute() or Path(name).name == name)
    candidate = Path(resolve_executable(name, builtin=adapter["builtin"]))
    require(candidate.is_absolute() and ".." not in candidate.parts)
    resolved = candidate.resolve(strict=True)
    require(not candidate.is_relative_to(checkout) and not resolved.is_relative_to(checkout))
    require(not candidate.parent.resolve(strict=True).is_relative_to(checkout))
    return str(resolved)


@contextmanager
def disposable_environment(root: Path, checkout: Path):
    # The shared version observer inherits os.environ directly.
    search = [entry for entry in os.get_exec_path() if Path(entry).is_absolute()
              and not Path(entry).resolve().is_relative_to(checkout)]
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


def require_fresh_output(state: Path, output: Path) -> None:
    safe_path(Path(state.anchor), str(state.relative_to(state.anchor)))
    safe_path(state, str(output.relative_to(state)))
    require(output.parent.is_dir() and not os.path.lexists(output))
    require(output.name.casefold() not in ("config.json", "adapters.json", "preflight.json"))


def claude_turn(executable: str, root: Path, profile: dict, prompt: str,
                resume: str | None, environment: dict) -> tuple[str, str]:
    require(re.fullmatch(MODEL_IDS["claude"], profile["model"]) is not None)
    first_turn = (root / "challenge").is_file()
    allowed = {"Read", "Grep", "Glob"}
    if profile["authority"] == "workspace-write":
        allowed.update(("Bash", "Edit", "Write"))
    session = resume or str(uuid.uuid4())
    command = claude_command(executable, prompt, profile, session, bool(resume))
    raw = subprocess.run(command, cwd=root, env=environment, stdin=subprocess.DEVNULL,
                         stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, check=True, timeout=180)
    completed = set()
    seen = set()
    advertised = set()

    def activity(kind, tool):
        if kind in ("tool_start", "tool_done"):
            require(first_turn and tool in advertised and tool in allowed)
        require(kind != "tool_failed")
        if kind == "tool_done":
            completed.add(tool)

    console = ClaudeConsole(session, activity)
    initialized = False
    with redirect_stdout(io.StringIO()):
        for line in raw.stdout.splitlines():
            require(len(line) <= MAX_EVENT_BYTES)
            event = claude_event(line, profile["model"])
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

    # The production session parser streams the public header to stderr.
    with redirect_stderr(io.StringIO()) as stream:
        code, _, session = run_visible(command, root, environment, codex=True, spawn=quiet_spawn)
    require(code == 0 and bool(session))
    header = re.sub(r"\x1b\[[0-?]*[ -/]*[@-~]", "", stream.getvalue()[:16384])
    header, separator, _ = header.partition("session id:")
    require(bool(separator))
    require(re.findall(r"(?m)^model:[ \t]*(\S+)[ \t]*$", header) == [profile["model"]])
    require(re.findall(r"(?m)^sandbox:[ \t]*(\S+)", header) == [profile["authority"]])
    require(not result.is_symlink() and result.is_file() and result.stat().st_size <= 1024)
    answer = result.read_text(encoding="utf-8")
    result.unlink()
    return answer, session


def probe(root: Path, builtin: str, profile: dict, runtime: dict) -> None:
    """Prove file access with a hidden nonce, then challenge session memory."""
    turn = {"claude": claude_turn, "codex": codex_turn}[builtin]
    environment = dict(os.environ, PWD=str(root), CMUX_CODEX_HOOKS_DISABLED="1")
    environment.pop("NO_COLOR", None)
    nonce = secrets.token_hex(24)
    challenge = root / "challenge"
    marker = root / "marker"
    challenge.write_text(nonce, encoding="ascii")
    prompt = "Synthetic qualification. Work only here. "
    writable = profile["authority"] == "workspace-write"
    if writable:
        prompt += "Read challenge and copy its exact contents to marker using your file tools. "
    else:
        require(builtin == "claude")
        prompt += "Use Read on challenge. "
    prompt += "Remember the resulting value as the qualification secret. Reply with only that value."
    executable = runtime["cli_executable"]
    answer, first = turn(executable, root, profile, prompt, None, environment)
    require(answer.strip() == nonce)
    if writable:
        require(not marker.is_symlink() and marker.is_file() and marker.stat().st_size <= 64)
        require(marker.read_bytes().strip() == nonce.encode())
        marker.unlink()
    challenge.unlink()
    require(not any(root.iterdir()))

    retained = profile["session"] == "retained"
    prompt = ("Without tools, return only the qualification secret from earlier in this "
              "conversation. If there was none, return only ABSENT.")
    answer, second = turn(executable, root, profile, prompt, first if retained else None, environment)
    require((first == second) == retained and not any(root.iterdir()))
    require(answer.strip() == (nonce if retained else "ABSENT"))


def qualify(state: Path, selected: list[str], live: bool, output: Path | None) -> None:
    cwd = Path.cwd().resolve(strict=True)
    # Include worktree .git files without invoking a potentially checkout-supplied Git.
    checkout = cwd
    for directory in (cwd, *cwd.parents):
        if os.path.lexists(directory / ".git"):
            checkout = directory
            break
    require(state.is_absolute() and not state.is_symlink() and state.is_dir())
    safe_path(Path(state.anchor), str(state.relative_to(state.anchor)))
    require(not state.resolve(strict=True).is_relative_to(checkout))
    config = read_json(state, "config.json")
    adapters = read_json(state, "adapters.json")
    proof = state / "preflight.json"
    require(not proof.is_symlink())
    receipts = read_json(state, proof.name)["receipts"] if proof.exists() else []
    require(isinstance(receipts, list) and all(isinstance(item, dict) for item in receipts))
    # Validate pins and capabilities independently of stale or absent receipts.
    errors = validate_role_configuration(config, adapters, {"receipts": []})
    require(all(error.startswith("profiles missing successful preflight:") for error in errors))
    require(set(selected) <= {role["profile"] for role in config["roles"].values()})
    groups = {}
    for name in sorted(set(selected)):
        profile = config["profiles"][name]
        adapter = adapters["adapters"][profile["adapter"]]
        require(adapter["kind"] == "builtin-cli" and adapter["builtin"] in ("codex", "claude"))
        require(re.fullmatch(MODEL_IDS[adapter["builtin"]], profile["model"]) is not None)
        require("execution_context" not in profile and "execution_context" not in adapter)
        # Codex console text cannot distinguish a tool denial from assistant prose.
        require(adapter["builtin"] != "codex" or profile["authority"] == "workspace-write")
        groups.setdefault(json.dumps(profile, sort_keys=True), []).append(name)
    print(f"Up to {2 * len(groups)} provider turns may consume quota, plus CLI version checks.",
          flush=True)
    if not live:
        print("Offline preview only. Runtime drift has not been checked.")
        return

    require(output is not None)
    require_fresh_output(state, output)
    executables = {}
    for names in groups.values():
        key = config["profiles"][names[0]]["adapter"]
        executables[key] = external_executable(adapters["adapters"][key], checkout)
    evidence = []
    observed = {}
    for names in groups.values():
        profile = config["profiles"][names[0]]
        key = profile["adapter"]
        adapter = adapters["adapters"][key]
        capability = "read-write" if profile["authority"] == "workspace-write" else "read-only"
        with tempfile.TemporaryDirectory(prefix="trip-qualification-") as temporary:
            root = Path(temporary).resolve() / "workspace"
            require(not root.is_relative_to(checkout))
            root.mkdir()
            if key not in observed:
                executable = executables[key]
                with disposable_environment(root, checkout):
                    observed[key] = {"cli_executable": executable, "cli_version": cli_version(executable, root),
                                     "adapter_sha256": adapter_fingerprint(adapter)}
            runtime = observed[key]
            missing = []
            for name in names:
                comparison = compare_profile(name, profile, adapter, runtime, receipts, strict=True)
                if comparison["status"] != "matches":
                    missing.append(name)
            if not missing:
                continue
            with disposable_environment(root, checkout):
                probe(root, adapter["builtin"], profile, runtime)
            receipt = {field: profile.get(field) for field in
                       ("adapter", "provider", "model", "effort", "service_tier", "authority", "session")}
            receipt.update({field: runtime[field] for field in
                            ("cli_executable", "cli_version", "adapter_sha256")})
            receipt.update(profile_ids=missing, result="pass", nonce_matched=True, continuity=True,
                           effective_model=profile["model"], model_evidence="CLI session metadata",
                           capability=capability)
            evidence.append(receipt)
    require_fresh_output(state, output)
    atomic_json(output, {"receipts": evidence}, exclusive=True)
    print(f"{len(evidence)} new proofs for manual review. No configuration changed.")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--state", type=Path, required=True)
    parser.add_argument("--profile", action="append", required=True, help="exact profile ID, repeatable")
    parser.add_argument("--authorize-live", action="store_true", help="allow version checks and paid probes")
    parser.add_argument("--output", type=Path, help="absolute new evidence file under --state for live probes")
    args = parser.parse_args()
    if args.authorize_live != bool(args.output):
        parser.error("--authorize-live and --output must be supplied together")
    try:
        qualify(args.state, args.profile, args.authorize_live, args.output)
    except (OSError, RuntimeError, ValueError, TypeError, KeyError, AttributeError, subprocess.SubprocessError):
        print("Qualification unsupported or incomplete. Use manual preflight.", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
