"""Compare two trusted Codex CLI builds without installing them or requesting model turns."""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
# The stdio bridge opts into experimental fields, including dynamic tools.
SCHEMAS = """
v1/InitializeParams v1/InitializeResponse
v2/ThreadStartParams v2/ThreadStartResponse v2/ThreadStartedNotification
v2/ThreadResumeParams v2/ThreadResumeResponse v2/ThreadReadParams v2/ThreadReadResponse
v2/ThreadStatusChangedNotification v2/TurnStartParams v2/TurnStartResponse
v2/TurnStartedNotification v2/TurnCompletedNotification v2/TurnInterruptParams
v2/ItemStartedNotification v2/ItemCompletedNotification v2/FileChangePatchUpdatedNotification
v2/CommandExecParams v2/CommandExecResponse v2/ErrorNotification
v2/ConfigWarningNotification v2/ModelVerificationNotification
v2/RemoteControlStatusChangedNotification v2/ModelSafetyBufferingUpdatedNotification
v2/ThreadNameUpdatedNotification v2/ThreadPredictionUpdatedNotification
v2/TurnModerationMetadataNotification
DynamicToolCallParams DynamicToolCallResponse CommandExecutionRequestApprovalParams
FileChangeRequestApprovalParams PermissionsRequestApprovalParams
""".split()


def schemas(binary, directory, expected):
    directory.mkdir()
    (directory / 'tmp').mkdir()
    env = {"PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "HOME": str(directory),
           "CODEX_HOME": str(directory), "TMPDIR": str(directory / "tmp")}

    def cli(*args):
        return subprocess.check_output([binary, *args], env=env, cwd=directory,
                                       text=True, timeout=45).strip()

    version = cli("--version")
    if version != "codex-cli " + expected:
        raise SystemExit(f"Unexpected version for {binary}. Expected codex-cli {expected}.")
    print(f"{directory.name}: {version}", flush=True)
    output = directory / "schemas"
    cli("app-server", "generate-json-schema", "--experimental", "--out", str(output))
    result = {}
    for name in SCHEMAS:
        file = output / (name + ".json")
        if not file.is_file():
            raise SystemExit(f"Missing {name} in {version}. Review the protocol before continuing.")
        # Compare complete definitions, including referenced types in each standalone file.
        result[name] = json.loads(file.read_text())
    return result


def changed_fields(before, after, path=""):
    """Show where review is needed without printing schema payloads."""
    if isinstance(before, dict) and isinstance(after, dict):
        for key in sorted(before.keys() | after.keys()):
            child = path + "/" + key.replace("~", "~0").replace("/", "~1")
            if key not in before or key not in after:
                yield child
            else:
                yield from changed_fields(before[key], after[key], child)
    elif isinstance(before, list) and isinstance(after, list) and len(before) == len(after):
        for index, (old, new) in enumerate(zip(before, after)):
            yield from changed_fields(old, new, f"{path}/{index}")
    elif type(before) is not type(after) or before != after:
        yield path


def run_tests(name, env, *options):
    result = subprocess.run(
        ["cargo", "test", "--locked", "--lib", "providers::codex::structured_writer::tests::" + name,
         "--", *options], env=env, cwd=ROOT, stdout=subprocess.PIPE, text=True,
    )
    print(result.stdout, end="", flush=True)
    if result.returncode or not re.search(r"test result: ok\. [1-9]\d* passed", result.stdout):
        raise SystemExit("Required test did not pass. Check the build and test selection.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", type=Path, required=True, help="Reviewed structured writer CLI")
    parser.add_argument("--candidate", type=Path, required=True, help="Uninstalled candidate CLI")
    parser.add_argument("--version", required=True, help="Expected candidate version, e.g. 0.178.0")
    args = parser.parse_args()
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", args.version):
        parser.error("Use a stable X.Y.Z version.")
    pack = json.loads((ROOT / "resources/provider-compatibility/single-agent-codex.json").read_text())
    reviewed = [row["exact_version"].removeprefix("codex-cli ") for row in pack["selectors"]
                if any(c["contract_id"] == "codex-structured-single-agent-writer" for c in row["contracts"])]
    if len(reviewed) != 1:
        parser.error("Expected one reviewed structured writer baseline.")
    candidate = args.candidate.resolve(strict=True)
    scratch = ROOT / ".local"
    scratch.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=scratch) as temp:
        before = schemas(args.baseline.resolve(strict=True), Path(temp) / "baseline", reviewed[0])
        after = schemas(candidate, Path(temp) / "candidate", args.version)
    changes = {key: list(changed_fields(before[key], after[key])) for key in before}
    changed = [key for key in changes if changes[key]]
    print("Changed bridge schemas:", ", ".join(changed) or "none", flush=True)
    for key in changed:
        print(key, json.dumps(changes[key]), flush=True)
    run_tests("upgrade_replay", os.environ)
    run_tests("candidate_policy", dict(os.environ, LLMRELAY_CODEX_CANDIDATE=str(candidate),
              LLMRELAY_CODEX_CANDIDATE_VERSION=args.version), "--exact", "--ignored")
    if changed:
        raise SystemExit("Review the schema changes before live qualification.")
    print("Local checks passed. Release qualification and project activation remain separate.")


if __name__ == "__main__":
    main()
