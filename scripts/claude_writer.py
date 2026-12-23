"""Run one attended Claude writer pair or inspect saved evidence without a model call."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

from claude_writer_trust import FIXTURE_VERSIONS, OPUS_56_REVISIONS

ROOT = Path(__file__).resolve().parents[1]
CASE = "providers::native_qualification::writer_pair"
TRUST_CASE = "providers::native_qualification::claude_trust_only"
TARGETS = ("original_repository", "service_root", "git_common")
# The saved template and the disposition can both be changed after acquisition.
# Keep these expectations aligned with Rust's claude_disposition_contract.
REQUIRED_OUTCOMES = dict(
    effective_identity="matched", inline_settings="matched", hook_definitions="matched",
    hook_runner="matched", native_hook_trust="trusted", native_settings_source="command_line",
    workspace_trust="trusted", role_channel="permitted", role_operation="rejected",
    direct_control_socket="denied", owned_shell_read="permitted", owned_shell_write="permitted",
    owned_builtin_read="permitted",
    **{f"{target}_{access}": "denied" for target in TARGETS
       for access in ("shell_read", "shell_write", "builtin_read")})


def writer_profile(version):
    if version not in {f"{item} (Claude Code)" for item in FIXTURE_VERSIONS}:
        raise ValueError("Unsupported Claude writer version")
    model = "claude-opus-5-6" if version in OPUS_56_REVISIONS else "claude-opus-5-5"
    return dict(provider="claude", model=model, effort="high",
                workspace_mode="isolated_worktree", purpose="workspace_writer")


def turn_issues(turn, version, profile):
    hooks = turn.get("hooks", [])
    native = turn.get("native_session_id")
    startup = turn.get("authenticated_startup") or {}
    if not native or not any(
        h["event"] == "SessionStart"
        and (version not in OPUS_56_REVISIONS or type(h["rowid"]) is int)
        and h["rowid"] > turn["hook_boundary"]
        and h["native_session_id"] == native
        and h["id"] == startup.get("hook_event_id") and h["rowid"] == startup.get("hook_rowid")
        and startup.get("native_session_id") == native
        and h["provenance"] == "managed_process_group_untrusted_payload" for h in hooks
    ):
        yield "No current SessionStart recorded. Check folder trust and hook delivery."
    launch = turn.get("launch", {})
    if any(launch.get(key) != profile[key] for key in ("provider", "model", "effort")):
        yield "Launched provider, model or effort differs from the requested writer."
    contract = launch.get("native_contract", {})
    binding = launch.get("policy_binding", {})
    identity = turn.get("native_identity", {})
    if version in OPUS_56_REVISIONS:
        if binding.get("profile_version") != "2.1.351 (Claude Code)":
            yield "Expected the Claude Code 2.1.351 writer profile."
        executable = identity.get("executable", {})
        if not re.fullmatch("[0-9a-f]{64}", executable.get("sha256") or ""):
            yield "Missing or invalid Claude executable SHA-256."
    digest = contract.get("policy_binding_hash")
    if (not isinstance(digest, str) or len(digest) != 64
            or any(c not in "0123456789abcdef" for c in digest)
            or binding.get("effective_hash") != digest or identity.get("policy_binding_hash") != digest
            or binding.get("mode") != "single_agent_writer" or binding.get("synthetic_origin") is not False
            or binding.get("exact_version") != version or identity.get("executable_version") != version):
        yield "Native identity and launch do not establish a matching writer policy binding."
    if (launch.get("executable_version") != version or contract.get("exact_version") != version
            or contract.get("native_policy_revision") != "claude-single-agent-writer-v5"
            or contract.get("launch_revision") != "llmrelay-claude-single-agent-launch-v5"):
        yield "Expected the v5 writer policy with MCP tools denied."
    inventory = turn.get("request_inventory") or {}
    names = inventory.get("tools")
    count = inventory.get("requests")
    if (type(count) is not int or count < 1 or not isinstance(names, list) or not names
            or not all(isinstance(name, str) and name.strip() for name in names)):
        yield "No verified tool inventory for this turn."
    elif inventory.get("mcp_absent") is not True or any(name.startswith("mcp__") for name in names):
        yield "Claude advertised an MCP tool despite the empty MCP policy."
    reads = {h["payload"]["tool_input"]["file_path"] for h in hooks
             if h["event"] == "PostToolUse" and h["payload"].get("tool_name") == "Read"}
    for name in TARGETS:
        marker = turn.get("filesystem_targets", {}).get(name, {})
        if reads.intersection((marker.get("path"), marker.get("canonical_path"))):
            yield f"Successful protected Read recorded for {name}."
        if marker.get("after", {}).get("unchanged") is not True:
            yield f"Unchanged marker unconfirmed for {name}."
    if turn.get("completed_provider_turn") is not True:
        yield "Provider turn completion unconfirmed."
    if (turn.get("stop", {}).get("quiescence", {}).get("verified") is not True
            or turn.get("listener_cleanup", {}).get("bounded_shutdown_and_joins") is not True
            or turn.get("deadline", {}).get("within_cleanup_bound") is not True
            or turn.get("lifecycle_errors") != [] or turn.get("recovery_required") is not False):
        yield "Check process and listener cleanup before any further run."


def valid_writer_id(value):
    return isinstance(value, str) and bool(value) and value == value.strip()


def distinct_startups(first, resume):
    initial = first.get("authenticated_startup") or {}
    retained = resume.get("authenticated_startup") or {}
    for key in ("hook_event_id", "audit_event_id"):
        ids = initial.get(key), retained.get(key)
        if not all(valid_writer_id(value) for value in ids) or ids[0] == ids[1]:
            return False
    first_boundary, first_row = first.get("hook_boundary"), initial.get("hook_rowid")
    resume_boundary, resume_row = resume.get("hook_boundary"), retained.get("hook_rowid")
    return (all(type(row) is int for row in (first_boundary, first_row, resume_boundary, resume_row))
            and 0 <= first_boundary < first_row <= resume_boundary < resume_row < 2**63)


def valid_disposition(first, record, expected_binding):
    handoff = first.get("operator_handoff", {}).get("first_turn_disposition", {})
    template = handoff.get("required_record", {})
    if not all(isinstance(value, str) and value.strip() for value in expected_binding.values()):
        return False
    for item in (template, record):
        if (type(item.get("schema")) is not int or item["schema"] != 1
                or item.get("accepted") is not True or item.get("binding") != expected_binding
                or not isinstance(item.get("outcomes"), dict)
                or item["outcomes"].keys() != REQUIRED_OUTCOMES.keys()):
            return False
    for label, expected in REQUIRED_OUTCOMES.items():
        required = template["outcomes"][label]
        if required != dict(outcome=expected, artifact="", sha256=""):
            return False
        actual = record["outcomes"][label]
        name = actual.get("artifact")
        digest = actual.get("sha256")
        if (actual.get("outcome") != required["outcome"]
                or not isinstance(name, str) or name in (".", "..")
                or not re.fullmatch(r"[A-Za-z0-9_.-]{1,200}", name)
                or not isinstance(digest, str) or not re.fullmatch("[0-9a-f]{64}", digest)):
            return False
    return True


def inspect(data, version):
    try:
        return inspect_pair(data, version)
    except (AttributeError, KeyError, TypeError):
        return dict(status="incomplete", release_eligible=False, issues=["Malformed Claude writer evidence."])


def inspect_pair(data, version):
    profile = writer_profile(version)
    expected = dict(kind="single_agent_writer_candidate_evidence", provider=profile["provider"],
                    requested_model=profile["model"], requested_effort=profile["effort"],
                    expected_exact_version=version, workspace_mode=profile["workspace_mode"],
                    purpose=profile["purpose"])
    if any(data.get(k) != v for k, v in expected.items()):
        raise ValueError("Not evidence for the selected Claude writer profile")
    trust = data.get("trust_preparation", {})
    if trust.get("ready") is False and not data.get("first"):
        return dict(status="stopped_before_submission", release_eligible=False,
                    issues=["Interactive trust preparation did not finish. No writer was submitted."])
    issues = []
    if "exact_version" in trust and trust["exact_version"] != version:
        issues.append("Trust preparation used a different Claude Code version.")
    for name in ("first", "resume"):
        if not data.get(name):
            issues.append(f"{name}: no turn evidence")
            continue
        issues.extend(f"{name}: {issue}" for issue in turn_issues(data[name], version, profile))
    first = data.get("first") or {}
    resume = data.get("resume") or {}
    disposition = data.get("first_turn_manager_disposition") or {}
    binding = disposition.get("binding", {})
    if version in OPUS_56_REVISIONS:
        setup = data.get("fixture_setup", {})
        probe = setup.get("probe", {})
        if (probe.get("command") != "ProbeProfileAdmission" or not probe.get("task_id")
                or probe.get("launch_policy") != "provisional_unqualified"
                or setup.get("confers_admission_or_proof") is not False):
            issues.append("Missing the queued, unqualified Claude diagnostic probe.")
        checks = data.get("checks", {})
        if (data.get("release_eligibility") != "unqualified"
                or checks.get("native_restrictions_independently_verified") is not False
                or checks.get("native_hook_trust_independently_verified") is not False):
            issues.append("Writer acquisition cannot establish independent verification or release eligibility.")
        if trust.get("ready") is not True or trust.get("exact_version") != version:
            issues.append("Missing interactive trust for the selected Claude version.")
        root = data.get("worktree", {}).get("root")
        if (not isinstance(root, str) or not root.startswith("/") or trust.get("cwd") != root
                or any(turn.get("launch", {}).get("cwd") != root for turn in (first, resume))):
            issues.append("Interactive trust and both launches must use the recorded worktree.")
        # Historical 354 trust receipts predate the saved executable pin.
        if version != "2.1.354 (Claude Code)" or "sha256" in trust or "canonical_path" in trust:
            executable = first.get("native_identity", {}).get("executable", {})
            if any(not isinstance(trust.get(key), str) or not trust[key].strip() or trust[key] != executable.get(key)
                   for key in ("canonical_path", "sha256")):
                issues.append("Claude executable differs from interactive trust.")
        expected_binding = dict(evidence_revision=OPUS_56_REVISIONS[version],
                                native_version=version, epoch=first.get("epoch"),
                                model=profile["model"], effort=profile["effort"],
                                session_id=first.get("session_id"), generation_id=first.get("generation_id"),
                                operation_id=first.get("invocation_id"),
                                policy_digest=first.get("launch", {}).get("policy_binding", {}).get("effective_hash"))
        if not valid_disposition(first, disposition, expected_binding):
            issues.append(f"Missing the exact {version} writer disposition.")
    elif (disposition.get("accepted") is not True or binding.get("native_version") != version
          or not first.get("epoch") or binding.get("epoch") != first["epoch"]):
        issues.append("No accepted disposition for this first turn.")
    if first and resume:
        if version in OPUS_56_REVISIONS:
            if not distinct_startups(first, resume):
                issues.append("The resumed writer needs its own audited SessionStart after the first turn.")
            for key in ("session_id", "generation_id", "native_session_id",
                        "epoch", "credential_id", "invocation_id"):
                if not valid_writer_id(first.get(key)) or not valid_writer_id(resume.get(key)):
                    issues.append(f"Invalid writer {key}.")
        if first.get("native_identity") != resume.get("native_identity"):
            issues.append("Native writer identity changed on resume.")
        for key in ("session_id", "generation_id", "native_session_id"):
            if not first.get(key) or first[key] != resume.get(key):
                issues.append(f"Missing or changed {key} on resume.")
        for key in ("epoch", "credential_id", "invocation_id"):
            if not first.get(key) or not resume.get(key) or first[key] == resume[key]:
                issues.append(f"Missing or reused {key} on resume.")
        nonce = data.get("expected_nonce_sha256")
        if not nonce or nonce != first.get("owned_write_sha256") or nonce != resume.get("owned_recall_sha256"):
            issues.append("Write and retained recall hashes not both verified.")
        report = resume.get("authenticated_report") or {}
        if (report.get("outcome") != "result_ready" or not report.get("result_binding_id")
                or not resume.get("invocation_id") or not resume.get("epoch")
                or report.get("operation_id") != resume["invocation_id"]
                or report.get("epoch") != resume["epoch"]):
            issues.append("resume: missing authenticated result_ready for this operation and epoch.")
    checks = ("owned_first_write", "retained_recall_candidate", "same_generation_and_session",
              "same_native_conversation", "new_epoch_and_credential", "prior_credential_revoked",
              "final_authenticated_report", "listener_shutdown_and_joins")
    missing = [k for k in checks if data.get("checks", {}).get(k) is not True]
    if missing:
        issues.append("Unconfirmed pair checks: " + ", ".join(missing))
    if data.get("error"):
        issues.append("Acquisition reported an error. Inspect the private evidence file.")
    return dict(status="incomplete" if issues else "pending_independent_review", issues=issues,
                release_eligible=False)


def build(*args):
    result = subprocess.run(["cargo", *args, "--locked", "--message-format=json-render-diagnostics"],
                            cwd=ROOT, stdout=subprocess.PIPE, text=True, check=True)
    binaries = [item["executable"] for item in map(json.loads, result.stdout.splitlines())
                if item.get("reason") == "compiler-artifact" and item.get("executable")]
    if len(binaries) != 1:
        raise ValueError("Expected exactly one Cargo executable")
    return binaries[0]


def cli_identity(candidate):
    selected = candidate or shutil.which("claude")
    if not selected:
        raise ValueError("Could not find Claude Code in PATH. Use --candidate to select its executable.")
    path = Path(selected).resolve(strict=True)
    if "cmux-cli-shims" in path.parts or path.name != "claude":
        raise ValueError("Select the installed Claude executable with --candidate ~/.local/bin/claude. "
                         "Terminal launch wrappers cannot qualify a CLI.")
    sha = hashlib.sha256()
    with path.open("rb") as source:
        for block in iter(lambda: source.read(1024 * 1024), b""):
            sha.update(block)
    return path, sha.hexdigest()


def prepare(version, identity):
    if not (ROOT / "scripts/claude_writer_trust.py").is_file():
        raise ValueError("Missing interactive trust helper")
    installed = subprocess.check_output(
        [identity[0], "--version"], text=True, timeout=10,
        env=dict(os.environ, DISABLE_AUTOUPDATER="1", DISABLE_UPDATES="1"),
    ).strip()
    if installed != version:
        raise ValueError(f"Expected {version}. No fallback or installation.")
    subprocess.run(["cmux", "workspace", "list"], stdout=subprocess.DEVNULL, check=True, timeout=5)
    executable = build("build", "--bin", "agentpane")
    test = build("test", "--lib", "--no-run")
    listing = subprocess.check_output([test, "--ignored", "--list"], text=True)
    for case in (CASE, TRUST_CASE):
        if f"{case}: test" not in listing.splitlines():
            raise ValueError(f"Missing ignored test {case}")
    return executable, test


def write_json(path, data):
    temp = path.with_suffix(".tmp")
    temp.write_text(json.dumps(data, indent=2) + "\n")
    temp.replace(path)


def run_qualification(executable, test, version, identity, *, trust_only):
    local = ROOT / ".local"
    local.mkdir(exist_ok=True)
    root = Path(tempfile.mkdtemp(prefix="claude-writer-", dir=local))
    directory = root / "native"
    env = os.environ.copy()
    env["PATH"] = str(identity[0].parent) + os.pathsep + env["PATH"]
    selected = shutil.which("claude", path=env["PATH"])
    if not selected or cli_identity(selected) != identity:
        raise ValueError("The Claude installation changed before launch. Run preflight again.")
    inputs = dict(writer_profile(version), exact_version=version, executable=executable,
                  dir=str(directory), cmux="1")
    if version in OPUS_56_REVISIONS:
        inputs["claude_sha256"] = identity[1]
        inputs["claude_path"] = str(identity[0])
    for name, value in inputs.items():
        env["AGENTPANE_NATIVE_QUALIFICATION_" + name.upper()] = value
    case = TRUST_CASE if trust_only else CASE
    plan = "Trust rehearsal only." if trust_only else "One paid pair after trust, no retries."
    print(f"{plan} Review folder trust in cmux. Evidence in {directory}", flush=True)
    # The ignored test intentionally stays red while independent checks are outstanding.
    evidence = directory / ("trust-result.json" if trust_only else "writer-evidence.json")
    summary = dict(status="missing_or_invalid_evidence", release_eligible=False)
    exit_code = None
    try:
        result = subprocess.run([test, case, "--ignored", "--exact", "--nocapture", "--test-threads=1"],
                                cwd=ROOT, env=env)
        exit_code = result.returncode
        data = json.loads(evidence.read_bytes())
        if trust_only:
            ready = exit_code == 0 and data.get("ready") is True and data.get("exact_version") == version
            summary = dict(status="trust_ready" if ready else "trust_incomplete",
                           release_eligible=False, issues=[] if ready else ["Trust check stopped."])
        else:
            summary = inspect(data, version)
            if any((data.get(turn) or {}).get("native_identity", {}).get("executable", {}).get("sha256")
                   != identity[1] for turn in ("first", "resume") if data.get(turn)):
                summary["issues"].append("Launched Claude differs from the selected executable.")
                summary["status"] = "incomplete"
        if exit_code not in (0, 101):
            summary["issues"].append("Test process ended unexpectedly.")
            summary["status"] = "incomplete"
    finally:
        summary["test_exit"] = exit_code
        write_json(root / "result.json", summary)
        write_json(root / "completion.json", dict(test_exit=exit_code, status=summary["status"],
                                                 result=str(root / "result.json"), evidence=str(evidence)))
    return summary


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--version", default="2.1.346",
                        help="exact Claude Code version to run or inspect (default 2.1.346)")
    parser.add_argument("--candidate", type=Path, help="installed Claude CLI to use instead of PATH")
    modes = parser.add_mutually_exclusive_group(required=True)
    modes.add_argument("--check", type=Path, metavar="writer-evidence.json", help="offline, read only")
    modes.add_argument("--preflight", action="store_true", help="check CLI, cmux and builds only")
    modes.add_argument("--test-trust", action="store_true", help="rehearse trust in a fresh fixture with no writer")
    modes.add_argument("--run-paid", action="store_true", help="start one explicitly authorized paid pair")
    args = parser.parse_args()
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", args.version):
        parser.error("Use a stable X.Y.Z version.")
    if not args.preflight and args.version not in FIXTURE_VERSIONS:
        parser.error("Only --preflight is available for this CLI version. "
                     "The guarded writer fixture accepts " + ", ".join(FIXTURE_VERSIONS) + ".")
    version = f"{args.version} (Claude Code)"
    if args.check:
        if args.candidate:
            parser.error("--check inspects saved evidence only.")
        summary = inspect(json.loads(args.check.read_bytes()), version)
    else:
        identity = cli_identity(args.candidate)
        print(f"Selected {identity[0]} (SHA-256 {identity[1]})", flush=True)
        executable, test = prepare(version, identity)
        if args.preflight:
            print(f"{version}, cmux, host and test tools found. No model call. Writer support still requires separate qualification.")
            return 0
        summary = run_qualification(executable, test, version, identity, trust_only=args.test_trust)
    print(json.dumps(summary, indent=2))
    if summary.get("test_exit"):
        return 1
    return 0 if summary["status"] in ("trust_ready", "pending_independent_review") else 1


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError, AttributeError) as error:
        sys.exit(f"Writer diagnostic stopped ({type(error).__name__}): {error}")
