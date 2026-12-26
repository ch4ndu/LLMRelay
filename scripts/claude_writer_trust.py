"""Interactive, prompt-free trust check for one disposable writer fixture."""

import json
import os
from pathlib import Path
import shlex
import signal
import subprocess
import sys
import time

WAIT_SECONDS = 1800
# Test input only. The Rust fixture selects the actual guarded policy.
OPUS_56_REVISIONS = {
    "2.1.354 (Claude Code)": "claude-354-manual-trust-v1",
    "2.1.356 (Claude Code)": "claude-356-manual-trust-v1",
    "2.1.358 (Claude Code)": "claude-358-manual-trust-v1",
}
FIXTURE_VERSIONS = ("2.1.346", "2.1.347", "2.1.351", "2.1.352",
                    *(version.split()[0] for version in OPUS_56_REVISIONS))


def trust_command(cli, session, marker):
    # Only a fresh interactive SessionStart can release the waiting fixture.
    # Prevent a mistyped answer in the terminal from becoming a model prompt.
    temp = shlex.quote(str(marker.with_suffix(".tmp")))
    save = f"/bin/cat > {temp} && /bin/mv {temp} {shlex.quote(str(marker))}"
    hooks = {
        "SessionStart": [{"matcher": "startup", "hooks": [{"type": "command", "command": save}]}],
        "UserPromptSubmit": [{"hooks": [{"type": "command", "command": "exit 2"}]}],
    }
    return [cli, "--restricted", "--permission-mode", "default", "--strict-mcp-config",
            "--tools", "", "--no-chrome",
            "--disable-slash-commands", "--prompt-suggestions", "false",
            "--session-id", session, "--settings", json.dumps({"hooks": hooks})]


def check(worktree, cli, session, root, expected_version):
    if not all(os.isatty(fd) for fd in (0, 1, 2)):
        raise ValueError("Trust requires an interactive terminal")
    marker = root / "trust-start.json"
    if marker.exists() or marker.with_suffix(".tmp").exists():
        raise ValueError("Unexpected previous trust evidence")
    env = {k: v for k, v in os.environ.items() if not k.startswith(("AGENTPANE_", "AGENTICJIRA_", "LLMRELAY_"))}
    env.update(DISABLE_AUTOUPDATER="1", DISABLE_UPDATES="1")
    version = subprocess.check_output([cli, "--version"], text=True, cwd=worktree,
                                      env=env, timeout=10).strip()
    if version != expected_version:
        raise ValueError("Claude version changed before trust")
    print("Review this disposable repository in Claude. No prompt is needed.", flush=True)
    deadline = time.monotonic() + WAIT_SECONDS
    with subprocess.Popen(trust_command(cli, session, marker), cwd=worktree, env=env) as child:
        try:
            while not marker.exists():
                if child.poll() is not None:
                    raise ValueError("Claude exited before trust was confirmed")
                if time.monotonic() >= deadline:
                    raise ValueError("Repository trust timed out")
                time.sleep(0.25)
            event = json.loads(marker.read_bytes())
            if (event.get("hook_event_name") != "SessionStart" or event.get("source") != "startup"
                    or event.get("session_id") != session or event.get("cwd") != str(worktree)):
                raise ValueError("Unexpected Claude startup identity")
        finally:
            child.terminate()
            try:
                child.wait(timeout=5)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait()
                raise ValueError("Claude did not stop cleanly")
    if child.returncode not in (0, -signal.SIGTERM, 128 + signal.SIGTERM):
        raise ValueError("Claude exited abnormally during trust preparation")


def main():
    worktree, cli, session, version = sys.argv[1:]
    if version not in {f"{item} (Claude Code)" for item in FIXTURE_VERSIONS}:
        sys.exit("Unsupported Claude writer version")
    worktree = Path(worktree)
    root = worktree.parents[3]
    if (worktree != root / "instance/artifacts/worktrees/diagnostic-writer-attempt"
            or worktree.resolve() != worktree or root.name != "native"
            or not root.parent.name.startswith("claude-writer-")
            or root.parent.parent != Path(__file__).resolve().parents[1] / ".local"):
        sys.exit("Expected a private Claude diagnostic worktree")
    receipt = root / "trust-result.json"
    if receipt.exists():
        sys.exit("Trust preparation already finished")
    result = dict(session_id=session, cwd=str(worktree), exact_version=version, ready=False)
    try:
        check(worktree, cli, session, root, version)
        result["ready"] = True
    except KeyboardInterrupt:
        result["error"] = "Trust preparation cancelled"
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        result["error"] = str(error)
    temp = receipt.with_suffix(".tmp")
    temp.write_text(json.dumps(result))
    temp.replace(receipt)
    if not result["ready"]:
        sys.exit(result["error"])
    print("Startup verified. Trust check stopped.")


if __name__ == "__main__":
    main()
