#!/usr/bin/env python3
"""Best-effort cmux workspace and role-console orchestration."""

from __future__ import annotations

import argparse
import json
import os
import re
import shlex
import shutil
import socket
import subprocess
import tempfile
from pathlib import Path


MAX_MESSAGE = 900
MAX_SOURCE = 80
CMUX_LEVEL = {"debug": "info", "info": "info", "warn": "warning", "error": "error"}
CONTEXT_PATTERN = re.compile(r"^[a-z0-9_]+$")
UUID_PATTERN = r"[0-9a-fA-F]{8}-(?:[0-9a-fA-F]{4}-){3}[0-9a-fA-F]{12}"
WORKSPACE_ID_PATTERN = re.compile(r"workspace:[0-9]+|" + UUID_PATTERN)
WORKSPACE_PATTERN = re.compile(r"(?<![A-Za-z0-9_:-])(" + WORKSPACE_ID_PATTERN.pattern + r")(?![A-Za-z0-9_:-])")
SURFACE_PATTERN = re.compile(r"surface:[0-9]+|" + UUID_PATTERN)


def compact(value: str, limit: int) -> str:
    normalized = " ".join(value.split())
    return normalized if len(normalized) <= limit else normalized[: limit - 1] + "…"


def result(active: bool, **values: object) -> int:
    print(json.dumps({"active": active, **values}, sort_keys=True))
    return 0


def cmux_command(
    binary: str, *arguments: str, workspace: str | None = None
) -> subprocess.CompletedProcess[str]:
    environment = os.environ.copy()
    if workspace:
        environment["CMUX_WORKSPACE_ID"] = workspace
    return subprocess.run(
        [binary, *arguments], check=False, capture_output=True, text=True,
        timeout=5, env=environment,
    )


def available(mode: str, diagnostics: dict | None = None) -> tuple[str | None, str | None]:
    details = diagnostics if diagnostics is not None else {}
    selected = os.environ.get("TRIP_CMUX", mode).lower()
    details.update(mode=selected, sandbox=os.environ.get("CODEX_SANDBOX"),
                   workspace=os.environ.get("CMUX_WORKSPACE_ID"),
                   surface=os.environ.get("CMUX_SURFACE_ID"))
    if selected == "off":
        return None, "disabled"
    binary = shutil.which("cmux")
    details["executable"] = binary
    if binary is None:
        return None, "cmux-not-installed"
    try:
        ping = cmux_command(binary, "ping")
    except subprocess.TimeoutExpired:
        details["timeout_seconds"] = 5
        return None, "cmux-probe-timeout"
    except OSError as error:
        details.update(error_type=type(error).__name__, errno=error.errno)
        return None, "cmux-access-denied" if isinstance(error, PermissionError) else "cmux-exec-failed"
    details.update(exit_code=ping.returncode, stderr=compact(ping.stderr or "", MAX_MESSAGE))
    if ping.returncode == 0:
        return binary, None
    # The CLI can report "no live socket" when Seatbelt denied connect().
    # Inspect only known local socket paths, without sending any commands.
    explicit = os.environ.get("CMUX_SOCKET_PATH")
    candidates = [Path(explicit)] if explicit else [
        Path.home() / ".local/state/cmux/cmux.sock", Path("/tmp/cmux.sock"),
        Path.home() / f".local/state/cmux/cmux-{os.getuid()}.sock",
        Path(f"/tmp/cmux-{os.getuid()}.sock"),
    ]
    details["sockets"] = []
    denied = False
    for path in candidates:
        entry = {"path": str(path)}
        details["sockets"].append(entry)
        try:
            entry["present"] = path.is_socket()
            if entry["present"]:
                with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as connection:
                    connection.settimeout(1)
                    connection.connect(str(path))
                entry["connect"] = "accepted"
        except OSError as error:
            entry.update(error_type=type(error).__name__, errno=error.errno)
            denied = denied or isinstance(error, PermissionError)
    message = (ping.stderr or "").lower()
    if denied or any(word in message for word in ("access denied", "permission denied", "operation not permitted")):
        return None, "cmux-access-denied"
    # A read error alone does not prove an ACL rejection or a stopped server.
    return None, "cmux-connection-failed"


def workspace_arguments(workspace: str | None) -> list[str]:
    return ["--workspace", workspace] if workspace else []


def parse_workspace(output: str) -> str | None:
    match = WORKSPACE_PATTERN.search(output)
    return match.group(1) if match else None


def cmux_json(binary: str, workspace: str, *command: str) -> dict:
    response = cmux_command(binary, "--json", "--id-format", "both", *command,
                            "--workspace", workspace, workspace=workspace)
    if response.returncode:
        raise ValueError("cmux command failed")
    return json.loads(response.stdout)


def right_pane(binary: str, workspace: str) -> tuple[str, dict | None]:
    """Resolve layout order from the exact workspace, independent of focus and pane list order."""
    tree = cmux_json(binary, workspace, "tree")
    target, = (item for window in tree["windows"] for item in window["workspaces"]
               if workspace.lower() in (item["id"].lower(), item["ref"]))
    layout = target["layout"]
    panes = {pane["id"]: pane for pane in target["panes"]}
    if "pane" in layout:
        left = layout["pane"]["id"]
        if set(panes) == {left}:
            return left, None
    elif layout["direction"] == "horizontal":
        first, second = layout["children"]
        left, right = first["pane"]["id"], second["pane"]["id"]
        if left != right and set(panes) == {left, right}:
            return left, panes[right]
    raise ValueError("expected the manager alone or a single right split")


def role_surface(binary: str, workspace: str, requested: str | None) -> tuple[str, str]:
    # Serialize only layout discovery and creation across launches from this installation.
    # Two concurrent first roles must not both decide to split the manager.
    import fcntl

    with open(__file__, "rb") as observer:
        fcntl.flock(observer, fcntl.LOCK_EX)
        left, right = right_pane(binary, workspace)
        if requested is not None:
            if right and SURFACE_PATTERN.fullmatch(requested):
                for tab in right["surfaces"]:
                    if tab["type"] == "terminal" and requested.lower() in (tab["id"].lower(), tab["ref"]):
                        return right["id"], requested
            raise ValueError("role tab is not in the right pane")

        if right is None:
            command = ("new-pane", "--direction", "right")
        else:
            command = ("new-surface", "--pane", right["id"])
        created = cmux_json(binary, workspace, *command, "--type", "terminal", "--focus", "false")
        pane, surface = created["pane_id"], created["surface_ref"]
        if (workspace.lower() not in (created["workspace_id"].lower(), created["workspace_ref"])
                or created["type"] != "terminal" or not SURFACE_PATTERN.fullmatch(surface)
                or not re.fullmatch(UUID_PATTERN, pane) or pane == left or (right and pane != right["id"])):
            raise ValueError("unexpected terminal destination")
        return pane, surface


def invocation_uuid(value: str) -> str:
    if not isinstance(value, str) or not re.fullmatch(r"[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}", value):
        raise ValueError("expected a canonical UUID")
    return value


def absolute_state_root(value: str) -> Path:
    root = Path(value)
    if not root.is_absolute():
        raise argparse.ArgumentTypeError("--global-state requires an absolute path")
    return root


class LaunchScope(argparse.Action):
    """Prevent a later argument from overriding an approved leading option."""

    def __call__(self, parser, namespace, values, option_string=None):
        if getattr(namespace, self.dest, None) is not None:
            raise argparse.ArgumentError(self, "launch scope cannot be specified twice")
        setattr(namespace, self.dest, values)


def launch(args: argparse.Namespace, binary: str) -> int:
    if not WORKSPACE_ID_PATTERN.fullmatch(args.workspace):
        return result(False, reason="invalid-workspace")
    runner = Path(__file__).with_name("cmux_role_runner.py").resolve()
    if not runner.is_file():
        return result(False, reason="role-runner-missing", workspace=args.workspace)
    invocation_id = getattr(args, "invocation_id", None)
    required_flags = {"--project", "--role", "--prompt-file", "--result-file", "--completion-file"}
    if invocation_id is not None:
        try:
            invocation_uuid(invocation_id)
        except ValueError:
            return result(False, reason="invalid-invocation-id", workspace=args.workspace)
        required_flags.add("--invocation-id")
    if args.resume_session is not None:
        required_flags.add("--resume-session")
    global_state = getattr(args, "global_state", None)
    if global_state is not None:
        if not Path(global_state).is_absolute():
            return result(False, reason="invalid-global-state", workspace=args.workspace)
        required_flags.add("--global-state")
    session_profile = getattr(args, "session_profile", None)
    resume_from = getattr(args, "resume_from", None)
    if session_profile is not None:
        required_flags.add("--session-profile")
    if resume_from is not None:
        required_flags.add("--resume-from")
    session_effort = getattr(args, "session_effort", None)
    if session_effort is not None:
        required_flags.add("--session-effort")
    # A standalone observer may be paired with an older runner.
    try:
        with runner.open("rb") as stream:
            paired = stream.read(512).splitlines()[1:2] == [b"# TRIP launch protocol 0.19.0"]
    except OSError:
        paired = False
    if not paired:
        try:
            help_text = subprocess.run(
                [os.environ.get("PYTHON", "python3"), str(runner), "--help"],
                capture_output=True, text=True, timeout=5, check=True,
            ).stdout
        except (OSError, ValueError, subprocess.SubprocessError):
            return result(False, reason="role-runner-incompatible", workspace=args.workspace)
        if not required_flags.issubset(help_text.split()):
            return result(False, reason="role-runner-incompatible", workspace=args.workspace)
    try:
        pane, surface = role_surface(binary, args.workspace, args.surface)
    except (ImportError, OSError, subprocess.TimeoutExpired, ValueError, KeyError, TypeError, AttributeError):
        return result(False, reason="role-tab-unavailable", workspace=args.workspace,
                      surface=args.surface, delivery="not-started")
    # Match the manager's direct runner order. Quote only for the pane transport.
    command_args = [os.environ.get("PYTHON", "python3"), str(runner), "--project", str(args.project.resolve())]
    if global_state is not None:
        command_args.extend(("--global-state", str(global_state)))
    command_args.extend(("--role", args.role))
    if session_profile is not None:
        command_args.extend(("--session-profile", session_profile))
    if session_effort is not None:
        command_args.extend(("--session-effort", session_effort))
    if invocation_id is not None:
        command_args.extend(("--invocation-id", invocation_id))
    command_args.extend(("--prompt-file", str(args.prompt_file.absolute()),
                         "--result-file", str(args.result_file.absolute()),
                         "--completion-file", str(args.completion_file.absolute())))
    if args.resume_session is not None:
        command_args.extend(("--resume-session", args.resume_session))
    if resume_from is not None:
        command_args.extend(("--resume-from", str(resume_from.absolute())))
    command_line = shlex.join(command_args)
    for command in (
        ("rename-tab", "--workspace", args.workspace, "--surface", surface, f"TRIP {args.role.replace('_', ' ').title()}"),
        ("send", "--workspace", args.workspace, "--surface", surface, command_line),
        ("send-key", "--workspace", args.workspace, "--surface", surface, "Enter"),
    ):
        try:
            completed = cmux_command(binary, *command, workspace=args.workspace)
        except (OSError, subprocess.TimeoutExpired):
            return result(False, reason="role-pane-launch-failed", workspace=args.workspace, surface=surface)
        if completed.returncode != 0:
            return result(False, reason="role-pane-launch-failed", workspace=args.workspace, surface=surface)
    return result(True, projection="ordinary-role-console", invocation_id=invocation_id,
                  workspace=args.workspace, pane=pane, surface=surface)


def notify_completion(completion_file: Path, workspace: str, *, mode: str = "auto") -> dict:
    """Attempt one local notice after an authoritative receipt is saved."""
    if not WORKSPACE_ID_PATTERN.fullmatch(workspace):
        return {"active": False, "reason": "invalid-workspace"}
    try:
        receipt = json.loads(completion_file.read_text())
        if not isinstance(receipt, dict) or receipt.get("status") not in ("completed", "failed") or not receipt.get("ended_at"):
            return {"active": False, "reason": "completion-receipt-invalid"}
        role = receipt.get("role")
        if role not in ("explorer", "plan_reviewer", "implementer", "code_reviewer", "final_verifier"):
            return {"active": False, "reason": "completion-role-invalid"}
        exit_code = receipt.get("exit_code")
        if type(exit_code) is not int or (receipt["status"] == "completed") != (exit_code == 0):
            return {"active": False, "reason": "completion-status-invalid"}
        notice_path = completion_file.with_name(completion_file.name + ".notice.json")
        # A crash or ambiguous delivery leaves the claim in place. Never resend it.
        try:
            with notice_path.open("x", encoding="utf-8") as stream:
                json.dump({"active": False, "reason": "delivery-unknown", "workspace": workspace}, stream)
                stream.write("\n")
        except FileExistsError:
            return {"active": False, "reason": "notice-already-attempted"}
        binary, reason = available(mode)
        report = {"active": False, "reason": reason, "workspace": workspace}
        if binary:
            try:
                sent = cmux_command(binary, "notify", "--workspace", workspace,
                                    "--title", f"TRIP {role.replace('_', ' ')} {receipt['status']}",
                                    "--body", f"Role receipt saved: {completion_file.name}. Manager verification is still required.",
                                    workspace=workspace)
                report = {"active": sent.returncode == 0, "workspace": workspace,
                          "reason": "notification-submitted" if sent.returncode == 0 else "notification-unavailable"}
            except (OSError, subprocess.TimeoutExpired):
                report["reason"] = "delivery-unknown"
        with tempfile.NamedTemporaryFile("w", encoding="utf-8", dir=notice_path.parent, delete=False) as stream:
            json.dump(report, stream, sort_keys=True)
            stream.write("\n")
            temporary = Path(stream.name)
        temporary.replace(notice_path)
        return report
    except (OSError, ValueError, TypeError):
        return {"active": False, "reason": "notification-unavailable"}


def start(args: argparse.Namespace, binary: str) -> int:
    workspace = args.workspace
    operation_mode = "explicit-workspace" if workspace else None
    if not workspace and not args.new_workspace:
        workspace = os.environ.get("CMUX_WORKSPACE_ID")
        operation_mode = "cmux-environment" if workspace else None
    if workspace and parse_workspace(workspace) != workspace:
        return result(False, reason="invalid-workspace")
    if not workspace and not args.new_workspace:
        return result(False, reason="workspace-required")
    created = False
    if not workspace:
        command = cmux_command(
            binary,
            "new-workspace",
            "--name",
            f"TRIP {args.context}",
            "--description",
            "Manager plus passive role consoles; workflow state remains repository-owned",
            "--cwd",
            str(args.project.resolve()),
            "--focus",
            "false",
        )
        workspace = parse_workspace(command.stdout)
        if command.returncode != 0 or not workspace:
            return result(False, reason="workspace-create-failed")
        created = True
        operation_mode = "dedicated-workspace"
    target = workspace_arguments(workspace)
    commands = [
        ("set-status", "trip-phase", "starting", *target, "--icon", "hammer"),
        ("set-progress", "0.0", "--label", "Starting workflow", *target),
        ("log", "--level", "info", "--source", "manager", *target, "workflow started"),
    ]
    for command in commands:
        try:
            completed = cmux_command(binary, *command, workspace=workspace)
        except (OSError, subprocess.TimeoutExpired):
            return result(False, reason="cmux-command-failed", workspace=workspace)
        if completed.returncode != 0:
            return result(False, reason="cmux-command-failed", workspace=workspace)
    return result(
        True,
        created=created,
        operation_mode=operation_mode,
        projection="role-console-panes",
        workspace=workspace,
    )


def emit(args: argparse.Namespace, binary: str) -> int:
    source = compact(args.source, MAX_SOURCE)
    message = compact(args.message, MAX_MESSAGE)
    target = workspace_arguments(args.workspace)
    commands: list[tuple[str, ...]] = [
        ("log", "--level", CMUX_LEVEL[args.level], "--source", source, *target, f"{args.event}: {message}"),
    ]
    if args.phase:
        commands.append(("set-status", "trip-phase", compact(args.phase, 80), *target, "--icon", "hammer"))
    if args.progress is not None:
        commands.append(("set-progress", str(args.progress), "--label", compact(args.phase or args.event, 80), *target))
    for command in commands:
        try:
            completed = cmux_command(binary, *command)
        except (OSError, subprocess.TimeoutExpired):
            return result(False, reason="cmux-command-failed")
        if completed.returncode != 0:
            return result(False, reason="cmux-command-failed")
    return result(True, workspace=args.workspace)


def finish(args: argparse.Namespace, binary: str) -> int:
    target = workspace_arguments(args.workspace)
    for command in (
        ("set-status", "trip-phase", args.outcome, *target, "--icon", "checkmark"),
        ("set-progress", "1.0", "--label", args.outcome, *target),
        ("log", "--level", "info", "--source", "manager", *target, f"workflow {args.outcome}"),
    ):
        try:
            completed = cmux_command(binary, *command)
        except (OSError, subprocess.TimeoutExpired):
            return result(False, reason="cmux-command-failed")
        if completed.returncode != 0:
            return result(False, reason="cmux-command-failed")
    return result(True, workspace=args.workspace)


def main() -> int:
    parser = argparse.ArgumentParser(allow_abbrev=False)
    parser.add_argument("--mode", choices=("auto", "on", "off"), default="auto")
    subparsers = parser.add_subparsers(dest="action", required=True)
    subparsers.add_parser("probe", help="Read-only connectivity diagnostics; never creates workspaces or launches roles")

    start_parser = subparsers.add_parser("start")
    start_parser.add_argument("--context", required=True)
    start_parser.add_argument("--project", required=True, type=Path)
    start_parser.add_argument("--ledger", type=Path)
    start_target = start_parser.add_mutually_exclusive_group()
    start_target.add_argument("--workspace")
    start_target.add_argument("--new-workspace", action="store_true")

    emit_parser = subparsers.add_parser("emit")
    emit_parser.add_argument("--workspace")
    emit_parser.add_argument("--source", required=True)
    emit_parser.add_argument("--event", required=True)
    emit_parser.add_argument("--message", required=True)
    emit_parser.add_argument("--phase")
    emit_parser.add_argument("--progress", type=float)
    emit_parser.add_argument("--level", choices=("debug", "info", "warn", "error"), default="info")

    finish_parser = subparsers.add_parser("finish")
    finish_parser.add_argument("--workspace")
    finish_parser.add_argument("--outcome", choices=("complete", "incomplete", "failed"), required=True)

    launch_parser = subparsers.add_parser("launch", allow_abbrev=False)
    launch_parser.add_argument("--workspace", action=LaunchScope, required=True)
    launch_parser.add_argument("--surface", action=LaunchScope)
    launch_parser.add_argument("--role", action=LaunchScope, required=True,
                               choices=("explorer", "plan_reviewer", "implementer", "code_reviewer", "final_verifier"))
    launch_parser.add_argument("--project", action=LaunchScope, required=True, type=Path)
    launch_parser.add_argument("--global-state", action=LaunchScope, type=absolute_state_root)
    launch_parser.add_argument("--session-profile", action=LaunchScope, help="Explicit profile ID for this role")
    launch_parser.add_argument("--session-effort", action=LaunchScope)
    launch_parser.add_argument("--prompt-file", action=LaunchScope, required=True, type=Path)
    launch_parser.add_argument("--result-file", action=LaunchScope, required=True, type=Path)
    launch_parser.add_argument("--completion-file", action=LaunchScope, required=True, type=Path)
    launch_parser.add_argument("--invocation-id", action=LaunchScope, type=invocation_uuid)
    launch_parser.add_argument("--resume-session", action=LaunchScope)
    launch_parser.add_argument("--resume-from", action=LaunchScope, type=Path, help="Prior completion receipt for a retained override")

    args = parser.parse_args()
    if args.action == "launch" and not WORKSPACE_ID_PATTERN.fullmatch(args.workspace):
        return result(False, reason="invalid-workspace")
    if getattr(args, "context", None) and not CONTEXT_PATTERN.fullmatch(args.context):
        return result(False, reason="invalid-context")
    if getattr(args, "progress", None) is not None and not 0.0 <= args.progress <= 1.0:
        return result(False, reason="invalid-progress")
    diagnostics: dict = {}
    binary, reason = available(args.mode, diagnostics)
    if args.action == "probe":
        return result(binary is not None, reason=reason, diagnostics=diagnostics)
    if binary is None:
        return result(False, reason=reason, diagnostics=diagnostics)
    if args.action == "start":
        return start(args, binary)
    if args.action == "launch":
        return launch(args, binary)
    if args.action == "emit":
        return emit(args, binary)
    return finish(args, binary)


if __name__ == "__main__":
    raise SystemExit(main())
